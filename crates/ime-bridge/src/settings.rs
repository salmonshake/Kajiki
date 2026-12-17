//! User settings: loading, change detection and applying them at runtime.
//!
//! The settings application writes `settings.json` and posts a distributed
//! notification; the input method also notices changes when it is activated.
//! Generation numbers let the hot path (every key event) check for a change
//! with a single relaxed atomic load instead of taking the store lock.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use ime_core::settings::UiLanguage;
use ime_core::{Settings, UserDictionary};
use objc2::rc::Retained;
use objc2::runtime::NSObject;
use objc2::{AllocAnyThread, define_class, msg_send, sel};
use objc2_foundation::{
    NSDistributedNotificationCenter, NSNotification, NSNotificationSuspensionBehavior, NSString,
};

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
    Some(FileStamp {
        modified: m.modified().ok(),
        len: m.len(),
        ino: m.ino(),
    })
}

/// What a reload attempt found.
pub(crate) enum ReloadOutcome {
    /// The file is unchanged since the last load.
    Unchanged,
    /// The file was (re)read; `warning` describes a parse/read problem.
    Reloaded {
        settings: Settings,
        warning: Option<String>,
    },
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
                (
                    Self {
                        path: Some(p),
                        stamp,
                        settings,
                        generation: 1,
                    },
                    warning,
                )
            }
            None => (
                Self {
                    path: None,
                    stamp: None,
                    settings: Settings::default(),
                    generation: 1,
                },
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

    /// Re-reads the file unconditionally. A file that cannot be used keeps the
    /// settings in use, with learning off (`SettingsFile::into_settings`).
    pub(crate) fn reload_now(&mut self) -> ReloadOutcome {
        self.stamp = self.path.as_deref().and_then(file_stamp);
        let (new_settings, warning) = match self.path.as_deref() {
            Some(p) => Settings::read_file(p).into_settings(self.settings),
            None => (Settings::default(), None),
        };
        if new_settings != self.settings {
            self.settings = new_settings;
            self.generation = self.generation.wrapping_add(1);
        }
        ReloadOutcome::Reloaded {
            settings: self.settings,
            warning,
        }
    }
}

/// What a user dictionary reload attempt found.
pub(crate) enum UserDictReloadOutcome {
    /// The file is unchanged since the last load.
    Unchanged,
    /// The file was (re)read; `warning` describes a parse/read problem.
    Reloaded {
        dict: UserDictionary,
        warning: Option<String>,
    },
}

/// The user dictionary file and its last observed stamp.
///
/// Only the stamp is kept: the loaded dictionary itself lives in the engine.
/// Pure and cheap enough to unit test: no globals are touched here.
pub(crate) struct UserDictStore {
    path: Option<PathBuf>,
    stamp: Option<FileStamp>,
}

impl UserDictStore {
    pub(crate) fn new(path: Option<PathBuf>) -> (Self, UserDictionary, Option<String>) {
        match path {
            Some(p) => {
                let (dict, warning) = UserDictionary::load_or_default(&p);
                let stamp = file_stamp(&p);
                (
                    Self {
                        path: Some(p),
                        stamp,
                    },
                    dict,
                    warning,
                )
            }
            None => (
                Self {
                    path: None,
                    stamp: None,
                },
                UserDictionary::default(),
                None,
            ),
        }
    }

    /// Re-reads the file only when its stamp changed.
    pub(crate) fn reload_if_changed(&mut self) -> UserDictReloadOutcome {
        let new_stamp = self.path.as_deref().and_then(file_stamp);
        if new_stamp == self.stamp {
            return UserDictReloadOutcome::Unchanged;
        }
        // Remember the stamp before reading so a file that keeps failing is not
        // parsed (and warned about) again until it changes.
        self.stamp = new_stamp;
        let (dict, warning) = match self.path.as_deref() {
            Some(p) => UserDictionary::load_or_default(p),
            None => (UserDictionary::default(), None),
        };
        UserDictReloadOutcome::Reloaded { dict, warning }
    }
}

static STORE: OnceLock<Mutex<SettingsStore>> = OnceLock::new();
static USER_DICT_STORE: OnceLock<Mutex<UserDictStore>> = OnceLock::new();
static GENERATION: AtomicU64 = AtomicU64::new(1);
static UI_LANGUAGE: AtomicU8 = AtomicU8::new(0);

/// Volatile "do not learn" mode shared by every controller in the process.
/// It is never written to `settings.json`.
static SECRET_MODE: AtomicBool = AtomicBool::new(false);

/// Whether the temporary "do not learn" mode is on.
pub(crate) fn secret_mode() -> bool {
    SECRET_MODE.load(Ordering::Relaxed)
}

/// Flips the temporary "do not learn" mode and returns the new value.
pub(crate) fn toggle_secret_mode() -> bool {
    !SECRET_MODE.fetch_xor(true, Ordering::AcqRel)
}

/// Whether learning is enabled in `settings` and not suppressed by `secret_mode`.
pub(crate) fn is_learning_active_with(settings: Settings, secret_mode: bool) -> bool {
    settings.learning_enabled && !secret_mode
}

/// Whether learning is currently active, considering the volatile secret mode.
pub(crate) fn is_learning_active(settings: Settings) -> bool {
    is_learning_active_with(settings, secret_mode())
}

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
    crate::variant::current()
        .data_dir()
        .map(|dir| dir.join("settings.json"))
}

fn default_user_dict_path() -> Option<PathBuf> {
    crate::variant::current()
        .data_dir()
        .map(|dir| dir.join("user_dictionary.json"))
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

/// Loads the user dictionary once, early in startup.
///
/// The store's first read is returned, so startup never reads the file twice.
pub(crate) fn load_initial_user_dictionary() -> UserDictionary {
    let mut initial = None;
    USER_DICT_STORE.get_or_init(|| {
        let (store, dict, warning) = UserDictStore::new(default_user_dict_path());
        if let Some(w) = warning {
            crate::log_line(&w);
        }
        initial = Some(dict);
        Mutex::new(store)
    });
    match initial {
        Some(dict) => dict,
        // The store was initialized by a previous call; load from its path.
        None => load_user_dict_from_store(),
    }
}

fn load_user_dict_from_store() -> UserDictionary {
    let path = USER_DICT_STORE.get().and_then(|store| {
        store
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .path
            .clone()
    });
    let (dict, warning) = match path {
        Some(p) => UserDictionary::load_or_default(&p),
        None => (UserDictionary::default(), None),
    };
    if let Some(w) = warning {
        crate::log_line(&w);
    }
    dict
}

/// Re-reads the user dictionary when its stamp changed and hands it to the
/// engine. The store lock is released before the engine is touched.
fn reload_user_dict_if_changed() {
    if USER_DICT_STORE.get().is_none() {
        // A notification can arrive before startup reached `engine()`; read the
        // file now and log its warning once.
        let _ = load_initial_user_dictionary();
    }
    let Some(store) = USER_DICT_STORE.get() else {
        return;
    };
    let outcome = store
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .reload_if_changed();
    let UserDictReloadOutcome::Reloaded { dict, warning } = outcome else {
        return;
    };
    if let Some(w) = warning {
        crate::log_line(&w);
    }
    if let Some(engine) = crate::engine() {
        engine.set_user_dictionary(dict);
    }
}

/// The current generation; no lock and no syscall (hot path).
pub(crate) fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

pub(crate) fn current() -> Settings {
    store()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .settings()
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
    reload_user_dict_if_changed();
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
    reload_user_dict_if_changed();
}

fn apply_to_engine(settings: Settings) {
    let Some(engine) = crate::engine() else {
        return;
    };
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
    #[name = "KajikiSettingsObserver"]
    #[ivars = ()]
    pub(crate) struct SettingsObserver;

    impl SettingsObserver {
        #[unsafe(method(settingsChanged:))]
        fn settings_changed(&self, _note: Option<&NSNotification>) {
            // Never unwind into Foundation's notification dispatch.
            let _ = std::panic::catch_unwind(reload_now);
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
            // Posted by this build's settings app after it saves.
            Some(&NSString::from_str(
                &crate::variant::current().settings_notification(),
            )),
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
        assert!(matches!(
            store.reload_if_changed(),
            ReloadOutcome::Unchanged
        ));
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
        assert!(matches!(
            store.reload_if_changed(),
            ReloadOutcome::Unchanged
        ));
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
    fn typo_correction_setting_is_reloaded() {
        let path = temp_path("typo-correction");
        std::fs::write(&path, r#"{"typo_correction_enabled":true}"#).expect("write settings");
        let (mut store, warning) = SettingsStore::new(Some(path.clone()));
        assert_eq!(warning, None);
        assert!(store.settings().typo_correction_enabled);

        std::fs::write(&path, r#"{"typo_correction_enabled":false}"#).expect("write settings");
        match store.reload_if_changed() {
            ReloadOutcome::Reloaded { settings, warning } => {
                assert!(!settings.typo_correction_enabled);
                assert_eq!(warning, None);
            }
            ReloadOutcome::Unchanged => panic!("expected a reload"),
        }
        assert_eq!(store.generation(), 2);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn next_word_prediction_setting_is_reloaded() {
        let path = temp_path("next-word-prediction");
        std::fs::write(&path, r#"{"next_word_prediction_enabled":true}"#).expect("write settings");
        let (mut store, warning) = SettingsStore::new(Some(path.clone()));
        assert_eq!(warning, None);
        assert!(store.settings().next_word_prediction_enabled);

        std::fs::write(&path, r#"{"next_word_prediction_enabled":false}"#).expect("write settings");
        match store.reload_if_changed() {
            ReloadOutcome::Reloaded { settings, warning } => {
                assert!(!settings.next_word_prediction_enabled);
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
                assert_eq!(settings, Settings::default().without_learning());
                assert!(warning.is_some());
            }
            ReloadOutcome::Unchanged => panic!("expected a reload"),
        }
        // The warning is not repeated while the file stays the same.
        assert!(matches!(
            store.reload_if_changed(),
            ReloadOutcome::Unchanged
        ));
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

    #[test]
    fn unusable_file_keeps_previous_settings_with_learning_off() {
        let path = temp_path("unusable-keeps-previous");
        std::fs::write(&path, r#"{"prediction_count":3,"learning_enabled":true}"#)
            .expect("write settings");
        let (mut store, warning) = SettingsStore::new(Some(path.clone()));
        assert_eq!(warning, None);
        assert_eq!(store.settings().prediction_count, 3);
        assert!(store.settings().learning_enabled);

        std::fs::write(&path, r#"{"prediction_count":"#).expect("write broken settings");
        match store.reload_if_changed() {
            ReloadOutcome::Reloaded { settings, warning } => {
                assert_eq!(settings.prediction_count, 3);
                assert!(!settings.learning_enabled);
                let warning = warning.expect("warning for unusable file");
                assert!(warning.contains("learning is off"));
            }
            ReloadOutcome::Unchanged => panic!("expected a reload"),
        }
        assert_eq!(store.generation(), 2);

        std::fs::write(&path, r#"{"prediction_count":4}"#).expect("write fixed settings");
        match store.reload_if_changed() {
            ReloadOutcome::Reloaded { settings, warning } => {
                assert_eq!(settings.prediction_count, 4);
                assert!(settings.learning_enabled);
                assert_eq!(warning, None);
            }
            ReloadOutcome::Unchanged => panic!("expected a reload"),
        }
        assert_eq!(store.generation(), 3);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn startup_with_unusable_file_has_learning_off() {
        let path = temp_path("startup-unusable");
        std::fs::write(&path, b"{not json").expect("write broken settings");
        let (store, warning) = SettingsStore::new(Some(path.clone()));
        assert_eq!(store.settings(), Settings::default().without_learning());
        assert!(warning.is_some());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn unusable_learning_field_turns_learning_off_on_reload() {
        let path = temp_path("unusable-learning-field");
        std::fs::write(&path, r#"{"learning_enabled":true}"#).expect("write settings");
        let (mut store, warning) = SettingsStore::new(Some(path.clone()));
        assert_eq!(warning, None);
        assert!(store.settings().learning_enabled);

        std::fs::write(&path, r#"{"learning_enabled":"off"}"#).expect("write unusable learning");
        match store.reload_if_changed() {
            ReloadOutcome::Reloaded { settings, warning } => {
                assert!(!settings.learning_enabled);
                let warning = warning.expect("warning for unusable learning field");
                assert!(warning.contains("1 unusable field"));
            }
            ReloadOutcome::Unchanged => panic!("expected a reload"),
        }
        let _ = std::fs::remove_file(path);
    }

    fn write_user_dict(path: &Path, reading: &str, word: &str) {
        let json =
            format!(r#"{{"version":1,"entries":[{{"reading":"{reading}","word":"{word}"}}]}}"#);
        std::fs::write(path, json).expect("write user dictionary");
    }

    #[test]
    fn user_dict_absent_is_empty_without_warning() {
        let path = temp_path("user-dict-absent");
        let (mut store, dict, warning) = UserDictStore::new(Some(path.clone()));
        assert_eq!(warning, None);
        assert!(dict.is_empty());
        assert!(matches!(
            store.reload_if_changed(),
            UserDictReloadOutcome::Unchanged
        ));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn user_dict_created_file_is_reloaded_then_unchanged() {
        let path = temp_path("user-dict-created");
        let (mut store, dict, warning) = UserDictStore::new(Some(path.clone()));
        assert_eq!(warning, None);
        assert!(dict.is_empty());

        write_user_dict(&path, "へんかん", "変換");
        match store.reload_if_changed() {
            UserDictReloadOutcome::Reloaded { dict, warning } => {
                assert_eq!(warning, None);
                assert_eq!(dict.entries.len(), 1);
                assert_eq!(dict.entries[0].reading, "へんかん");
                assert_eq!(dict.entries[0].word, "変換");
            }
            UserDictReloadOutcome::Unchanged => panic!("expected a reload"),
        }
        assert!(matches!(
            store.reload_if_changed(),
            UserDictReloadOutcome::Unchanged
        ));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn user_dict_atomic_rename_with_same_length_is_detected() {
        let path = temp_path("user-dict-renamed");
        write_user_dict(&path, "へんかん", "変換");
        let (mut store, dict, warning) = UserDictStore::new(Some(path.clone()));
        assert_eq!(warning, None);
        assert_eq!(dict.entries.len(), 1);
        assert_eq!(dict.entries[0].word, "変換");

        // Same byte length as the file above, different word.
        let replacement = path.with_extension("json.tmp");
        write_user_dict(&replacement, "へんかん", "返還");
        std::fs::rename(&replacement, &path).expect("rename over user dictionary");

        match store.reload_if_changed() {
            UserDictReloadOutcome::Reloaded { dict, warning } => {
                assert_eq!(dict.entries.len(), 1);
                assert_eq!(dict.entries[0].word, "返還");
                assert_eq!(warning, None);
            }
            UserDictReloadOutcome::Unchanged => panic!("rename not detected"),
        }
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn user_dict_corrupt_file_warns_once_without_contents() {
        let path = temp_path("user-dict-corrupt");
        let (mut store, dict, warning) = UserDictStore::new(Some(path.clone()));
        assert_eq!(warning, None);
        assert!(dict.is_empty());

        std::fs::write(
            &path,
            r#"{"version":1,"entries":[{"reading":"よみ","word":"単語"},]}"#,
        )
        .expect("write corrupt user dictionary");
        match store.reload_if_changed() {
            UserDictReloadOutcome::Reloaded { dict, warning } => {
                assert!(dict.is_empty());
                let warning = warning.expect("corrupt file should warn");
                assert!(
                    !warning.contains("よみ"),
                    "warning must not include the reading"
                );
                assert!(
                    !warning.contains("単語"),
                    "warning must not include the word"
                );
            }
            UserDictReloadOutcome::Unchanged => panic!("expected a reload"),
        }
        // The warning is not repeated while the file stays the same.
        assert!(matches!(
            store.reload_if_changed(),
            UserDictReloadOutcome::Unchanged
        ));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn user_dict_deletion_restores_empty_dictionary() {
        let path = temp_path("user-dict-deleted");
        write_user_dict(&path, "へんかん", "変換");
        let (mut store, dict, warning) = UserDictStore::new(Some(path.clone()));
        assert_eq!(warning, None);
        assert_eq!(dict.entries.len(), 1);

        std::fs::remove_file(&path).expect("remove user dictionary");
        match store.reload_if_changed() {
            UserDictReloadOutcome::Reloaded { dict, warning } => {
                assert!(dict.is_empty());
                assert_eq!(warning, None);
            }
            UserDictReloadOutcome::Unchanged => panic!("deletion not detected"),
        }
    }

    #[test]
    fn is_learning_active_with_checks_all_combinations() {
        let base = Settings::default();
        let enabled = Settings {
            learning_enabled: true,
            ..base
        };
        let disabled = Settings {
            learning_enabled: false,
            ..base
        };

        assert!(is_learning_active_with(enabled, false));
        assert!(!is_learning_active_with(enabled, true));
        assert!(!is_learning_active_with(disabled, false));
        assert!(!is_learning_active_with(disabled, true));
    }

    #[test]
    fn toggle_secret_mode_flips_state() {
        // The mode is process-global; keep the whole sequence in one test and
        // leave it at the default so parallel tests are not affected.
        assert!(!secret_mode());
        assert!(toggle_secret_mode());
        assert!(secret_mode());
        assert!(!toggle_secret_mode());
        assert!(!secret_mode());
    }
}
