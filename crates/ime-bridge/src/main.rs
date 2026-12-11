//! ime-bridge: ReMozc's input method server (the executable of ReMozc.app).
//!
//! macOS starts it when the user picks ReMozc as the input source. It creates
//! an `IMKServer` under the connection name from Info.plist; IMK then makes one
//! `ReMozcInputController` per text client. The conversion engine is loaded
//! once and shared. Candidates are drawn by the helper app
//! (`Contents/Helpers/ReMozcCandidates.app`) over a Unix socket.
//!
//! Environment overrides (for development): `REMOZC_DIC` (dictionary path),
//! `REMOZC_UI` (helper executable).

mod controller;
mod keys;
mod main_queue;
mod ui_link;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use ime_core::{Engine, EngineConfig};
use ime_protocol::Locale;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{AllocAnyThread, ClassType, MainThreadMarker, msg_send};
use objc2_app_kit::NSApplication;
use objc2_foundation::{NSBundle, NSRect, NSString};
use objc2_input_method_kit::IMKServer;

use crate::controller::Controller;
use crate::ui_link::UiLink;

static ENGINE: OnceLock<Option<Arc<Engine>>> = OnceLock::new();
static UI: OnceLock<Option<UiLink>> = OnceLock::new();
static LOCALE: OnceLock<Locale> = OnceLock::new();

fn resource_path(name: &str) -> Option<PathBuf> {
    let dir = NSBundle::mainBundle().resourcePath()?;
    Some(PathBuf::from(dir.to_string()).join(name))
}

/// The shared engine; None when the dictionary cannot be opened (keys then
/// pass through untouched).
pub(crate) fn engine() -> Option<Arc<Engine>> {
    ENGINE
        .get_or_init(|| {
            let dic = std::env::var_os("REMOZC_DIC").map(PathBuf::from).or_else(|| resource_path("remozc.dic"))?;
            let history = std::env::var_os("HOME")
                .map(|home| PathBuf::from(home).join("Library/Application Support/ReMozc/history.json"));
            if let Some(dir) = history.as_ref().and_then(|p| p.parent()) {
                let _ = std::fs::create_dir_all(dir);
            }
            let config = EngineConfig { history_path: history, ..EngineConfig::default() };
            Engine::open(&dic, config).ok().map(Arc::new)
        })
        .clone()
}

/// Writes the learned history a couple of seconds after a commit, on a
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
    let spawned = std::thread::Builder::new().name("save-history".into()).spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(2));
        PENDING.store(false, Ordering::Release);
        let _ = engine.save_history();
    });
    if spawned.is_err() {
        PENDING.store(false, Ordering::Release);
    }
}

pub(crate) fn ui() -> Option<&'static UiLink> {
    UI.get_or_init(|| {
        let helper = std::env::var_os("REMOZC_UI").map(PathBuf::from).or_else(|| {
            let bundle = NSBundle::mainBundle().bundlePath().to_string();
            let path = PathBuf::from(bundle)
                .join("Contents/Helpers/ReMozcCandidates.app/Contents/MacOS/remozc-candidates");
            path.exists().then_some(path)
        });
        UiLink::start(helper).ok()
    })
    .as_ref()
}

/// Japanese UI when the first preferred language is Japanese.
pub(crate) fn locale() -> Locale {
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
        match first {
            Some(lang) if !lang.starts_with("ja") => Locale::En,
            _ => Locale::Ja,
        }
    })
}

/// Height of the primary screen, for converting AppKit coordinates.
pub(crate) fn primary_screen_height() -> f64 {
    let Some(class) = AnyClass::get(c"NSScreen") else { return 0.0 };
    // SAFETY: `+[NSScreen screens]` returns an NSArray of NSScreen.
    unsafe {
        let screens: *mut AnyObject = msg_send![class, screens];
        if screens.is_null() {
            return 0.0;
        }
        let first: *mut AnyObject = msg_send![screens, firstObject];
        if first.is_null() {
            return 0.0;
        }
        let frame: NSRect = msg_send![first, frame];
        frame.size.height
    }
}

/// Appends panics to ~/Library/Logs/ReMozc/bridge.log: an input method has no
/// terminal, and a panic inside an Objective-C callback aborts the process.
/// Only the panic message and location are written, never typed text.
fn install_panic_log() {
    let Some(home) = std::env::var_os("HOME") else { return };
    let dir = PathBuf::from(home).join("Library/Logs/ReMozc");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("bridge.log");
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        use std::io::Write as _;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let _ = writeln!(f, "[{secs}] panic: {info}\n{}", std::backtrace::Backtrace::force_capture());
        }
        default(info);
    }));
}

fn main() {
    install_panic_log();
    let mtm = MainThreadMarker::new().expect("ime-bridge must start on the main thread");
    // IMK looks the controller class up by name: register it first.
    let _ = Controller::class();

    let bundle = NSBundle::mainBundle();
    let connection = bundle
        .objectForInfoDictionaryKey(&NSString::from_str("InputMethodConnectionName"))
        .and_then(|v| v.downcast::<NSString>().ok())
        .unwrap_or_else(|| NSString::from_str("dev.remozc.inputmethod.ReMozc_Connection"));
    let bundle_id = bundle.bundleIdentifier();
    // SAFETY: standard IMKServer initializer; the server must live as long as
    // the app, so it is kept until `run` returns.
    let _server: Option<Retained<IMKServer>> = unsafe {
        msg_send![IMKServer::alloc(), initWithName: &*connection, bundleIdentifier: bundle_id.as_deref()]
    };
    // Load the dictionary and start the UI helper now rather than on the
    // first key.
    let _ = engine();
    if let Some(ui) = ui() {
        ui.warm_up();
    }

    NSApplication::sharedApplication(mtm).run();
}
