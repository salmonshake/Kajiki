//! Which Kajiki this is: the everyday build ("Kajiki") or the development
//! build ("Kajiki Dev"), installed side by side as separate input sources.
//!
//! `scripts/bundle.sh [--dev]` writes the bundle identifier and the
//! `KajikiDataName` key into Info.plist. Everything a build keeps for itself
//! follows from those two values, so the development build never touches the
//! everyday build's learning history, settings, logs or keychain key.

use std::path::PathBuf;
use std::sync::OnceLock;

use objc2_foundation::{NSBundle, NSString};

/// The everyday build's values; also used when there is no bundle (tests).
const DEFAULT_BUNDLE_ID: &str = "io.github.salmonshake.inputmethod.Kajiki";
const DEFAULT_DATA_NAME: &str = "Kajiki";

/// Kajiki was called ReMozc before 0.2.0. The everyday build takes over the
/// old folders (`migrate_legacy_folders`) and key (`history_key`).
pub(crate) const LEGACY_DATA_NAME: &str = "ReMozc";
pub(crate) const LEGACY_HISTORY_KEY_SERVICE: &str = "dev.remozc.inputmethod.ReMozc.history-key";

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
            .objectForInfoDictionaryKey(&NSString::from_str("KajikiDataName"))
            .and_then(|v| v.downcast::<NSString>().ok())
            .map(|name| name.to_string());
        Self::from_parts(bundle_id, data_name)
    }

    fn from_parts(bundle_id: Option<String>, data_name: Option<String>) -> Self {
        // Only accept what a Kajiki build would write: a reverse-DNS id of ours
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

    /// Whether this is the everyday build (the one that inherits ReMozc's data).
    pub(crate) fn is_everyday(&self) -> bool {
        self.bundle_id == DEFAULT_BUNDLE_ID && self.data_name == DEFAULT_DATA_NAME
    }

    /// Renames ReMozc's Application Support and Logs folders to this build's
    /// names, once: only for the everyday build, only when the new folder does
    /// not exist yet and the old one is a real directory owned by this user.
    /// Returns what was moved, for the log.
    pub(crate) fn migrate_legacy_folders(&self) -> Vec<String> {
        let mut moved = Vec::new();
        if !self.is_everyday() {
            return moved;
        }
        let Some(home) = home() else { return moved };
        for parent in ["Library/Application Support", "Library/Logs"] {
            let old = home.join(parent).join(LEGACY_DATA_NAME);
            let new = home.join(parent).join(&self.data_name);
            if move_if_ours(&old, &new) {
                moved.push(format!("{parent}/{LEGACY_DATA_NAME} -> {}", self.data_name));
            }
        }
        moved
    }
}

/// Renames `old` to `new` when `new` is absent and `old` is a directory (not
/// a link) owned by the current user.
fn move_if_ours(old: &std::path::Path, new: &std::path::Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    if std::fs::symlink_metadata(new).is_ok() {
        return false;
    }
    let Ok(meta) = std::fs::symlink_metadata(old) else {
        return false;
    };
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    meta.is_dir() && meta.uid() == uid && std::fs::rename(old, new).is_ok()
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
        assert_eq!(v.bundle_id, "io.github.salmonshake.inputmethod.Kajiki");
        assert_eq!(v.data_name, "Kajiki");
        assert_eq!(
            v.settings_notification(),
            "io.github.salmonshake.inputmethod.Kajiki.SettingsChanged"
        );
        assert_eq!(
            v.history_key_service(),
            "io.github.salmonshake.inputmethod.Kajiki.history-key"
        );
    }

    #[test]
    fn dev_build_has_its_own_names() {
        let v = Variant::from_parts(
            Some("io.github.salmonshake.inputmethod.KajikiDev".into()),
            Some("Kajiki Dev".into()),
        );
        assert_eq!(
            v.settings_notification(),
            "io.github.salmonshake.inputmethod.KajikiDev.SettingsChanged"
        );
        assert_eq!(
            v.history_key_service(),
            "io.github.salmonshake.inputmethod.KajikiDev.history-key"
        );
        assert!(
            v.data_dir()
                .is_none_or(|d| d.ends_with("Application Support/Kajiki Dev"))
        );
        assert!(v.log_dir().is_none_or(|d| d.ends_with("Logs/Kajiki Dev")));
    }

    #[test]
    fn legacy_folders_move_once_and_only_for_the_everyday_build() {
        let base = std::env::temp_dir().join(format!("kajiki-migrate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let old = base.join("ReMozc");
        let new = base.join("Kajiki");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("history.json"), b"x").unwrap();
        assert!(move_if_ours(&old, &new));
        assert!(new.join("history.json").exists() && !old.exists());
        // Never over an existing folder.
        std::fs::create_dir_all(&old).unwrap();
        assert!(!move_if_ours(&old, &new));
        assert!(old.exists());
        // Not through a link.
        let link_old = base.join("Link");
        std::os::unix::fs::symlink(&old, &link_old).unwrap();
        assert!(!move_if_ours(&link_old, &base.join("Other")));
        let _ = std::fs::remove_dir_all(&base);

        let dev = Variant::from_parts(
            Some("io.github.salmonshake.inputmethod.KajikiDev".into()),
            Some("Kajiki Dev".into()),
        );
        assert!(!dev.is_everyday());
        assert!(dev.migrate_legacy_folders().is_empty());
        assert!(Variant::from_parts(None, None).is_everyday());
    }

    #[test]
    fn unexpected_values_fall_back() {
        for name in ["", "..", "a/b", "../Kajiki", "x:y"] {
            assert_eq!(
                Variant::from_parts(None, Some(name.into())).data_name,
                "Kajiki",
                "{name:?}"
            );
        }
        assert_eq!(
            Variant::from_parts(Some("com.example.other".into()), None).bundle_id,
            "io.github.salmonshake.inputmethod.Kajiki"
        );
    }
}
