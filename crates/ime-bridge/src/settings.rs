//! User settings: loading, change detection and applying them at runtime.
//!
//! The settings application writes `settings.json` and posts a distributed
//! notification; the input method also notices changes when it is activated.
//! Generation numbers let the hot path (every key event) check for a change
//! with a single relaxed atomic load instead of taking the store lock.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use ime_core::Settings;
use ime_core::settings::UiLanguage;
use objc2::rc::Retained;
use objc2::runtime::NSObject;
use objc2::{AllocAnyThread, define_class, msg_send, sel};
use objc2_foundation::{
    NSDistributedNotificationCenter, NSNotification, NSNotificationSuspensionBehavior, NSString,
};

/// Distributed notification posted by the settings application after it saves.
pub(crate) const SETTINGS_NOTIFICATION: &str = "dev.remozc.inputmethod.ReMozc.SettingsChanged";

/// Identity of the settings file at a point in time. Includes the inode so an
/// atomic rename is noticed even when the size and mtime happen to match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    modified: Option<std::time::SystemTime>,
    len: u64,
    ino: u64,
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    use std::os::unix::fs::MetadataExt as _;
    let m = std::fs::metadata(path).ok()?;
    Some(FileStamp { modified: m.modified().ok(), len: m.len(), ino: m.ino() })
}

/// What a reload attempt found.
pub(crate) enum ReloadOutcome {
    /// The file is unchanged since the last load.
    Unchanged,
    /// The file was (re)read; `warning` describes a parse/read problem.
    Reloaded { settings: Settings, warning: Option<String> },
}

/// The settings file and the last settings read from it.
///
/// Pure and cheap enough to unit test: no globals are touched here.
pub(crate) struct SettingsStore {
    path: Option<PathBuf>,
    stamp: Option<FileStamp>,
    settings: Settings,
    generation: u64,
}

impl SettingsStore {
    pub(crate) fn new(path: Option<PathBuf>) -> (Self, Option<String>) {
        match path {
            Some(p) => {
                let (settings, warning) = Settings::load_or_default(&p);
                let stamp = file_stamp(&p);
                (Self { path: Some(p), stamp, settings, generation: 1 }, warning)
            }
            None => (
                Self { path: None, stamp: None, settings: Settings::default(), generation: 1 },
                None,
            ),
        }
    }

    pub(crate) fn settings(&self) -> Settings {
        self.settings
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// Re-reads the file only when its stamp changed.
    pub(crate) fn reload_if_changed(&mut self) -> ReloadOutcome {
        let new_stamp = self.path.as_deref().and_then(file_stamp);
        if new_stamp == self.stamp {
            return ReloadOutcome::Unchanged;
        }
        self.reload_now()
    }

    /// Re-reads the file unconditionally.
    pub(crate) fn reload_now(&mut self) -> ReloadOutcome {
        self.stamp = self.path.as_deref().and_then(file_stamp);
        let (new_settings, warning) = match self.path.as_deref() {
            Some(p) => Settings::load_or_default(p),
            None => (Settings::default(), None),
        };
        if new_settings != self.settings {
            self.settings = new_settings;
            self.generation = self.generation.wrapping_add(1);
        }
        ReloadOutcome::Reloaded { settings: self.settings, warning }
    }
}

static STORE: OnceLock<Mutex<SettingsStore>> = OnceLock::new();
static GENERATION: AtomicU64 = AtomicU64::new(1);
static UI_LANGUAGE: AtomicU8 = AtomicU8::new(0);

fn lang_to_u8(language: UiLanguage) -> u8 {
    match language {
        UiLanguage::System => 0,
        UiLanguage::Ja => 1,
        UiLanguage::En => 2,
    }
}

fn lang_from_u8(value: u8) -> UiLanguage {
    match value {
        1 => UiLanguage::Ja,
        2 => UiLanguage::En,
        _ => UiLanguage::System,
    }
}

/// The current UI language; no lock and no syscall (hot path).
pub(crate) fn ui_language() -> UiLanguage {
    lang_from_u8(UI_LANGUAGE.load(Ordering::Relaxed))
}

fn default_settings_path() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| {
        PathBuf::from(home).join("Library/Application Support/ReMozc/settings.json")
    })
}

fn store() -> &'static Mutex<SettingsStore> {
    STORE.get_or_init(|| {
        let (s, warning) = SettingsStore::new(default_settings_path());
        UI_LANGUAGE.store(lang_to_u8(s.settings().ui_language), Ordering::Relaxed);
        GENERATION.store(s.generation(), Ordering::Release);
        if let Some(w) = warning {
            crate::log_line(&w);
        }
        Mutex::new(s)
    })
}

/// Loads the settings once, early in startup.
pub(crate) fn init() {
    let _ = store();
}

/// The current generation; no lock and no syscall (hot path).
pub(crate) fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

pub(crate) fn current() -> Settings {
    store().lock().unwrap_or_else(PoisonError::into_inner).settings()
}

/// Current settings and their generation from a single lock acquisition.
pub(crate) fn current_with_gen() -> (Settings, u64) {
    let store = store().lock().unwrap_or_else(PoisonError::into_inner);
    (store.settings(), store.generation())
}

fn handle_reload(outcome: ReloadOutcome) {
    let ReloadOutcome::Reloaded { settings, warning } = outcome else {
        return;
    };
    if let Some(w) = warning {
        crate::log_line(&w);
    }
    apply_to_engine(settings);
}

pub(crate) fn reload_if_changed() {
    let outcome = {
        let mut store = store().lock().unwrap_or_else(PoisonError::into_inner);
        let outcome = store.reload_if_changed();
        GENERATION.store(store.generation(), Ordering::Release);
        UI_LANGUAGE.store(lang_to_u8(store.settings().ui_language), Ordering::Relaxed);
        outcome
    };
    // The lock is released before touching the engine.
    handle_reload(outcome);
}

pub(crate) fn reload_now() {
    let outcome = {
        let mut store = store().lock().unwrap_or_else(PoisonError::into_inner);
        let outcome = store.reload_now();
        GENERATION.store(store.generation(), Ordering::Release);
        UI_LANGUAGE.store(lang_to_u8(store.settings().ui_language), Ordering::Relaxed);
        outcome
    };
    handle_reload(outcome);
}

fn apply_to_engine(settings: Settings) {
    let Some(engine) = crate::engine() else { return };
    engine.set_fullwidth_digits(settings.fullwidth_digits);
    engine.set_emoji_candidates_enabled(settings.emoji_candidates_enabled);
    if settings.reset_history_seq > 0 {
        match engine.apply_history_reset(settings.reset_history_seq) {
            Ok(true) => crate::log_line(&format!(
                "cleared user history (reset_history_seq={})",
                settings.reset_history_seq
            )),
            Ok(false) => {}
            Err(e) => crate::log_line(&format!("could not save cleared history ({e})")),
        }
    }
}

// Receives the settings application's distributed notification.
define_class!(
    // SAFETY: NSObject has no subclassing requirements, and the class does not
    // implement `Drop`.
    #[unsafe(super(NSObject))]
    #[name = "ReMozcSettingsObserver"]
    #[ivars = ()]
    pub(crate) struct SettingsObserver;

    impl SettingsObserver {
        #[unsafe(method(settingsChanged:))]
        fn settings_changed(&self, _note: Option<&NSNotification>) {
            reload_now();
        }
    }
);

impl SettingsObserver {
    fn new() -> Retained<Self> {
        let this = Self::alloc().set_ivars(());
        // SAFETY: NSObject's designated initializer.
        unsafe { msg_send![super(this), init] }
    }
}

/// Registers for the settings notification. The caller keeps the returned
/// observer alive for the lifetime of the process.
pub(crate) fn install_observer() -> Retained<SettingsObserver> {
    let observer = SettingsObserver::new();
    let center = NSDistributedNotificationCenter::defaultCenter();
    // SAFETY: the observer implements `settingsChanged:` and registration keeps
    // a weak reference to it; the caller owns the observer.
    unsafe {
        center.addObserver_selector_name_object_suspensionBehavior(
            &observer,
            sel!(settingsChanged:),
            Some(&NSString::from_str(SETTINGS_NOTIFICATION)),
            None,
            NSNotificationSuspensionBehavior::DeliverImmediately,
        );
    }
    observer
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "ime-bridge-settings-{}-{}-{}.json",
            std::process::id(),
            name,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time")
                .as_nanos()
        ))
    }

    #[test]
    fn ui_language_u8_round_trip() {
        for language in [UiLanguage::System, UiLanguage::Ja, UiLanguage::En] {
            assert_eq!(lang_from_u8(lang_to_u8(language)), language);
        }
    }

    #[test]
    fn absent_file_uses_defaults_without_warning() {
        let path = temp_path("absent");
        let (mut store, warning) = SettingsStore::new(Some(path.clone()));
        assert_eq!(warning, None);
        assert_eq!(store.settings(), Settings::default());
        assert_eq!(store.generation(), 1);
        assert!(matches!(store.reload_if_changed(), ReloadOutcome::Unchanged));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn created_file_is_reloaded_and_generation_increases() {
        let path = temp_path("created");
        let (mut store, warning) = SettingsStore::new(Some(path.clone()));
        assert_eq!(warning, None);

        std::fs::write(&path, r#"{"prediction_count":3}"#).expect("write settings");
        match store.reload_if_changed() {
            ReloadOutcome::Reloaded { settings, warning } => {
                assert_eq!(settings.prediction_count, 3);
                assert_eq!(warning, None);
            }
            ReloadOutcome::Unchanged => panic!("expected a reload"),
        }
        assert_eq!(store.generation(), 2);
        assert!(matches!(store.reload_if_changed(), ReloadOutcome::Unchanged));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn emoji_candidates_setting_is_reloaded() {
        let path = temp_path("emoji");
        std::fs::write(&path, r#"{"emoji_candidates_enabled":true}"#).expect("write settings");
        let (mut store, warning) = SettingsStore::new(Some(path.clone()));
        assert_eq!(warning, None);
        assert!(store.settings().emoji_candidates_enabled);

        std::fs::write(&path, r#"{"emoji_candidates_enabled":false}"#).expect("write settings");
        match store.reload_if_changed() {
            ReloadOutcome::Reloaded { settings, warning } => {
                assert!(!settings.emoji_candidates_enabled);
                assert_eq!(warning, None);
            }
            ReloadOutcome::Unchanged => panic!("expected a reload"),
        }
        assert_eq!(store.generation(), 2);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn atomic_rename_with_same_length_is_detected() {
        let path = temp_path("renamed");
        std::fs::write(&path, r#"{"prediction_count":3}"#).expect("write settings");
        let (mut store, warning) = SettingsStore::new(Some(path.clone()));
        assert_eq!(warning, None);
        assert_eq!(store.settings().prediction_count, 3);

        // Same byte length as the file above, different content.
        let replacement = path.with_extension("json.tmp");
        std::fs::write(&replacement, r#"{"prediction_count":5}"#).expect("write replacement");
        std::fs::rename(&replacement, &path).expect("rename over settings");

        match store.reload_if_changed() {
            ReloadOutcome::Reloaded { settings, warning } => {
                assert_eq!(settings.prediction_count, 5);
                assert_eq!(warning, None);
            }
            ReloadOutcome::Unchanged => panic!("rename not detected"),
        }
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn corrupt_file_warns_once_and_then_is_unchanged() {
        let path = temp_path("corrupt");
        let (mut store, warning) = SettingsStore::new(Some(path.clone()));
        assert_eq!(warning, None);

        std::fs::write(&path, b"{not json").expect("write corrupt settings");
        match store.reload_if_changed() {
            ReloadOutcome::Reloaded { settings, warning } => {
                assert_eq!(settings, Settings::default());
                assert!(warning.is_some());
            }
            ReloadOutcome::Unchanged => panic!("expected a reload"),
        }
        // The warning is not repeated while the file stays the same.
        assert!(matches!(store.reload_if_changed(), ReloadOutcome::Unchanged));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn deleting_the_file_restores_defaults() {
        let path = temp_path("deleted");
        std::fs::write(&path, r#"{"prediction_count":3}"#).expect("write settings");
        let (mut store, warning) = SettingsStore::new(Some(path.clone()));
        assert_eq!(warning, None);
        assert_eq!(store.settings().prediction_count, 3);

        std::fs::remove_file(&path).expect("remove settings");
        match store.reload_if_changed() {
            ReloadOutcome::Reloaded { settings, warning } => {
                assert_eq!(settings, Settings::default());
                assert_eq!(warning, None);
            }
            ReloadOutcome::Unchanged => panic!("deletion not detected"),
        }
        assert_eq!(store.generation(), 2);
    }
}
