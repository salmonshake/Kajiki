//! Localized UI strings, candidate annotations, and accessibility labels.

use gpui::SharedString;

/// UI language derived from macOS preferred languages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Locale {
    #[default]
    Ja,
    En,
}

impl Locale {
    /// Returns `Ja` if the first preferred language starts with `"ja"` (or if empty),
    /// otherwise returns `En`.
    pub fn from_preferred(langs: &[&str]) -> Self {
        let Some(first) = langs.first() else {
            return Self::Ja;
        };
        if first.len() >= 2 && first[..2].eq_ignore_ascii_case("ja") {
            Self::Ja
        } else {
            Self::En
        }
    }
}

/// Candidate annotation shown in the trailing column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Annotation {
    FullWidth,
    HalfWidth,
    PlatformDependent,
    OldKanji,
    Name,
    Company,
    ProperNoun,
    Date,
    Other(SharedString),
}

impl Annotation {
    /// Returns the localized display label for this annotation.
    pub fn label(&self, locale: Locale) -> SharedString {
        match (self, locale) {
            (Self::FullWidth, Locale::Ja) => SharedString::new_static("[全]"),
            (Self::FullWidth, Locale::En) => SharedString::new_static("Full-width"),
            (Self::HalfWidth, Locale::Ja) => SharedString::new_static("[半]"),
            (Self::HalfWidth, Locale::En) => SharedString::new_static("Half-width"),
            (Self::PlatformDependent, Locale::Ja) => SharedString::new_static("環境依存"),
            (Self::PlatformDependent, Locale::En) => {
                SharedString::new_static("Platform-dependent")
            }
            (Self::OldKanji, Locale::Ja) => SharedString::new_static("旧字体"),
            (Self::OldKanji, Locale::En) => SharedString::new_static("Old kanji"),
            (Self::Name, Locale::Ja) => SharedString::new_static("人名"),
            (Self::Name, Locale::En) => SharedString::new_static("Name"),
            (Self::Company, Locale::Ja) => SharedString::new_static("企業"),
            (Self::Company, Locale::En) => SharedString::new_static("Company"),
            (Self::ProperNoun, Locale::Ja) => SharedString::new_static("固有名詞"),
            (Self::ProperNoun, Locale::En) => SharedString::new_static("Proper noun"),
            (Self::Date, Locale::Ja) => SharedString::new_static("日付"),
            (Self::Date, Locale::En) => SharedString::new_static("Date"),
            (Self::Other(text), _) => text.clone(),
        }
    }
}

pub fn footer_next_hint(locale: Locale) -> &'static str {
    match locale {
        Locale::Ja => "Space 次へ",
        Locale::En => "Space Next",
    }
}

pub fn prediction_title(locale: Locale) -> &'static str {
    match locale {
        Locale::Ja => "予測",
        Locale::En => "Prediction",
    }
}

pub fn prediction_hint_unselected(locale: Locale) -> &'static str {
    match locale {
        Locale::Ja => "Tab で選択",
        Locale::En => "Tab to select",
    }
}

pub fn prediction_hint_selected(locale: Locale) -> &'static str {
    match locale {
        Locale::Ja => "Enter で確定",
        Locale::En => "Enter to commit",
    }
}

pub fn mode_name_hiragana(locale: Locale) -> &'static str {
    match locale {
        Locale::Ja => "ひらがな",
        Locale::En => "Hiragana",
    }
}

pub fn mode_name_full_katakana(locale: Locale) -> &'static str {
    match locale {
        Locale::Ja => "全角カタカナ",
        Locale::En => "Full-width Katakana",
    }
}

pub fn mode_name_half_alpha(locale: Locale) -> &'static str {
    match locale {
        Locale::Ja => "半角英数",
        Locale::En => "Half-width Alphanumeric",
    }
}

pub fn mode_name_full_alpha(locale: Locale) -> &'static str {
    match locale {
        Locale::Ja => "全角英数",
        Locale::En => "Full-width Alphanumeric",
    }
}

pub fn mode_name_half_katakana(locale: Locale) -> &'static str {
    match locale {
        Locale::Ja => "半角カタカナ",
        Locale::En => "Half-width Katakana",
    }
}

/// Formats the VoiceOver announcement for a conversion candidate (1-based index).
pub fn a11y_candidate(
    text: &str,
    annotation: Option<&Annotation>,
    index_one_based: usize,
    total: usize,
    locale: Locale,
) -> String {
    match (locale, annotation) {
        (Locale::Ja, None) => format!("{text}、{total}件中{index_one_based}番目"),
        (Locale::Ja, Some(ann)) => {
            let label = ann.label(locale);
            format!("{text}、{label}、{total}件中{index_one_based}番目")
        }
        (Locale::En, None) => format!("{text}, {index_one_based} of {total}"),
        (Locale::En, Some(ann)) => {
            let label = ann.label(locale);
            format!("{text}, {label}, {index_one_based} of {total}")
        }
    }
}

/// Formats the VoiceOver announcement for a prediction candidate.
pub fn a11y_prediction(text: &str, locale: Locale) -> String {
    match locale {
        Locale::Ja => format!("予測候補、{text}"),
        Locale::En => format!("Prediction, {text}"),
    }
}

/// Formats the VoiceOver announcement for the input-mode HUD.
pub fn a11y_input_mode(mode_name: &str, locale: Locale) -> String {
    match locale {
        Locale::Ja => format!("入力モード: {mode_name}"),
        Locale::En => format!("Input mode: {mode_name}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locale_from_preferred_detects_ja_and_en() {
        assert_eq!(Locale::from_preferred(&[]), Locale::Ja);
        assert_eq!(Locale::from_preferred(&["ja"]), Locale::Ja);
        assert_eq!(Locale::from_preferred(&["ja-JP", "en-US"]), Locale::Ja);
        assert_eq!(Locale::from_preferred(&["en-US", "ja-JP"]), Locale::En);
        assert_eq!(Locale::from_preferred(&["fr"]), Locale::En);
    }

    #[test]
    fn all_annotations_have_ja_and_en_labels() {
        let variants = [
            Annotation::FullWidth,
            Annotation::HalfWidth,
            Annotation::PlatformDependent,
            Annotation::OldKanji,
            Annotation::Name,
            Annotation::Company,
            Annotation::ProperNoun,
            Annotation::Date,
            Annotation::Other("カスタム".into()),
        ];
        for ann in &variants {
            assert!(!ann.label(Locale::Ja).is_empty());
            assert!(!ann.label(Locale::En).is_empty());
        }
        assert_eq!(Annotation::FullWidth.label(Locale::Ja).as_ref(), "[全]");
        assert_eq!(Annotation::FullWidth.label(Locale::En).as_ref(), "Full-width");
    }

    #[test]
    fn a11y_strings_match_spec() {
        assert_eq!(
            a11y_candidate("記者", None, 1, 27, Locale::Ja),
            "記者、27件中1番目"
        );
        assert_eq!(
            a11y_candidate("貴社", Some(&Annotation::Company), 4, 27, Locale::En),
            "貴社, Company, 4 of 27"
        );
        assert_eq!(
            a11y_prediction("今日はいい天気ですね", Locale::Ja),
            "予測候補、今日はいい天気ですね"
        );
        assert_eq!(
            a11y_input_mode(mode_name_hiragana(Locale::En), Locale::En),
            "Input mode: Hiragana"
        );
    }
}
