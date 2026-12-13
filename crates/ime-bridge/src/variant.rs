//! Which ReMozc this is: the everyday build ("ReMozc") or the development
//! build ("ReMozc Dev"), installed side by side as separate input sources.
//!
//! `scripts/bundle.sh [--dev]` writes the bundle identifier and the
//! `ReMozcDataName` key into Info.plist. Everything a build keeps for itself
//! follows from those two values, so the development build never touches the
//! everyday build's learning history, settings, logs or keychain key.

use std::path::PathBuf;
use std::sync::OnceLock;

use objc2_foundation::{NSBundle, NSString};

/// The everyday build's values; also used when there is no bundle (tests).
const DEFAULT_BUNDLE_ID: &str = "dev.remozc.inputmethod.ReMozc";
const DEFAULT_DATA_NAME: &str = "ReMozc";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Variant {
    /// The input method's bundle identifier.
    pub(crate) bundle_id: String,
    /// The folder name under Application Support and Logs.
    pub(crate) data_name: String,
}

impl Variant {
    fn from_bundle() -> Self {
        let bundle = NSBundle::mainBundle();
        let bundle_id = bundle.bundleIdentifier().map(|id| id.to_string());
        let data_name = bundle
            .objectForInfoDictionaryKey(&NSString::from_str("ReMozcDataName"))
            .and_then(|v| v.downcast::<NSString>().ok())
            .map(|name| name.to_string());
        Self::from_parts(bundle_id, data_name)
    }

    fn from_parts(bundle_id: Option<String>, data_name: Option<String>) -> Self {
        // Only accept what a ReMozc build would write: a reverse-DNS id of ours
        // and a plain folder name. Anything else falls back to the defaults.
        let bundle_id = bundle_id
            .filter(|id| id.starts_with(DEFAULT_BUNDLE_ID) && !id.contains('/'))
            .unwrap_or_else(|| DEFAULT_BUNDLE_ID.to_string());
        let data_name = data_name
            .filter(|name| is_plain_folder_name(name))
            .unwrap_or_else(|| DEFAULT_DATA_NAME.to_string());
        Variant {
            bundle_id,
            data_name,
        }
    }

    /// `~/Library/Application Support/<data name>`.
    pub(crate) fn data_dir(&self) -> Option<PathBuf> {
        home().map(|home| {
            home.join("Library/Application Support")
                .join(&self.data_name)
        })
    }

    /// `~/Library/Logs/<data name>`.
    pub(crate) fn log_dir(&self) -> Option<PathBuf> {
        home().map(|home| home.join("Library/Logs").join(&self.data_name))
    }

    /// The distributed notification the settings app posts after saving.
    pub(crate) fn settings_notification(&self) -> String {
        format!("{}.SettingsChanged", self.bundle_id)
    }

    /// The keychain service of the history encryption key.
    pub(crate) fn history_key_service(&self) -> String {
        format!("{}.history-key", self.bundle_id)
    }
}

fn is_plain_folder_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name != "."
        && name != ".."
        && !name.contains(['/', '\0', ':'])
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// This build's variant, read from the main bundle once.
pub(crate) fn current() -> &'static Variant {
    static VARIANT: OnceLock<Variant> = OnceLock::new();
    VARIANT.get_or_init(Variant::from_bundle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everyday_values_are_the_defaults() {
        let v = Variant::from_parts(None, None);
        assert_eq!(v.bundle_id, "dev.remozc.inputmethod.ReMozc");
        assert_eq!(v.data_name, "ReMozc");
        assert_eq!(
            v.settings_notification(),
            "dev.remozc.inputmethod.ReMozc.SettingsChanged"
        );
        assert_eq!(
            v.history_key_service(),
            "dev.remozc.inputmethod.ReMozc.history-key"
        );
    }

    #[test]
    fn dev_build_has_its_own_names() {
        let v = Variant::from_parts(
            Some("dev.remozc.inputmethod.ReMozcDev".into()),
            Some("ReMozc Dev".into()),
        );
        assert_eq!(
            v.settings_notification(),
            "dev.remozc.inputmethod.ReMozcDev.SettingsChanged"
        );
        assert_eq!(
            v.history_key_service(),
            "dev.remozc.inputmethod.ReMozcDev.history-key"
        );
        assert!(
            v.data_dir()
                .is_none_or(|d| d.ends_with("Application Support/ReMozc Dev"))
        );
        assert!(v.log_dir().is_none_or(|d| d.ends_with("Logs/ReMozc Dev")));
    }

    #[test]
    fn unexpected_values_fall_back() {
        for name in ["", "..", "a/b", "../ReMozc", "x:y"] {
            assert_eq!(
                Variant::from_parts(None, Some(name.into())).data_name,
                "ReMozc",
                "{name:?}"
            );
        }
        assert_eq!(
            Variant::from_parts(Some("com.example.other".into()), None).bundle_id,
            "dev.remozc.inputmethod.ReMozc"
        );
    }
}
