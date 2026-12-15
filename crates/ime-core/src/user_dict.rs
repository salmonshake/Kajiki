//! User dictionary loading and the validated, search-oriented view of it.
//!
//! `UserDictionary` is the on-disk JSON representation. It is sanitized on load
//! (invalid entries are dropped, duplicates removed, and the entry count capped)
//! before being compiled into [`ResolvedUserDict`], which the lattice builder and
//! prediction can search cheaply by reading prefix.

use std::ops::Range;
use std::path::Path;

use ime_dict::Dictionary;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};

/// Current user dictionary file schema version.
pub const USER_DICT_VERSION: u32 = 1;
/// Maximum number of entries kept from a user dictionary.
pub const MAX_USER_DICT_ENTRIES: usize = 10_000;
/// Maximum spelling length in characters.
pub const MAX_READING_CHARS: usize = 64;
/// Maximum surface length in characters.
pub const MAX_WORD_CHARS: usize = 256;

/// Largest user dictionary file that is read: room for [`MAX_USER_DICT_ENTRIES`]
/// entries of the longest allowed reading and word, several times over.
const MAX_USER_DICT_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// Cost assigned to the first user dictionary entry of a reading.
pub const USER_DICT_COST: i32 = 500;

/// Part of speech assigned to a user dictionary entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum UserPos {
    /// Common noun.
    #[default]
    Noun,
    /// Personal name.
    PersonalName,
    /// Place name.
    PlaceName,
    /// Proper noun.
    ProperNoun,
    /// Abbreviation.
    Abbreviation,
}

/// One user dictionary entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserDictEntry {
    /// Kana spelling.
    pub reading: String,
    /// Surface form.
    pub word: String,
    /// Part of speech; defaults to [`UserPos::Noun`] when omitted.
    #[serde(default)]
    pub pos: UserPos,
}

/// User dictionary JSON document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserDictionary {
    /// Schema version.
    pub version: u32,
    /// Dictionary entries, in file order.
    pub entries: Vec<UserDictEntry>,
}

impl Default for UserDictionary {
    fn default() -> Self {
        Self {
            version: USER_DICT_VERSION,
            entries: Vec::new(),
        }
    }
}

impl UserDictionary {
    /// Returns `true` when the dictionary has no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Parses and sanitizes a user dictionary from JSON bytes.
    ///
    /// Entries with an empty/invalid reading or word are dropped, duplicate
    /// `(reading, word)` pairs keep the first occurrence, and excess entries are
    /// truncated to [`MAX_USER_DICT_ENTRIES`].
    pub fn from_json_slice(bytes: &[u8]) -> Result<(Self, Option<String>), serde_json::Error> {
        let mut dictionary: Self = serde_json::from_slice(bytes)?;

        let mut seen: FxHashSet<(String, String)> = FxHashSet::default();
        dictionary.entries.retain(|entry| {
            if !is_valid_reading(&entry.reading) || !is_valid_word(&entry.word) {
                return false;
            }
            seen.insert((entry.reading.clone(), entry.word.clone()))
        });

        let warning = if dictionary.entries.len() > MAX_USER_DICT_ENTRIES {
            dictionary.entries.truncate(MAX_USER_DICT_ENTRIES);
            Some(format!(
                "user dictionary exceeded {} entries; truncated",
                MAX_USER_DICT_ENTRIES
            ))
        } else {
            None
        };

        Ok((dictionary, warning))
    }

    /// Loads a user dictionary from `path`, falling back to defaults.
    ///
    /// A missing file yields the default dictionary without a warning. Other IO
    /// errors and invalid JSON yield the default dictionary with a warning that
    /// never includes the file contents.
    pub fn load_or_default(path: &Path) -> (Self, Option<String>) {
        match crate::private_file::read_private_file(path, MAX_USER_DICT_FILE_BYTES) {
            Ok(bytes) => match Self::from_json_slice(&bytes) {
                Ok((dictionary, warning)) => (dictionary, warning),
                Err(e) => (
                    Self::default(),
                    Some(format!(
                        "user dictionary file is invalid (line {}, column {}, {:?}); ignoring",
                        e.line(),
                        e.column(),
                        e.classify()
                    )),
                ),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Self::default(), None),
            Err(e) => (
                Self::default(),
                Some(format!(
                    "user dictionary could not be read ({:?}); ignoring",
                    e.kind()
                )),
            ),
        }
    }
}

fn is_valid_reading(reading: &str) -> bool {
    !reading.is_empty()
        && reading.chars().count() <= MAX_READING_CHARS
        && !reading.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn is_valid_word(word: &str) -> bool {
    !word.is_empty()
        && word.chars().count() <= MAX_WORD_CHARS
        && !word.chars().any(|c| c.is_control())
}

/// A user dictionary entry with its resolved POS ids and lattice cost.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedUserEntry {
    pub word: String,
    pub pos: UserPos,
    pub lid: u16,
    pub rid: u16,
    pub cost: i32,
}

/// Entries sharing one reading, sorted by reading in [`ResolvedUserDict`].
#[allow(dead_code)]
struct ReadingGroup {
    reading: String,
    entries: Vec<ResolvedUserEntry>,
}

/// User dictionary compiled into groups and indexes for prefix lookup.
#[allow(dead_code)]
pub(crate) struct ResolvedUserDict {
    groups: Vec<ReadingGroup>,
    by_first_char: FxHashMap<char, Range<usize>>,
    first_char_bloom: [u64; 16],
}

/// Resolves a user-facing POS to a dictionary POS id.
///
/// Each POS tries progressively broader names and finally `fallback_id`.
#[allow(dead_code)]
pub(crate) fn resolve_pos(dict: &Dictionary, pos: UserPos, fallback_id: u16) -> u16 {
    match pos {
        UserPos::Noun | UserPos::Abbreviation => dict.find_pos("名詞,一般").unwrap_or(fallback_id),
        UserPos::PersonalName => dict
            .find_pos("名詞,固有名詞,人名,一般")
            .or_else(|| dict.find_pos("名詞,固有名詞,人名"))
            .or_else(|| dict.find_pos("名詞,固有名詞"))
            .or_else(|| dict.find_pos("名詞,一般"))
            .unwrap_or(fallback_id),
        UserPos::PlaceName => dict
            .find_pos("名詞,固有名詞,地域,一般")
            .or_else(|| dict.find_pos("名詞,固有名詞,地域"))
            .or_else(|| dict.find_pos("名詞,固有名詞"))
            .or_else(|| dict.find_pos("名詞,一般"))
            .unwrap_or(fallback_id),
        UserPos::ProperNoun => dict
            .find_pos("名詞,固有名詞,一般")
            .or_else(|| dict.find_pos("名詞,固有名詞"))
            .or_else(|| dict.find_pos("名詞,一般"))
            .unwrap_or(fallback_id),
    }
}

#[allow(dead_code)]
#[inline]
fn bloom_index(c: char) -> usize {
    ((c as u32).wrapping_mul(0x9E37_79B9) >> 22) as usize
}

#[allow(dead_code)]
impl ResolvedUserDict {
    /// Compiles a user dictionary into reading groups and prefix indexes.
    ///
    /// The `k`-th entry of a reading is assigned `USER_DICT_COST + k`.
    pub(crate) fn resolve(user_dict: &UserDictionary, dict: &Dictionary, fallback_id: u16) -> Self {
        let mut by_reading: FxHashMap<&str, Vec<&UserDictEntry>> = FxHashMap::default();
        for entry in &user_dict.entries {
            by_reading
                .entry(entry.reading.as_str())
                .or_default()
                .push(entry);
        }

        let mut readings: Vec<&str> = by_reading.keys().copied().collect();
        readings.sort_unstable();

        let mut groups: Vec<ReadingGroup> = Vec::with_capacity(readings.len());
        let mut by_first_char: FxHashMap<char, Range<usize>> = FxHashMap::default();
        let mut first_char_bloom = [0u64; 16];
        let mut current_first: Option<char> = None;

        for reading in readings {
            let index = groups.len();
            let entries = by_reading.remove(reading).unwrap_or_default();
            let resolved: Vec<ResolvedUserEntry> = entries
                .into_iter()
                .enumerate()
                .map(|(k, entry)| {
                    let pos_id = resolve_pos(dict, entry.pos, fallback_id);
                    ResolvedUserEntry {
                        word: entry.word.clone(),
                        pos: entry.pos,
                        lid: pos_id,
                        rid: pos_id,
                        cost: USER_DICT_COST + k as i32,
                    }
                })
                .collect();

            let group = ReadingGroup {
                reading: reading.to_string(),
                entries: resolved,
            };
            if let Some(c) = group.reading.chars().next() {
                let bit = bloom_index(c);
                first_char_bloom[bit / 64] |= 1u64 << (bit % 64);
                if current_first == Some(c) {
                    if let Some(range) = by_first_char.get_mut(&c) {
                        range.end = index + 1;
                    }
                } else {
                    by_first_char.insert(c, index..index + 1);
                    current_first = Some(c);
                }
            } else {
                current_first = None;
            }
            groups.push(group);
        }

        Self {
            groups,
            by_first_char,
            first_char_bloom,
        }
    }

    /// Returns `true` when there are no resolved entries.
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// Returns `false` when no reading can start with `c` (Bloom filter check).
    #[inline]
    pub fn may_start_with(&self, c: char) -> bool {
        let bit = bloom_index(c);
        self.first_char_bloom[bit / 64] & (1u64 << (bit % 64)) != 0
    }

    /// Calls `f(reading_byte_len, entry)` for every entry whose reading is a
    /// prefix of `input`.
    pub fn for_each_prefix(&self, input: &str, mut f: impl FnMut(usize, &ResolvedUserEntry)) {
        let Some(c) = input.chars().next() else {
            return;
        };
        let Some(range) = self.by_first_char.get(&c) else {
            return;
        };
        for group in &self.groups[range.clone()] {
            if input.starts_with(&group.reading) {
                for entry in &group.entries {
                    f(group.reading.len(), entry);
                }
            }
        }
    }

    /// Calls `f(reading, entry)` for every entry whose reading starts with
    /// `prefix` and is strictly longer than it.
    pub fn for_each_completion(&self, prefix: &str, mut f: impl FnMut(&str, &ResolvedUserEntry)) {
        let mut index = self
            .groups
            .partition_point(|group| group.reading.as_str() < prefix);
        let prefix_chars = prefix.chars().count();
        while let Some(group) = self.groups.get(index) {
            if !group.reading.starts_with(prefix) {
                break;
            }
            if group.reading.chars().count() > prefix_chars {
                for entry in &group.entries {
                    f(&group.reading, entry);
                }
            }
            index += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::subset_dictionary;
    use serde_json::json;

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "ime-core-user-dict-{}-{}-{}.json",
            std::process::id(),
            name,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time")
                .as_nanos()
        ))
    }

    fn entry(reading: &str, word: &str, pos: UserPos) -> UserDictEntry {
        UserDictEntry {
            reading: reading.to_string(),
            word: word.to_string(),
            pos,
        }
    }

    #[test]
    fn json_round_trip_preserves_entries_and_pos() {
        let dictionary = UserDictionary {
            version: USER_DICT_VERSION,
            entries: vec![
                entry("とうきょう", "東京", UserPos::PlaceName),
                entry("かんじ", "漢字", UserPos::Noun),
                entry("やまだ", "山田", UserPos::PersonalName),
            ],
        };
        let json = serde_json::to_vec(&dictionary).expect("serialize user dictionary");
        assert!(
            std::str::from_utf8(&json)
                .expect("utf8 json")
                .contains("\"pos\":\"place_name\"")
        );

        let (parsed, warning) =
            UserDictionary::from_json_slice(&json).expect("parse serialized dictionary");
        assert!(warning.is_none());
        assert_eq!(parsed, dictionary);
    }

    #[test]
    fn empty_json_uses_default_version() {
        let (dictionary, warning) =
            UserDictionary::from_json_slice(b"{}").expect("parse empty object");
        assert!(warning.is_none());
        assert_eq!(dictionary, UserDictionary::default());
        assert_eq!(dictionary.version, USER_DICT_VERSION);
        assert!(dictionary.is_empty());
        assert_eq!(dictionary.len(), 0);
    }

    #[test]
    fn missing_pos_defaults_to_noun() {
        let (dictionary, warning) = UserDictionary::from_json_slice(
            r#"{"version":1,"entries":[{"reading":"てすと","word":"テスト"}]}"#.as_bytes(),
        )
        .expect("parse entry without pos");
        assert!(warning.is_none());
        assert_eq!(dictionary.entries.len(), 1);
        assert_eq!(dictionary.entries[0].pos, UserPos::Noun);
    }

    #[test]
    fn unknown_fields_are_ignored() {
        let (dictionary, warning) = UserDictionary::from_json_slice(
            r#"{
                "version": 1,
                "future_option": true,
                "entries": [
                    {"reading":"てすと","word":"テスト","pos":"abbreviation","future":7}
                ]
            }"#
            .as_bytes(),
        )
        .expect("unknown fields are ignored");
        assert!(warning.is_none());
        assert_eq!(dictionary.entries.len(), 1);
        assert_eq!(dictionary.entries[0].pos, UserPos::Abbreviation);
    }

    #[test]
    fn invalid_entries_are_dropped_and_duplicates_removed() {
        let too_long_reading = "あ".repeat(MAX_READING_CHARS + 1);
        let too_long_word = "あ".repeat(MAX_WORD_CHARS + 1);
        let value = json!({
            "version": 1,
            "entries": [
                {"reading": "", "word": "空読み"},
                {"reading": " あ", "word": "先頭空白"},
                {"reading": "あ い", "word": "途中空白"},
                {"reading": "あ\tい", "word": "タブ"},
                {"reading": "あ\nい", "word": "改行"},
                {"reading": "あ\u{0007}い", "word": "制御"},
                {"reading": too_long_reading, "word": "長い読み"},
                {"reading": "よみ", "word": ""},
                {"reading": "よみ", "word": "改\n行"},
                {"reading": "よみ", "word": "制御\u{0007}"},
                {"reading": "よみ", "word": too_long_word},
                {"reading": "よみ", "word": "スペース 入り"},
                {"reading": "よみ", "word": "重複"},
                {"reading": "よみ", "word": "重複"}
            ]
        });
        let json = serde_json::to_vec(&value).expect("serialize invalid entries");

        let (dictionary, warning) =
            UserDictionary::from_json_slice(&json).expect("parse invalid entries");
        assert!(warning.is_none());
        assert_eq!(dictionary.len(), 2);
        assert_eq!(dictionary.entries[0].word, "スペース 入り");
        assert_eq!(dictionary.entries[1].word, "重複");
    }

    #[test]
    fn entries_at_length_limits_are_kept() {
        let value = json!({
            "version": 1,
            "entries": [
                {
                    "reading": "あ".repeat(MAX_READING_CHARS),
                    "word": "あ".repeat(MAX_WORD_CHARS)
                }
            ]
        });
        let json = serde_json::to_vec(&value).expect("serialize limit entries");
        let (dictionary, warning) = UserDictionary::from_json_slice(&json).expect("parse limits");
        assert!(warning.is_none());
        assert_eq!(dictionary.len(), 1);
    }

    #[test]
    fn excess_entries_are_truncated_with_warning() {
        let entries: Vec<UserDictEntry> = (0..=MAX_USER_DICT_ENTRIES)
            .map(|i| entry(&format!("よみ{i:05}"), &format!("語{i:05}"), UserPos::Noun))
            .collect();
        let dictionary = UserDictionary {
            version: USER_DICT_VERSION,
            entries,
        };
        let json = serde_json::to_vec(&dictionary).expect("serialize large dictionary");

        let (parsed, warning) =
            UserDictionary::from_json_slice(&json).expect("parse large dictionary");
        assert_eq!(parsed.len(), MAX_USER_DICT_ENTRIES);
        assert_eq!(
            warning.as_deref(),
            Some("user dictionary exceeded 10000 entries; truncated")
        );
        assert_eq!(parsed.entries[0].word, "語00000");
        assert_eq!(
            parsed.entries[MAX_USER_DICT_ENTRIES - 1].word,
            format!("語{:05}", MAX_USER_DICT_ENTRIES - 1)
        );
    }

    #[test]
    fn missing_file_uses_defaults_without_warning() {
        let path = temp_path("missing");
        let (dictionary, warning) = UserDictionary::load_or_default(&path);
        assert_eq!(dictionary, UserDictionary::default());
        assert!(warning.is_none());
    }

    #[test]
    fn broken_json_uses_defaults_and_warning_hides_contents() {
        let path = temp_path("broken");
        std::fs::write(
            &path,
            r#"{"version":1,"entries":[{"reading":"ひみつ","word":"秘密"}"#.as_bytes(),
        )
        .expect("write broken user dictionary");
        let (dictionary, warning) = UserDictionary::load_or_default(&path);
        std::fs::remove_file(&path).expect("remove broken user dictionary");

        assert_eq!(dictionary, UserDictionary::default());
        let warning = warning.expect("warning for broken json");
        assert!(warning.starts_with("user dictionary file is invalid"));
        assert!(!warning.contains("ひみつ"));
        assert!(!warning.contains("秘密"));
    }

    fn sample_resolved(dict: &Dictionary) -> ResolvedUserDict {
        let user_dict = UserDictionary {
            version: USER_DICT_VERSION,
            entries: vec![
                entry("とうきょう", "東京", UserPos::PlaceName),
                entry("かんじ", "漢字", UserPos::Noun),
                entry("とうきょう", "東郷", UserPos::PersonalName),
                entry("とう", "塔", UserPos::Noun),
                entry("とうきょうと", "東京都", UserPos::ProperNoun),
            ],
        };
        ResolvedUserDict::resolve(&user_dict, dict, 0)
    }

    #[test]
    fn resolve_pos_follows_fallback_chain() {
        let dict = subset_dictionary();
        assert_eq!(resolve_pos(&dict, UserPos::Noun, 99), 1);
        assert_eq!(resolve_pos(&dict, UserPos::Abbreviation, 99), 1);
        assert_eq!(resolve_pos(&dict, UserPos::PlaceName, 99), 3);
        assert_eq!(resolve_pos(&dict, UserPos::PersonalName, 99), 3);
        assert_eq!(resolve_pos(&dict, UserPos::ProperNoun, 99), 3);
    }

    #[test]
    fn resolve_groups_sorted_readings_and_costs() {
        let dict = subset_dictionary();
        let resolved = sample_resolved(&dict);

        assert!(!resolved.is_empty());
        assert_eq!(resolved.groups.len(), 4);
        assert_eq!(resolved.groups[0].reading, "かんじ");
        assert_eq!(resolved.groups[1].reading, "とう");
        assert_eq!(resolved.groups[2].reading, "とうきょう");
        assert_eq!(resolved.groups[3].reading, "とうきょうと");

        let tokyo = &resolved.groups[2].entries;
        assert_eq!(tokyo.len(), 2);
        assert_eq!(tokyo[0].word, "東京");
        assert_eq!(tokyo[0].cost, USER_DICT_COST);
        assert_eq!(tokyo[0].pos, UserPos::PlaceName);
        assert_eq!(tokyo[0].lid, 3);
        assert_eq!(tokyo[0].rid, 3);
        assert_eq!(tokyo[1].word, "東郷");
        assert_eq!(tokyo[1].cost, USER_DICT_COST + 1);

        assert_eq!(resolved.by_first_char.get(&'か'), Some(&(0..1)));
        assert_eq!(resolved.by_first_char.get(&'と'), Some(&(1..4)));
        assert_eq!(resolved.by_first_char.get(&'あ'), None);
    }

    #[test]
    fn may_start_with_uses_first_char_bloom() {
        let dict = subset_dictionary();
        let resolved = sample_resolved(&dict);
        assert!(resolved.may_start_with('と'));
        assert!(resolved.may_start_with('か'));
        assert!(!resolved.may_start_with('あ'));
        assert!(!resolved.may_start_with('東'));
    }

    #[test]
    fn for_each_prefix_matches_readings_that_prefix_the_input() {
        let dict = subset_dictionary();
        let resolved = sample_resolved(&dict);

        let mut matches = Vec::new();
        resolved.for_each_prefix("とう", |len, entry| {
            matches.push((len, entry.word.clone()));
        });
        assert_eq!(matches, vec![(6, "塔".to_string())]);

        let mut matches = Vec::new();
        resolved.for_each_prefix("とうきょう", |len, entry| {
            matches.push((len, entry.word.clone()));
        });
        assert_eq!(
            matches,
            vec![
                (6, "塔".to_string()),
                (15, "東京".to_string()),
                (15, "東郷".to_string()),
            ]
        );

        let mut matches = Vec::new();
        resolved.for_each_prefix("とうきょうと", |len, entry| {
            matches.push((len, entry.word.clone()));
        });
        assert_eq!(
            matches,
            vec![
                (6, "塔".to_string()),
                (15, "東京".to_string()),
                (15, "東郷".to_string()),
                (18, "東京都".to_string()),
            ]
        );

        let mut matches = Vec::new();
        resolved.for_each_prefix("かんじ", |len, entry| {
            matches.push((len, entry.word.clone()));
        });
        assert_eq!(matches, vec![(9, "漢字".to_string())]);

        let mut matches = Vec::new();
        resolved.for_each_prefix("あ", |len, entry| {
            matches.push((len, entry.word.clone()));
        });
        assert!(matches.is_empty());

        let mut matches = Vec::new();
        resolved.for_each_prefix("", |len, entry| {
            matches.push((len, entry.word.clone()));
        });
        assert!(matches.is_empty());
    }

    #[test]
    fn for_each_completion_lists_strictly_longer_readings() {
        let dict = subset_dictionary();
        let resolved = sample_resolved(&dict);

        let mut completions = Vec::new();
        resolved.for_each_completion("とう", |reading, entry| {
            completions.push((reading.to_string(), entry.word.clone()));
        });
        assert_eq!(
            completions,
            vec![
                ("とうきょう".to_string(), "東京".to_string()),
                ("とうきょう".to_string(), "東郷".to_string()),
                ("とうきょうと".to_string(), "東京都".to_string()),
            ]
        );

        let mut completions = Vec::new();
        resolved.for_each_completion("とうきょう", |reading, entry| {
            completions.push((reading.to_string(), entry.word.clone()));
        });
        assert_eq!(
            completions,
            vec![("とうきょうと".to_string(), "東京都".to_string())]
        );

        let mut completions = Vec::new();
        resolved.for_each_completion("かんじ", |reading, entry| {
            completions.push((reading.to_string(), entry.word.clone()));
        });
        assert!(completions.is_empty());

        let mut completions = Vec::new();
        resolved.for_each_completion("とうきょうと", |reading, entry| {
            completions.push((reading.to_string(), entry.word.clone()));
        });
        assert!(completions.is_empty());

        let mut completions = Vec::new();
        resolved.for_each_completion("ぬ", |reading, entry| {
            completions.push((reading.to_string(), entry.word.clone()));
        });
        assert!(completions.is_empty());

        let mut completions = Vec::new();
        resolved.for_each_completion("", |reading, entry| {
            completions.push((reading.to_string(), entry.word.clone()));
        });
        assert_eq!(completions.len(), 5);
    }

    #[test]
    fn empty_resolved_dictionary_is_searchable() {
        let dict = subset_dictionary();
        let resolved = ResolvedUserDict::resolve(&UserDictionary::default(), &dict, 0);

        assert!(resolved.is_empty());
        assert!(!resolved.may_start_with('と'));

        let mut called = false;
        resolved.for_each_prefix("と", |_, _| called = true);
        assert!(!called);

        resolved.for_each_completion("と", |_, _| called = true);
        assert!(!called);
    }
}
