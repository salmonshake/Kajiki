//! User-facing settings and JSON persistence.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// Current settings file schema version.
pub const SETTINGS_VERSION: u32 = 1;

/// Default number of chars required before prediction starts.
pub const DEFAULT_PREDICTION_MIN_CHARS: usize = 1;
/// Minimum number of chars required before prediction starts.
pub const MIN_PREDICTION_MIN_CHARS: usize = 1;
/// Maximum number of chars required before prediction starts.
pub const MAX_PREDICTION_MIN_CHARS: usize = 3;

/// Default number of prediction candidates.
pub const DEFAULT_PREDICTION_COUNT: usize = 5;
/// Minimum number of prediction candidates.
pub const MIN_PREDICTION_COUNT: usize = 3;
/// Maximum number of prediction candidates.
pub const MAX_PREDICTION_COUNT: usize = 9;

/// Largest settings file that is read (the real one is well under 1 KiB).
const MAX_SETTINGS_FILE_BYTES: u64 = 1024 * 1024;

/// Punctuation style used when converting `,` and `.`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Punctuation {
    /// `、` and `。`
    #[default]
    ToutenKuten,
    /// `，` and `．`
    CommaPeriod,
    /// `、` and `．`
    ToutenPeriod,
    /// `，` and `。`
    CommaKuten,
}

impl Punctuation {
    /// Comma character for this style.
    pub fn comma(self) -> &'static str {
        match self {
            Self::ToutenKuten | Self::ToutenPeriod => "、",
            Self::CommaPeriod | Self::CommaKuten => "，",
        }
    }

    /// Period character for this style.
    pub fn period(self) -> &'static str {
        match self {
            Self::ToutenKuten | Self::CommaKuten => "。",
            Self::CommaPeriod | Self::ToutenPeriod => "．",
        }
    }
}

/// Character produced by the `/` key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SlashKey {
    /// `・`
    #[default]
    Nakaguro,
    /// `／`
    Slash,
}

impl SlashKey {
    /// Character for this slash-key style.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Nakaguro => "・",
            Self::Slash => "／",
        }
    }
}

/// Character produced by the `¥` key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum YenKey {
    /// `¥`
    #[default]
    Yen,
    /// `\`
    Backslash,
}

impl YenKey {
    /// Character for this yen-key style.
    pub fn as_char(self) -> char {
        match self {
            Self::Yen => '¥',
            Self::Backslash => '\\',
        }
    }
}

/// Font size used in the candidate window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CandidateFontSize {
    /// Small.
    Small,
    /// Medium (default).
    #[default]
    Medium,
    /// Large.
    Large,
}

/// Layout used in the candidate window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CandidateLayout {
    /// Vertical single-column list (default).
    #[default]
    List,
    /// Multi-column grid.
    Grid,
}

/// Language of Kajiki's own UI (candidate annotations, headers, menu items).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum UiLanguage {
    /// Follow the system's first preferred language (Japanese except for
    /// non-Japanese systems).
    #[default]
    System,
    /// Japanese.
    Ja,
    /// English.
    En,
}

/// Optional input modes that can be switched to in addition to Hiragana and Direct.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct InputModes {
    /// Full-width Katakana mode.
    pub katakana: bool,
    /// Full-width Roman (alphanumeric) mode.
    pub fullwidth_roman: bool,
    /// Half-width Katakana mode.
    pub halfwidth_katakana: bool,
}

impl Default for InputModes {
    fn default() -> Self {
        Self {
            katakana: true,
            fullwidth_roman: true,
            halfwidth_katakana: true,
        }
    }
}

/// Romaji conversion behavior derived from [`Settings`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RomajiConfig {
    /// Punctuation style.
    pub punctuation: Punctuation,
    /// Slash-key style.
    pub slash_key: SlashKey,
}

/// Persisted user settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Settings schema version.
    pub version: u32,
    /// Punctuation style.
    pub punctuation: Punctuation,
    /// Slash-key style.
    pub slash_key: SlashKey,
    /// Yen-key style.
    pub yen_key: YenKey,
    /// Whether to input full-width digits.
    pub fullwidth_digits: bool,
    /// Whether to always input a half-width space.
    pub space_halfwidth: bool,
    /// Whether to show predictions.
    pub prediction_enabled: bool,
    /// Number of chars required before prediction starts.
    pub prediction_min_chars: usize,
    /// Number of prediction candidates.
    pub prediction_count: usize,
    /// Candidate font size.
    pub candidate_font_size: CandidateFontSize,
    /// Candidate window layout.
    pub candidate_layout: CandidateLayout,
    /// Language of Kajiki's own UI.
    pub ui_language: UiLanguage,
    /// Optional input modes that can be switched to.
    pub input_modes: InputModes,
    /// Whether conversion learning is enabled.
    pub learning_enabled: bool,
    /// Whether emoji, symbol, and emoticon candidates are appended to
    /// segment candidates.
    pub emoji_candidates_enabled: bool,
    /// Whether romaji typo-correction candidates are shown in predictions.
    pub typo_correction_enabled: bool,
    /// Whether next-word (zero-query) predictions are shown right after committing.
    pub next_word_prediction_enabled: bool,
    /// Sequence number used to request a history reset.
    pub reset_history_seq: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: SETTINGS_VERSION,
            punctuation: Punctuation::default(),
            slash_key: SlashKey::default(),
            yen_key: YenKey::default(),
            fullwidth_digits: true,
            space_halfwidth: true,
            prediction_enabled: true,
            prediction_min_chars: DEFAULT_PREDICTION_MIN_CHARS,
            prediction_count: DEFAULT_PREDICTION_COUNT,
            candidate_font_size: CandidateFontSize::default(),
            candidate_layout: CandidateLayout::default(),
            ui_language: UiLanguage::default(),
            input_modes: InputModes::default(),
            learning_enabled: true,
            emoji_candidates_enabled: true,
            typo_correction_enabled: true,
            next_word_prediction_enabled: true,
            reset_history_seq: 0,
        }
    }
}

/// What reading the settings file found (see [`Settings::read_file`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsFile {
    /// There is no settings file.
    Missing,
    /// The file was read. `ignored` fields had values that do not fit: they
    /// kept their defaults, except `learning_enabled`, which is turned off.
    Read { settings: Settings, ignored: usize },
    /// The file could not be read or is not a JSON object. `reason` says why,
    /// never what the file holds.
    Unusable { reason: String },
}

impl SettingsFile {
    /// The settings to use and a warning for the log. A missing file gives the
    /// defaults. A file that cannot be used gives `fallback` (the settings in
    /// use until now, or the defaults at startup) with learning off: what the
    /// user chose cannot be known, and a file edited to stop learning must not
    /// start it again.
    pub fn into_settings(self, fallback: Settings) -> (Settings, Option<String>) {
        match self {
            Self::Missing => (Settings::default(), None),
            Self::Read {
                settings,
                ignored: 0,
            } => (settings, None),
            // Field names are not logged: only the settings app writes the
            // file, but a key could be anything.
            Self::Read { settings, ignored } => (
                settings,
                Some(format!(
                    "settings file has {ignored} unusable field(s); those use defaults \
                     (an unusable learning setting turns learning off)"
                )),
            ),
            Self::Unusable { reason } => (
                fallback.without_learning(),
                Some(format!("{reason}; learning is off until the file is fixed")),
            ),
        }
    }
}

impl Settings {
    /// These settings with learning turned off.
    pub fn without_learning(self) -> Self {
        Self {
            learning_enabled: false,
            ..self
        }
    }

    /// Clamp numeric fields to their supported ranges.
    pub fn normalized(mut self) -> Self {
        self.prediction_min_chars = self
            .prediction_min_chars
            .clamp(MIN_PREDICTION_MIN_CHARS, MAX_PREDICTION_MIN_CHARS);
        self.prediction_count = self
            .prediction_count
            .clamp(MIN_PREDICTION_COUNT, MAX_PREDICTION_COUNT);
        self
    }

    /// Romaji conversion behavior derived from these settings.
    pub fn romaji(self) -> RomajiConfig {
        RomajiConfig {
            punctuation: self.punctuation,
            slash_key: self.slash_key,
        }
    }

    /// Parse settings from a JSON byte slice and normalize them.
    pub fn from_json_slice(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice::<Self>(bytes).map(Self::normalized)
    }

    /// Parses settings field by field: a field whose value does not fit (an
    /// unknown enum value from a newer settings app, a wrong type) keeps its
    /// default and the other fields are still used, except that an unusable
    /// `learning_enabled` turns learning off rather than on. Returns the
    /// settings and how many fields were ignored. Fails only when the JSON
    /// itself is broken or is not an object.
    ///
    /// Only the fields of this schema are tried, one at a time, so the work
    /// does not grow with the number of keys in the file (unknown keys are
    /// ignored in any case).
    pub fn from_json_slice_lenient(bytes: &[u8]) -> Result<(Self, usize), serde_json::Error> {
        if let Ok(settings) = Self::from_json_slice(bytes) {
            return Ok((settings, 0));
        }
        let value: serde_json::Value = serde_json::from_slice(bytes)?;
        let serde_json::Value::Object(mut fields) = value else {
            // Same error a strict parse gives for a non-object document.
            return Self::from_json_slice(bytes).map(|s| (s, 0));
        };
        let mut merged = match serde_json::to_value(Self::default()) {
            Ok(serde_json::Value::Object(map)) => map,
            _ => return Ok((Self::default().without_learning(), 1)),
        };
        let known: Vec<String> = merged.keys().cloned().collect();
        let mut ignored = 0;
        let mut learning_unusable = false;
        for key in known {
            let Some(field) = fields.remove(&key) else {
                continue;
            };
            let previous = merged.insert(key.clone(), field);
            if serde_json::from_value::<Self>(serde_json::Value::Object(merged.clone())).is_err() {
                ignored += 1;
                learning_unusable |= key == "learning_enabled";
                if let Some(previous) = previous {
                    merged.insert(key, previous);
                }
            }
        }
        let settings = serde_json::from_value::<Self>(serde_json::Value::Object(merged))
            .map(Self::normalized)
            .unwrap_or_else(|_| Self::default().without_learning());
        let settings = if learning_unusable {
            settings.without_learning()
        } else {
            settings
        };
        Ok((settings, ignored))
    }

    /// Reads the settings file at `path` (see [`SettingsFile`]).
    pub fn read_file(path: &Path) -> SettingsFile {
        match crate::private_file::read_bounded_file(path, MAX_SETTINGS_FILE_BYTES) {
            Ok(bytes) => match Self::from_json_slice_lenient(&bytes) {
                Ok((settings, ignored)) => SettingsFile::Read { settings, ignored },
                Err(e) => SettingsFile::Unusable {
                    reason: format!(
                        "settings file is invalid (line {}, column {}, {:?})",
                        e.line(),
                        e.column(),
                        e.classify()
                    ),
                },
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => SettingsFile::Missing,
            Err(e) => SettingsFile::Unusable {
                reason: format!("settings could not be read ({:?})", e.kind()),
            },
        }
    }

    /// Loads settings from `path` at startup: the defaults when there is no
    /// file, the defaults with learning off when it cannot be used (see
    /// [`SettingsFile::into_settings`]), and a warning for the log.
    pub fn load_or_default(path: &Path) -> (Self, Option<String>) {
        Self::read_file(path).into_settings(Self::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unusable_field_keeps_the_others() {
        let json = br#"{"punctuation":"comma_period","candidate_layout":"spiral","prediction_count":7,"learning_enabled":"yes"}"#;
        let (s, ignored) = Settings::from_json_slice_lenient(json).expect("object");
        assert_eq!(ignored, 2);
        assert_eq!(s.punctuation, Punctuation::CommaPeriod);
        assert_eq!(s.prediction_count, 7);
        assert_eq!(s.candidate_layout, CandidateLayout::List);
        assert!(
            !s.learning_enabled,
            "an unusable learning_enabled turns learning off"
        );
        assert!(Settings::from_json_slice_lenient(b"{broken").is_err());
        assert!(Settings::from_json_slice_lenient(b"[1,2]").is_err());
    }

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "ime-core-settings-{}-{}-{}.json",
            std::process::id(),
            name,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time")
                .as_nanos()
        ))
    }

    #[test]
    fn defaults_are_current_behavior() {
        let settings = Settings::default();
        assert_eq!(settings.version, SETTINGS_VERSION);
        assert_eq!(settings.punctuation, Punctuation::ToutenKuten);
        assert_eq!(settings.slash_key, SlashKey::Nakaguro);
        assert_eq!(settings.yen_key, YenKey::Yen);
        assert!(settings.fullwidth_digits);
        assert!(settings.space_halfwidth);
        assert!(settings.prediction_enabled);
        assert_eq!(settings.prediction_min_chars, DEFAULT_PREDICTION_MIN_CHARS);
        assert_eq!(settings.prediction_count, DEFAULT_PREDICTION_COUNT);
        assert_eq!(settings.candidate_font_size, CandidateFontSize::Medium);
        assert_eq!(settings.candidate_layout, CandidateLayout::List);
        assert_eq!(settings.ui_language, UiLanguage::System);
        assert_eq!(
            settings.input_modes,
            InputModes {
                katakana: true,
                fullwidth_roman: true,
                halfwidth_katakana: true,
            }
        );
        assert!(settings.learning_enabled);
        assert!(settings.emoji_candidates_enabled);
        assert!(settings.typo_correction_enabled);
        assert!(settings.next_word_prediction_enabled);
        assert_eq!(settings.reset_history_seq, 0);
        assert_eq!(
            settings.romaji(),
            RomajiConfig {
                punctuation: Punctuation::ToutenKuten,
                slash_key: SlashKey::Nakaguro,
            }
        );
    }

    #[test]
    fn json_round_trip_preserves_values() {
        let settings = Settings {
            version: SETTINGS_VERSION,
            punctuation: Punctuation::CommaKuten,
            slash_key: SlashKey::Slash,
            yen_key: YenKey::Backslash,
            fullwidth_digits: false,
            space_halfwidth: false,
            prediction_enabled: false,
            prediction_min_chars: 3,
            prediction_count: 9,
            candidate_font_size: CandidateFontSize::Large,
            candidate_layout: CandidateLayout::Grid,
            ui_language: UiLanguage::En,
            input_modes: InputModes {
                katakana: false,
                fullwidth_roman: true,
                halfwidth_katakana: false,
            },
            learning_enabled: false,
            emoji_candidates_enabled: false,
            typo_correction_enabled: false,
            next_word_prediction_enabled: false,
            reset_history_seq: 42,
        };
        let json = serde_json::to_vec(&settings).expect("serialize settings");
        let parsed = Settings::from_json_slice(&json).expect("deserialize settings");
        assert_eq!(parsed, settings);
    }

    #[test]
    fn empty_object_uses_defaults() {
        let parsed = Settings::from_json_slice(b"{}").expect("parse empty object");
        assert_eq!(parsed, Settings::default());
    }

    #[test]
    fn missing_keys_are_filled_with_defaults() {
        let parsed =
            Settings::from_json_slice(br#"{"punctuation":"comma_period","prediction_count":7}"#)
                .expect("parse partial settings");
        assert_eq!(parsed.punctuation, Punctuation::CommaPeriod);
        assert_eq!(parsed.prediction_count, 7);
        assert_eq!(parsed.slash_key, SlashKey::Nakaguro);
        assert_eq!(parsed.yen_key, YenKey::Yen);
        assert!(parsed.fullwidth_digits);
        assert!(parsed.space_halfwidth);
        assert!(parsed.prediction_enabled);
        assert_eq!(parsed.prediction_min_chars, DEFAULT_PREDICTION_MIN_CHARS);
        assert_eq!(parsed.candidate_font_size, CandidateFontSize::Medium);
        assert_eq!(parsed.candidate_layout, CandidateLayout::List);
        assert_eq!(parsed.ui_language, UiLanguage::System);
        assert_eq!(parsed.input_modes, InputModes::default());
        assert!(parsed.learning_enabled);
        assert!(parsed.emoji_candidates_enabled);
        assert!(parsed.typo_correction_enabled);
        assert!(parsed.next_word_prediction_enabled);
        assert_eq!(parsed.reset_history_seq, 0);
    }

    #[test]
    fn next_word_prediction_can_be_disabled_in_json() {
        let parsed = Settings::from_json_slice(br#"{"next_word_prediction_enabled":false}"#)
            .expect("parse next_word_prediction_enabled");
        assert!(!parsed.next_word_prediction_enabled);

        let parsed = Settings::from_json_slice(br#"{"next_word_prediction_enabled":true}"#)
            .expect("parse next_word_prediction_enabled");
        assert!(parsed.next_word_prediction_enabled);
    }

    #[test]
    fn typo_correction_can_be_disabled_in_json() {
        let parsed = Settings::from_json_slice(br#"{"typo_correction_enabled":false}"#)
            .expect("parse typo_correction_enabled");
        assert!(!parsed.typo_correction_enabled);

        let parsed = Settings::from_json_slice(br#"{"typo_correction_enabled":true}"#)
            .expect("parse typo_correction_enabled");
        assert!(parsed.typo_correction_enabled);
    }

    #[test]
    fn emoji_candidates_can_be_disabled_in_json() {
        let parsed = Settings::from_json_slice(br#"{"emoji_candidates_enabled":false}"#)
            .expect("parse emoji_candidates_enabled");
        assert!(!parsed.emoji_candidates_enabled);
    }

    #[test]
    fn input_modes_default_to_all_enabled() {
        let settings = Settings::default();
        assert_eq!(settings.input_modes, InputModes::default());
        assert!(settings.input_modes.katakana);
        assert!(settings.input_modes.fullwidth_roman);
        assert!(settings.input_modes.halfwidth_katakana);
    }

    #[test]
    fn partial_input_modes_json_fills_missing_modes_with_true() {
        let parsed = Settings::from_json_slice(br#"{"input_modes":{"halfwidth_katakana":false}}"#)
            .expect("parse partial input_modes");
        assert!(parsed.input_modes.katakana);
        assert!(parsed.input_modes.fullwidth_roman);
        assert!(!parsed.input_modes.halfwidth_katakana);
    }

    #[test]
    fn input_modes_round_trip() {
        let settings = Settings {
            input_modes: InputModes {
                katakana: false,
                fullwidth_roman: true,
                halfwidth_katakana: false,
            },
            ..Settings::default()
        };
        let json = serde_json::to_vec(&settings).expect("serialize input_modes");
        let parsed = Settings::from_json_slice(&json).expect("deserialize input_modes");
        assert_eq!(parsed.input_modes, settings.input_modes);
    }

    #[test]
    fn ui_language_parses_known_values() {
        for (json, expected) in [
            (
                br#"{"ui_language":"system"}"#.as_slice(),
                UiLanguage::System,
            ),
            (br#"{"ui_language":"ja"}"#.as_slice(), UiLanguage::Ja),
            (br#"{"ui_language":"en"}"#.as_slice(), UiLanguage::En),
        ] {
            let parsed = Settings::from_json_slice(json).expect("parse ui_language");
            assert_eq!(parsed.ui_language, expected);
        }
    }

    #[test]
    fn missing_ui_language_uses_system() {
        let parsed = Settings::from_json_slice(br#"{"punctuation":"comma_period"}"#)
            .expect("parse settings without ui_language");
        assert_eq!(parsed.ui_language, UiLanguage::System);
    }

    #[test]
    fn candidate_layout_parses_known_values() {
        for (json, expected) in [
            (
                br#"{"candidate_layout":"list"}"#.as_slice(),
                CandidateLayout::List,
            ),
            (
                br#"{"candidate_layout":"grid"}"#.as_slice(),
                CandidateLayout::Grid,
            ),
        ] {
            let parsed = Settings::from_json_slice(json).expect("parse candidate_layout");
            assert_eq!(parsed.candidate_layout, expected);
        }
    }

    #[test]
    fn invalid_candidate_layout_falls_back_alone_with_warning() {
        let path = temp_path("invalid-candidate-layout");
        std::fs::write(
            &path,
            br#"{"candidate_layout":"columns","punctuation":"comma_period"}"#,
        )
        .expect("write invalid candidate layout settings");
        let (settings, warning) = Settings::load_or_default(&path);
        std::fs::remove_file(&path).expect("remove invalid candidate layout settings");

        // Only the unusable field falls back; the valid one is kept.
        assert_eq!(settings.candidate_layout, CandidateLayout::List);
        assert_eq!(settings.punctuation, Punctuation::CommaPeriod);
        let warning = warning.expect("warning for invalid candidate layout");
        assert!(warning.contains("1 unusable field"));
        assert!(!warning.contains("columns"));
    }

    #[test]
    fn unknown_keys_are_ignored() {
        let parsed = Settings::from_json_slice(
            br#"{
                "punctuation": "touten_period",
                "input_style": "kana",
                "future_option": "grid",
                "typo_correction": true,
                "display_language": "ja"
            }"#,
        )
        .expect("unknown keys are ignored");
        assert_eq!(parsed.punctuation, Punctuation::ToutenPeriod);
        assert_eq!(parsed.slash_key, SlashKey::Nakaguro);
        // `typo_correction` is a different key, so it does not set the flag.
        assert!(parsed.typo_correction_enabled);
    }

    #[test]
    fn out_of_range_numbers_are_clamped() {
        let low = Settings::from_json_slice(br#"{"prediction_min_chars":0,"prediction_count":0}"#)
            .expect("parse low values");
        assert_eq!(low.prediction_min_chars, MIN_PREDICTION_MIN_CHARS);
        assert_eq!(low.prediction_count, MIN_PREDICTION_COUNT);

        let high =
            Settings::from_json_slice(br#"{"prediction_min_chars":99,"prediction_count":99}"#)
                .expect("parse high values");
        assert_eq!(high.prediction_min_chars, MAX_PREDICTION_MIN_CHARS);
        assert_eq!(high.prediction_count, MAX_PREDICTION_COUNT);
    }

    #[test]
    fn missing_file_uses_defaults_without_warning() {
        let path = temp_path("missing");
        let (settings, warning) = Settings::load_or_default(&path);
        assert_eq!(settings, Settings::default());
        assert!(warning.is_none());
    }

    #[test]
    fn broken_json_uses_defaults_with_warning() {
        let path = temp_path("broken");
        std::fs::write(&path, b"{ this is not json").expect("write broken settings");
        let (settings, warning) = Settings::load_or_default(&path);
        std::fs::remove_file(&path).expect("remove broken settings");

        assert_eq!(settings, Settings::default().without_learning());
        let warning = warning.expect("warning for broken json");
        assert!(warning.contains("settings file is invalid"));
        assert!(warning.contains("learning is off"));
        assert!(!warning.contains("this is not json"));
    }

    #[test]
    fn unusable_learning_setting_turns_learning_off() {
        let path = temp_path("unusable-learning");
        for json in [
            br#"{"learning_enabled":0}"#.as_slice(),
            br#"{"learning_enabled":"no"}"#.as_slice(),
            br#"{"learning_enabled":null}"#.as_slice(),
        ] {
            std::fs::write(&path, json).expect("write unusable learning settings");
            let (settings, warning) = Settings::load_or_default(&path);
            assert!(!settings.learning_enabled);
            let warning = warning.expect("warning for unusable learning setting");
            assert!(warning.contains("1 unusable field"));
        }
        std::fs::remove_file(&path).expect("remove unusable learning settings");
    }

    #[test]
    fn another_unusable_field_leaves_learning_as_written() {
        let (settings, ignored) = Settings::from_json_slice_lenient(
            br#"{"learning_enabled":false,"candidate_layout":"spiral"}"#,
        )
        .expect("object parses");
        assert_eq!(ignored, 1);
        assert!(!settings.learning_enabled);

        let (settings, ignored) = Settings::from_json_slice_lenient(
            br#"{"learning_enabled":true,"candidate_layout":"spiral"}"#,
        )
        .expect("object parses");
        assert_eq!(ignored, 1);
        assert!(settings.learning_enabled);
    }

    #[test]
    fn unreadable_file_turns_learning_off() {
        let path = temp_path("dir");
        std::fs::create_dir(&path).expect("create directory at settings path");
        let (settings, warning) = Settings::load_or_default(&path);
        assert_eq!(settings, Settings::default().without_learning());
        let warning = warning.expect("warning for unreadable settings");
        assert!(warning.contains("could not be read"));
        assert!(warning.contains("learning is off"));
        std::fs::remove_dir(&path).expect("remove directory at settings path");
    }

    #[test]
    fn read_file_reports_each_case() {
        let missing = temp_path("read-missing");
        assert_eq!(Settings::read_file(&missing), SettingsFile::Missing);

        let valid = temp_path("read-valid");
        std::fs::write(&valid, br#"{"prediction_count":7}"#).expect("write valid settings");
        match Settings::read_file(&valid) {
            SettingsFile::Read { settings, ignored } => {
                assert_eq!(ignored, 0);
                assert_eq!(settings.prediction_count, 7);
            }
            other => panic!("expected a read file, got {other:?}"),
        }
        std::fs::remove_file(&valid).expect("remove valid settings");

        let broken = temp_path("read-broken");
        std::fs::write(&broken, b"{ broken").expect("write broken settings");
        assert!(matches!(
            Settings::read_file(&broken),
            SettingsFile::Unusable { .. }
        ));
        std::fs::remove_file(&broken).expect("remove broken settings");

        let fallback = Settings {
            prediction_count: 7,
            ..Settings::default()
        };
        let (settings, warning) =
            SettingsFile::Unusable { reason: "x".into() }.into_settings(fallback);
        assert_eq!(
            settings,
            Settings {
                prediction_count: 7,
                learning_enabled: false,
                ..Settings::default()
            }
        );
        assert!(warning.is_some());
        assert_eq!(
            SettingsFile::Missing.into_settings(fallback),
            (Settings::default(), None)
        );
    }

    // Before, every key of the file was tried with a copy of the whole map:
    // about 3 s for 16,000 keys in a release build, and quadratic.
    #[test]
    fn many_unknown_keys_parse_quickly() {
        let mut json = String::from(r#"{"learning_enabled":"no""#);
        for i in 0..50_000 {
            json.push_str(&format!(r#","k{i}":0"#));
        }
        json.push('}');
        let bytes = json.into_bytes();
        assert!(bytes.len() < 1024 * 1024);

        let started = std::time::Instant::now();
        let (settings, ignored) = Settings::from_json_slice_lenient(&bytes).expect("object parses");
        let elapsed = started.elapsed();

        assert_eq!(ignored, 1);
        assert!(!settings.learning_enabled);
        assert!(elapsed < std::time::Duration::from_secs(5));
    }

    #[test]
    fn invalid_enum_falls_back_alone_with_warning() {
        let path = temp_path("invalid-enum");
        std::fs::write(&path, br#"{"punctuation":"fullwidth","slash_key":"slash"}"#)
            .expect("write invalid enum settings");
        let (settings, warning) = Settings::load_or_default(&path);
        std::fs::remove_file(&path).expect("remove invalid enum settings");

        assert_eq!(settings.punctuation, Punctuation::default());
        assert_eq!(settings.slash_key, SlashKey::Slash);
        let warning = warning.expect("warning for invalid enum");
        assert!(warning.contains("1 unusable field"));
        assert!(!warning.contains("fullwidth"));
    }

    #[test]
    fn valid_file_loads_normalized_values() {
        let path = temp_path("valid");
        std::fs::write(
            &path,
            br#"{"punctuation":"comma_kuten","prediction_count":99}"#,
        )
        .expect("write valid settings");
        let (settings, warning) = Settings::load_or_default(&path);
        std::fs::remove_file(&path).expect("remove valid settings");

        assert!(warning.is_none());
        assert_eq!(settings.punctuation, Punctuation::CommaKuten);
        assert_eq!(settings.prediction_count, MAX_PREDICTION_COUNT);
    }

    /// The settings app (Swift, settings-app/) defines this schema a second
    /// time. Both sides read data/test/settings/all-fields.json and must write
    /// it back unchanged, so a field added on one side only fails a test:
    /// here when the app knows a field this crate does not, in
    /// SettingsCoreTests the other way round.
    #[test]
    fn shared_fixture_matches_this_schema() {
        let bytes = include_bytes!("../../../data/test/settings/all-fields.json");
        let fixture: serde_json::Value = serde_json::from_slice(bytes).expect("fixture is JSON");
        let (settings, ignored) = Settings::from_json_slice_lenient(bytes).expect("fixture parses");
        assert_eq!(ignored, 0, "every field of the fixture is usable");
        let written = serde_json::to_value(settings).expect("settings serialize");
        assert_eq!(
            written, fixture,
            "the fixture and this schema must list the same fields; update both \
             data/test/settings/all-fields.json and the settings app"
        );
        // Every value differs from the default (the version aside), so a field
        // that is silently dropped while reading shows up above.
        let defaults = serde_json::to_value(Settings::default()).expect("defaults serialize");
        for (key, value) in fixture.as_object().expect("fixture is an object") {
            if key != "version" {
                assert_ne!(
                    defaults.get(key),
                    Some(value),
                    "{key} must not be the default"
                );
            }
        }
    }
}
