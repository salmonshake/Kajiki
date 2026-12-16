//! ime-bridge: Kajiki's input method server (the executable of Kajiki.app).
//!
//! macOS starts it when the user picks Kajiki as the input source. It creates
//! an `IMKServer` under the connection name from Info.plist; IMK then makes one
//! `KajikiInputController` per text client. The conversion engine is loaded
//! once and shared. Candidates are drawn in this process with AppKit (`ui`).
//!
//! Environment override (debug builds only): `KAJIKI_DIC` (dictionary path).

mod controller;
mod history_key;
mod keys;
mod settings;
mod signpost;
mod ui;
mod variant;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use ime_core::settings::UiLanguage;
use ime_core::{Engine, EngineConfig};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{AllocAnyThread, ClassType, MainThreadMarker, msg_send};
use objc2_app_kit::NSApplication;
use objc2_foundation::{NSBundle, NSString};
use objc2_input_method_kit::IMKServer;

use crate::controller::Controller;
use crate::ui::Locale;

static ENGINE: OnceLock<Option<Arc<Engine>>> = OnceLock::new();
static LOCALE: OnceLock<Locale> = OnceLock::new();

fn resource_path(name: &str) -> Option<PathBuf> {
    let dir = NSBundle::mainBundle().resourcePath()?;
    Some(PathBuf::from(dir.to_string()).join(name))
}

/// Creates `dir` (and parents) and makes `dir` itself readable by the user
/// only, also when it already existed with looser permissions.
fn private_dir(dir: &std::path::Path) {
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
    let _ = std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir);
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
}

/// Whether the diagnostic event log is on: only while
/// ~/Library/Logs/<data name>/debug exists (checked once at startup).
pub(crate) fn debug_log_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        variant::current()
            .log_dir()
            .is_some_and(|dir| dir.join("debug").exists())
    })
}

/// Appends one line to ~/Library/Logs/Kajiki/bridge.log (user-only). Never
/// pass typed text here: callers pass event names and counts.
pub(crate) fn debug_log(message: &str) {
    if debug_log_enabled() {
        log_line(&format!("debug: {message}"));
    }
}

pub(crate) fn log_line(message: &str) {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let Some(dir) = variant::current().log_dir() else {
        return;
    };
    private_dir(&dir);
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let path = dir.join("bridge.log");
    // Keep the log bounded: past LOG_MAX_BYTES it becomes bridge.log.1
    // (replacing the previous one) and a new log starts.
    if std::fs::symlink_metadata(&path).is_ok_and(|m| m.len() > LOG_MAX_BYTES) {
        let _ = std::fs::rename(&path, dir.join("bridge.log.1"));
    }
    // O_NOFOLLOW: a symlink planted at the log path is not written through.
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
    {
        let _ = writeln!(f, "[{secs}] {message}");
    }
}

/// Size at which the log is rotated.
const LOG_MAX_BYTES: u64 = 1024 * 1024;

/// The shared engine; None when the dictionary cannot be opened (keys then
/// pass through untouched). Failures and history problems go to the log.
pub(crate) fn engine() -> Option<Arc<Engine>> {
    ENGINE
        .get_or_init(|| {
            // KAJIKI_DIC overrides the bundled dictionary in development builds only.
            let override_dic = cfg!(debug_assertions)
                .then(|| std::env::var_os("KAJIKI_DIC").map(PathBuf::from))
                .flatten();
            let Some(dic) = override_dic.or_else(|| resource_path("kajiki.dic")) else {
                log_line("no dictionary path (bundle resources not found); conversion is off");
                return None;
            };
            let history = variant::current()
                .data_dir()
                .map(|dir| dir.join("history.json"));
            if let Some(dir) = history.as_ref().and_then(|p| p.parent()) {
                private_dir(dir);
            }
            let initial = settings::current();
            let config = EngineConfig {
                fullwidth_digits: initial.fullwidth_digits,
                emoji_candidates_enabled: initial.emoji_candidates_enabled,
                ..EngineConfig::default()
            };
            // The history is encrypted with a key from the keychain. Reading
            // it may show macOS's keychain dialog and wait (after an update),
            // so the engine starts without a history and the key is fetched
            // on a background thread, which then loads the history.
            match Engine::open(&dic, config) {
                Ok(engine) => {
                    let user_dict = settings::load_initial_user_dictionary();
                    if !user_dict.is_empty() {
                        engine.set_user_dictionary(user_dict);
                    }
                    if let Some(warning) = engine.history_warning() {
                        log_line(warning);
                    }
                    // A pending history reset is applied once the history is
                    // loaded (`attach_encrypted_history`).
                    let engine = Arc::new(engine);
                    if let Some(path) = history {
                        attach_encrypted_history(Arc::clone(&engine), path);
                    }
                    Some(engine)
                }
                Err(e) => {
                    log_line(&format!(
                        "could not open the dictionary {} ({e}); conversion is off",
                        dic.display()
                    ));
                    None
                }
            }
        })
        .clone()
}

/// Fetches the history key on a background thread (macOS may show its
/// keychain dialog and wait for the user), then loads and starts saving the
/// history. What is learned until then stays in memory and is discarded when
/// the history arrives; if access is refused the file is left untouched.
fn attach_encrypted_history(engine: Arc<Engine>, path: PathBuf) {
    let spawned = std::thread::Builder::new().name("history-key".into()).spawn(move || {
        match history_key::keychain_cipher() {
            Ok(cipher) => {
                let attached = engine.attach_history(path, Some(Arc::new(cipher)));
                if let Some(note) = attached.note {
                    log_line(&note);
                }
                if attached.discarded > 0 {
                    // Never merged into the saved history (see `attach_history`).
                    log_line(&format!(
                        "discarded {} item(s) learned before the history key arrived",
                        attached.discarded
                    ));
                }
                let seq = settings::current().reset_history_seq;
                if seq > 0 {
                    match engine.apply_history_reset(seq) {
                        Ok(true) => log_line(&format!("cleared user history (reset_history_seq={seq})")),
                        Ok(false) => {}
                        Err(e) => log_line(&format!("could not save cleared history ({e})")),
                    }
                }
            }
            Err(status) => log_line(&format!(
                "history key refused or unavailable (status {status}); learning is not saved this session"
            )),
        }
    });
    if spawned.is_err() {
        log_line("could not start the history key thread; learning is not saved this session");
    }
}

/// How long after a commit the history is written. Every save encrypts and
/// rewrites the whole file and flushes it to the disk, so commits are batched:
/// a long delay costs at most this much learning if the process is killed.
const HISTORY_SAVE_DELAY: std::time::Duration = std::time::Duration::from_secs(30);

/// Writes the learned history `HISTORY_SAVE_DELAY` after a commit, on a
/// background thread; commits in the meantime share the one write.
pub(crate) fn save_history_soon() {
    static PENDING: AtomicBool = AtomicBool::new(false);
    if PENDING.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(engine) = engine() else {
        PENDING.store(false, Ordering::Release);
        return;
    };
    let spawned = std::thread::Builder::new()
        .name("save-history".into())
        .spawn(move || {
            std::thread::sleep(HISTORY_SAVE_DELAY);
            PENDING.store(false, Ordering::Release);
            if let Err(e) = engine.save_history() {
                log_line(&format!("could not save the history ({e})"));
            }
        });
    if spawned.is_err() {
        PENDING.store(false, Ordering::Release);
    }
}

/// Opens Kajiki's settings application without blocking the input method.
pub(crate) fn open_settings_app() {
    // KAJIKI_SETTINGS_APP overrides the bundled app in development builds only.
    let path = cfg!(debug_assertions)
        .then(|| std::env::var_os("KAJIKI_SETTINGS_APP").map(PathBuf::from))
        .flatten()
        .or_else(|| resource_path("Kajiki 設定.app"));
    let Some(path) = path else {
        log_line("settings app path not found");
        return;
    };
    if !path.exists() {
        log_line(&format!("settings app not found at {}", path.display()));
        return;
    }
    match std::process::Command::new("/usr/bin/open")
        .arg(&path)
        .spawn()
    {
        Ok(mut child) => {
            // Reap the helper so no zombie stays behind.
            let _ = std::thread::Builder::new()
                .name("open-settings".into())
                .spawn(move || {
                    let _ = child.wait();
                });
        }
        Err(e) => log_line(&format!("could not open settings app ({e})")),
    }
}

/// Japanese UI when the first preferred language is Japanese.
fn system_locale() -> Locale {
    *LOCALE.get_or_init(|| {
        let first = AnyClass::get(c"NSLocale").and_then(|class| {
            // SAFETY: `+[NSLocale preferredLanguages]` returns an NSArray of NSString.
            unsafe {
                let langs: *mut AnyObject = msg_send![class, preferredLanguages];
                if langs.is_null() {
                    return None;
                }
                let first: *mut NSString = msg_send![langs, firstObject];
                first.as_ref().map(|s| s.to_string())
            }
        });
        Locale::from_first_language(first.as_deref())
    })
}

/// The configured UI language, or the system language when set to "system".
pub(crate) fn locale() -> Locale {
    match settings::ui_language() {
        UiLanguage::Ja => Locale::Ja,
        UiLanguage::En => Locale::En,
        UiLanguage::System => system_locale(),
    }
}

/// Logs panics to ~/Library/Logs/Kajiki/bridge.log: an input method has no
/// terminal, and a panic inside an Objective-C callback aborts the process.
/// Only the location and a backtrace (function names) are written: a panic
/// message can quote the text being processed (e.g. a bad string slice).
fn install_panic_log() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map_or_else(|| "unknown location".to_string(), |l| l.to_string());
        log_line(&format!(
            "panic at {location}\n{}",
            std::backtrace::Backtrace::force_capture()
        ));
        // The default hook prints the panic message to stderr, and a message
        // can quote the text being processed: only debug builds call it.
        if cfg!(debug_assertions) {
            default(info);
        }
    }));
}

/// `ime-bridge --demo-panel`: shows the candidate list, the prediction list and
/// the HUD for two seconds each near (300, 700) on screen, then exits. For
/// checking the panel without going through a text client.
fn demo_panel(mtm: MainThreadMarker) {
    use crate::ui::{Annotation, Content, Item, Locale, Panel, Rect};
    use objc2_foundation::{NSDate, NSRunLoop};
    let _app = NSApplication::sharedApplication(mtm);
    let panel = Panel::new(mtm);
    let anchor = Rect::new(300.0, 700.0, 1.0, 18.0);
    let item = |t: &str, a: Option<Annotation>| Item {
        text: t.to_string(),
        annotation: a,
    };
    let mut candidates: Vec<Item> = [
        "記者",
        "汽車",
        "帰社",
        "貴社",
        "喜捨",
        "騎射",
        "キシャ",
        "きしゃ",
    ]
    .iter()
    .map(|t| item(t, None))
    .collect();
    candidates.push(item("ｷｼｬ", Some(Annotation::HalfWidth)));
    candidates.extend((10..=12).map(|i| item(&format!("候補{i}"), None)));
    let predictions = [
        "ありがとう",
        "ありがとうございます",
        "有難う",
        "国際連合教育科学文化機関憲章第一条に基づく",
    ]
    .iter()
    .map(|t| item(t, None))
    .collect();
    let font_size = settings::current().candidate_font_size;
    let steps = [
        Content::Candidates {
            items: candidates,
            selected: 1,
            locale: locale(),
            font_size,
            layout: settings::current().candidate_layout,
        },
        Content::Prediction {
            items: predictions,
            selected: Some(1),
            locale: Locale::En,
            font_size,
        },
        Content::Hud { symbol: "あ" },
    ];
    for content in steps {
        panel.show(content, anchor);
        NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(2.0));
    }
    panel.hide();
}

fn main() {
    install_panic_log();
    // Read which build this is (everyday or Dev) on the main thread, first.
    let variant = variant::current();
    // ReMozc's folders become Kajiki's (everyday build, once).
    for moved in variant.migrate_legacy_folders() {
        log_line(&format!("took over {moved}"));
    }
    let mtm = MainThreadMarker::new().expect("ime-bridge must start on the main thread");
    if std::env::args().any(|a| a == "--demo-panel") {
        demo_panel(mtm);
        return;
    }
    // IMK looks the controller class up by name: register it first.
    let _ = Controller::class();

    let bundle = NSBundle::mainBundle();
    let connection = bundle
        .objectForInfoDictionaryKey(&NSString::from_str("InputMethodConnectionName"))
        .and_then(|v| v.downcast::<NSString>().ok())
        .unwrap_or_else(|| {
            NSString::from_str("io.github.salmonshake.inputmethod.Kajiki_Connection")
        });
    let bundle_id = bundle.bundleIdentifier();
    // SAFETY: standard IMKServer initializer; the server must live as long as
    // the app, so it is kept until `run` returns.
    let _server: Option<Retained<IMKServer>> = unsafe {
        msg_send![IMKServer::alloc(), initWithName: &*connection, bundleIdentifier: bundle_id.as_deref()]
    };
    // Load the dictionary and build the panel now rather than on the first key.
    settings::init();
    if let Some(eng) = engine() {
        // Build the main thread's conversion scratch and typing table now.
        eng.warm_up();
        // Fault the dictionary's mmap pages in without blocking startup.
        let _ = std::thread::Builder::new()
            .name("warm-dict".into())
            .spawn(move || eng.prefault_dictionary());
    }
    let _settings_observer = settings::install_observer();
    controller::warm_up(mtm);

    NSApplication::sharedApplication(mtm).run();
}
