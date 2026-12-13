use std::cmp::Reverse;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::candidate::Candidate;

/// 保持する最大件数。超えたら最も古いものから消す。
pub const MAX_ENTRIES: usize = 50_000;

/// 学習した文節区切りの最大件数。超えたら最も古いものから消す。
pub const MAX_BOUNDARIES: usize = 5_000;

/// 局所的な変更区間として学習する最小の文字数。
pub const MIN_SUBSTRING_BOUNDARY_CHARS: usize = 4;

/// 文節区切りを学習する読みの最大文字数。
pub const MAX_BOUNDARY_KEY_CHARS: usize = 64;

/// Maximum number of distinct preceding surfaces kept in bigram history.
pub const MAX_BIGRAM_KEYS: usize = 2_000;

/// Maximum number of following surfaces kept per preceding surface.
pub const MAX_BIGRAMS_PER_KEY: usize = 16;

/// Maximum number of chars for a surface stored in bigram history.
pub const MAX_BIGRAM_SURFACE_CHARS: usize = 20;

/// Returns true if `s` is eligible as a prev/next surface in bigram history
/// (non-empty, within length cap, no control chars, not purely whitespace or
/// sentence-ending punctuation).
pub fn is_bigram_surface(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    let char_count = s.chars().count();
    if char_count == 0 || char_count > MAX_BIGRAM_SURFACE_CHARS {
        return false;
    }
    if s.chars().any(char::is_control) {
        return false;
    }
    !s.chars().all(|c| {
        c.is_whitespace()
            || matches!(
                c,
                '、' | '。' | '，' | '．' | ',' | '.' | '!' | '?' | '！' | '？'
            )
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub count: u32,
    /// record した時点の論理時計（大きいほど新しい）
    pub last_used: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoundaryEntry {
    /// Segment lengths in chars; all > 0 and summing to the key's char count.
    pub lengths: Vec<u16>,
    pub count: u32,
    pub last_used: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UserHistory {
    /// キーは format!("{reading}\t{surface}")
    entries: HashMap<String, HistoryEntry>,
    clock: u64,
    /// Last reset sequence applied; older resets are ignored. Missing from
    /// histories saved before resets existed, hence the default.
    #[serde(default)]
    reset_seq: u64,
    /// Reading -> learned segment char lengths.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    boundaries: HashMap<String, BoundaryEntry>,
    /// Preceding committed surface -> following committed surfaces.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    bigrams: HashMap<String, HashMap<String, HistoryEntry>>,
}

fn make_key(reading: &str, surface: &str) -> String {
    format!("{reading}\t{surface}")
}

impl UserHistory {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn reset_seq(&self) -> u64 {
        self.reset_seq
    }

    /// Applies a reset request that is newer than the last one seen. Replaying
    /// the same sequence again (for example after learning more) does nothing.
    /// Returns whether the history was cleared.
    pub fn reset_if_newer(&mut self, seq: u64) -> bool {
        if seq <= self.reset_seq {
            return false;
        }
        self.entries.clear();
        self.boundaries.clear();
        self.bigrams.clear();
        self.clock = 0;
        self.reset_seq = seq;
        true
    }

    /// clock を 1 進め、count を飽和加算で +1、last_used = clock。件数が MAX_ENTRIES を超えたら prune(MAX_ENTRIES)。
    /// reading か surface が空なら何もしない。
    pub fn record(&mut self, reading: &str, surface: &str) {
        if reading.is_empty() || surface.is_empty() {
            return;
        }
        self.clock = self.clock.saturating_add(1);
        let key = make_key(reading, surface);
        let entry = self.entries.entry(key).or_insert(HistoryEntry {
            count: 0,
            last_used: self.clock,
        });
        entry.count = entry.count.saturating_add(1);
        entry.last_used = self.clock;
        if self.entries.len() > MAX_ENTRIES {
            self.prune(MAX_ENTRIES);
        }
    }

    pub fn has_boundaries(&self) -> bool {
        !self.boundaries.is_empty()
    }

    pub fn boundary_len(&self) -> usize {
        self.boundaries.len()
    }

    pub fn get_boundary(&self, reading: &str) -> Option<&BoundaryEntry> {
        if self.boundaries.is_empty() {
            return None;
        }
        self.boundaries.get(reading)
    }

    /// 読みに対する文節の文字数区切りを記録する。不正な入力（空読み・制御文字・
    /// 長さ 0・合計不一致・長すぎる読み）は無視する。
    pub fn record_boundary(&mut self, reading: &str, lengths: &[usize]) {
        if reading.is_empty() || reading.chars().any(char::is_control) || lengths.is_empty() {
            return;
        }
        let total_chars = reading.chars().count();
        if total_chars == 0 || total_chars > MAX_BOUNDARY_KEY_CHARS {
            return;
        }
        if lengths
            .iter()
            .any(|&len| len == 0 || len > u16::MAX as usize)
        {
            return;
        }
        if lengths.iter().sum::<usize>() != total_chars {
            return;
        }
        self.clock = self.clock.saturating_add(1);
        let new_lengths: Vec<u16> = lengths.iter().map(|&len| len as u16).collect();
        match self.boundaries.get_mut(reading) {
            Some(entry) => {
                entry.lengths = new_lengths;
                entry.count = entry.count.saturating_add(1);
                entry.last_used = self.clock;
            }
            None => {
                self.boundaries.insert(
                    reading.to_string(),
                    BoundaryEntry {
                        lengths: new_lengths,
                        count: 1,
                        last_used: self.clock,
                    },
                );
            }
        }
        if self.boundaries.len() > MAX_BOUNDARIES {
            self.prune_boundaries(MAX_BOUNDARIES);
        }
    }

    /// 区切りの修正を学習する。全体を記録したうえで、初期と最終で共通しない
    /// 最小の変更区間だけを部分読みとして追加で記録する。
    pub fn record_boundary_edit(
        &mut self,
        reading: &str,
        initial_lengths: &[usize],
        final_lengths: &[usize],
    ) {
        if reading.is_empty() || reading.chars().any(char::is_control) {
            return;
        }
        if initial_lengths == final_lengths {
            return;
        }
        let total_chars = reading.chars().count();
        if initial_lengths.is_empty() || final_lengths.is_empty() {
            return;
        }
        if initial_lengths.contains(&0) || final_lengths.contains(&0) {
            return;
        }
        if initial_lengths.iter().sum::<usize>() != total_chars
            || final_lengths.iter().sum::<usize>() != total_chars
        {
            return;
        }

        if total_chars <= MAX_BOUNDARY_KEY_CHARS {
            self.record_boundary(reading, final_lengths);
        }

        let mut init_bounds = Vec::with_capacity(initial_lengths.len() + 1);
        init_bounds.push(0);
        let mut acc = 0usize;
        for &len in initial_lengths {
            acc += len;
            init_bounds.push(acc);
        }
        let mut final_bounds = Vec::with_capacity(final_lengths.len() + 1);
        final_bounds.push(0);
        let mut acc = 0usize;
        for &len in final_lengths {
            acc += len;
            final_bounds.push(acc);
        }

        // Common boundary positions, ascending, via a two-pointer merge.
        let mut common = Vec::new();
        let (mut i, mut j) = (0usize, 0usize);
        while i < init_bounds.len() && j < final_bounds.len() {
            match init_bounds[i].cmp(&final_bounds[j]) {
                std::cmp::Ordering::Less => i += 1,
                std::cmp::Ordering::Greater => j += 1,
                std::cmp::Ordering::Equal => {
                    common.push(init_bounds[i]);
                    i += 1;
                    j += 1;
                }
            }
        }

        let mut edits: Vec<(String, Vec<usize>)> = Vec::new();
        for pair in common.windows(2) {
            let (c_start, c_end) = (pair[0], pair[1]);
            // The whole string is already recorded above.
            if c_start == 0 && c_end == total_chars {
                continue;
            }
            let span_chars = c_end - c_start;
            if !(MIN_SUBSTRING_BOUNDARY_CHARS..=MAX_BOUNDARY_KEY_CHARS).contains(&span_chars) {
                continue;
            }
            let (Ok(init_start), Ok(init_end)) = (
                init_bounds.binary_search(&c_start),
                init_bounds.binary_search(&c_end),
            ) else {
                continue;
            };
            let (Ok(final_start), Ok(final_end)) = (
                final_bounds.binary_search(&c_start),
                final_bounds.binary_search(&c_end),
            ) else {
                continue;
            };
            let init_sub = &initial_lengths[init_start..init_end];
            let final_sub = &final_lengths[final_start..final_end];
            if init_sub == final_sub {
                continue;
            }
            let sub_reading: String = reading.chars().skip(c_start).take(span_chars).collect();
            edits.push((sub_reading, final_sub.to_vec()));
        }
        for (sub_reading, final_sub) in edits {
            self.record_boundary(&sub_reading, &final_sub);
        }
    }

    /// last_used の大きい順に max 件だけ残す。
    pub fn prune_boundaries(&mut self, max: usize) {
        if self.boundaries.len() <= max {
            return;
        }
        if max == 0 {
            self.boundaries.clear();
            return;
        }
        let mut items: Vec<(String, BoundaryEntry)> = self.boundaries.drain().collect();
        items.sort_by_key(|(_, entry)| Reverse(entry.last_used));
        items.truncate(max);
        self.boundaries = items.into_iter().collect();
    }

    pub fn bigram_key_len(&self) -> usize {
        self.bigrams.len()
    }

    /// 確定の並び `prev -> next` を記録する。bigram 対象外の入力は無視する。
    pub fn record_bigram(&mut self, prev: &str, next: &str) {
        if !is_bigram_surface(prev) || !is_bigram_surface(next) {
            return;
        }
        self.clock = self.clock.saturating_add(1);
        let followers = self.bigrams.entry(prev.to_string()).or_default();
        let entry = followers.entry(next.to_string()).or_insert(HistoryEntry {
            count: 0,
            last_used: self.clock,
        });
        entry.count = entry.count.saturating_add(1);
        entry.last_used = self.clock;
        if followers.len() > MAX_BIGRAMS_PER_KEY {
            let oldest = followers
                .iter()
                .min_by(|(a_key, a_entry), (b_key, b_entry)| {
                    a_entry
                        .last_used
                        .cmp(&b_entry.last_used)
                        .then_with(|| a_key.cmp(b_key))
                })
                .map(|(key, _)| key.clone());
            if let Some(key) = oldest {
                followers.remove(&key);
            }
        }
        if self.bigrams.len() > MAX_BIGRAM_KEYS {
            self.prune_bigrams(MAX_BIGRAM_KEYS);
        }
    }

    /// `prev` の次に確定された surface を、新しさ・回数・辞書順で並べて返す。
    pub fn next_words(&self, prev: &str) -> Vec<(String, HistoryEntry)> {
        let Some(followers) = self.bigrams.get(prev) else {
            return Vec::new();
        };
        let mut words: Vec<(String, HistoryEntry)> = followers
            .iter()
            .map(|(next, entry)| (next.clone(), *entry))
            .collect();
        words.sort_by(|a, b| {
            Reverse(a.1.last_used)
                .cmp(&Reverse(b.1.last_used))
                .then_with(|| Reverse(a.1.count).cmp(&Reverse(b.1.count)))
                .then_with(|| a.0.cmp(&b.0))
        });
        words
    }

    /// 各キーの最新 `last_used` の降順（同値はキー昇順）に max_keys 件だけ残す。
    pub fn prune_bigrams(&mut self, max_keys: usize) {
        if self.bigrams.len() <= max_keys {
            return;
        }
        if max_keys == 0 {
            self.bigrams.clear();
            return;
        }
        let mut items: Vec<(String, u64, HashMap<String, HistoryEntry>)> = self
            .bigrams
            .drain()
            .map(|(key, followers)| {
                let max_last_used = followers
                    .values()
                    .map(|entry| entry.last_used)
                    .max()
                    .unwrap_or(0);
                (key, max_last_used, followers)
            })
            .collect();
        items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        items.truncate(max_keys);
        self.bigrams = items
            .into_iter()
            .map(|(key, _, followers)| (key, followers))
            .collect();
    }

    /// 候補そのもの（candidate.reading, candidate.surface）と、candidate.words の各 (reading, surface) を record する。
    pub fn record_candidate(&mut self, candidate: &Candidate) {
        self.record(&candidate.reading, &candidate.surface);
        for (reading, surface) in &candidate.words {
            self.record(reading, surface);
        }
    }

    pub fn get(&self, reading: &str, surface: &str) -> Option<HistoryEntry> {
        if self.entries.is_empty() {
            return None;
        }
        self.entries.get(&make_key(reading, surface)).copied()
    }

    /// 候補を並べ替える（安定）: 履歴のある候補（キーは各候補の reading と surface）を先頭に集め、last_used の大きい順に並べる。
    /// 履歴の無い候補は元の相対順のまま後ろに続く。
    pub fn rerank(&self, candidates: &mut Vec<Candidate>) {
        if self.entries.is_empty() || candidates.len() <= 1 {
            return;
        }
        let mut with_history: Vec<(u64, Candidate)> = Vec::new();
        let mut without_history: Vec<Candidate> = Vec::new();
        for cand in candidates.drain(..) {
            if let Some(entry) = self.get(&cand.reading, &cand.surface) {
                with_history.push((entry.last_used, cand));
            } else {
                without_history.push(cand);
            }
        }
        with_history.sort_by_key(|(last_used, _)| Reverse(*last_used));
        candidates.extend(with_history.into_iter().map(|(_, cand)| cand));
        candidates.extend(without_history);
    }

    /// last_used の大きい順に max 件だけ残す。
    pub fn prune(&mut self, max: usize) {
        if self.entries.len() <= max {
            return;
        }
        if max == 0 {
            self.entries.clear();
            return;
        }
        let mut items: Vec<(String, HistoryEntry)> = self.entries.drain().collect();
        items.sort_by_key(|(_, entry)| Reverse(entry.last_used));
        items.truncate(max);
        self.entries = items.into_iter().collect();
    }

    /// 消したら true。
    pub fn forget(&mut self, reading: &str, surface: &str) -> bool {
        self.entries.remove(&make_key(reading, surface)).is_some()
    }

    /// Entries whose reading starts with `prefix` and is longer than it
    /// (in chars), newest first (`last_used` descending), as (reading, surface, entry).
    pub fn starting_with(&self, prefix: &str) -> Vec<(String, String, HistoryEntry)> {
        if self.entries.is_empty() {
            return Vec::new();
        }
        let prefix_chars = prefix.chars().count();
        let mut matches: Vec<(String, String, HistoryEntry)> = self
            .entries
            .iter()
            .filter_map(|(key, &entry)| {
                let (reading, surface) = key.split_once('\t')?;
                if reading.starts_with(prefix) && reading.chars().count() > prefix_chars {
                    Some((reading.to_string(), surface.to_string(), entry))
                } else {
                    None
                }
            })
            .collect();
        matches.sort_by_key(|(_, _, entry)| Reverse(entry.last_used));
        matches
    }

    /// Collects all distinct readings currently stored in `entries`.
    pub fn collect_readings(&self) -> rustc_hash::FxHashSet<String> {
        self.entries
            .keys()
            .filter_map(|k| k.split_once('\t').map(|(r, _)| r.to_string()))
            .collect()
    }

    /// JSON で保存する。親ディレクトリが無ければ作る。path に ".tmp" を付けたファイル（例: history.json → history.json.tmp）に書いてから rename する。
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let bytes = serde_json::to_vec(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        let tmp_path = PathBuf::from(tmp);
        // The history is what the user typed: readable by the user only. Flush
        // it to disk before the rename, so a crash or power loss right after
        // leaves either the old file or the complete new one, never a torn one.
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp_path)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp_path, path)?;
        Ok(())
    }

    /// 読み込む。ファイルが無い（ErrorKind::NotFound）なら Ok(UserHistory::default())。
    /// JSON が壊れていれば Err(std::io::Error::new(std::io::ErrorKind::InvalidData, e))。
    pub fn load(path: &Path) -> std::io::Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }

    /// Loads the history for an engine that must start regardless. A missing
    /// file gives an empty history. A file that cannot be parsed is renamed to
    /// `<name>.corrupt-<unix seconds>` (kept for inspection, not overwritten by
    /// the next save) and an empty history is used. Any other read error also
    /// gives an empty history. The second value says what happened, for the log.
    pub fn load_or_recover(path: &Path) -> (Self, Option<String>) {
        match Self::load(path) {
            Ok(history) => (history, None),
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                let secs = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                let mut backup = path.as_os_str().to_owned();
                backup.push(format!(".corrupt-{secs}"));
                let moved = std::fs::rename(path, &backup);
                let note = match moved {
                    Ok(()) => format!("history was unreadable ({e}); moved it to {}", PathBuf::from(&backup).display()),
                    Err(m) => format!("history was unreadable ({e}) and could not be moved aside ({m})"),
                };
                (Self::default(), Some(note))
            }
            Err(e) => (Self::default(), Some(format!("history could not be read ({e}); starting empty"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::candidate::CandidateSource;

    fn temp_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("remozc-history-test-{}-{}", std::process::id(), name))
    }

    #[test]
    fn record_and_get() {
        let mut h = UserHistory::new();
        h.record("きょう", "京");
        h.record("きょう", "京");
        let entry = h.get("きょう", "京").unwrap();
        assert_eq!(entry.count, 2);
        assert_eq!(entry.last_used, 2);
        assert_eq!(h.get("きょう", "今日"), None);
        assert_eq!(h.len(), 1);
    }

    #[test]
    fn record_ignores_empty() {
        let mut h = UserHistory::new();
        h.record("", "京");
        h.record("きょう", "");
        assert!(h.is_empty());
    }

    #[test]
    fn record_candidate_records_words() {
        let mut h = UserHistory::new();
        let mut cand = Candidate::new("今日は", "きょうは", 0, CandidateSource::Conversion);
        cand.words = vec![
            ("きょう".to_string(), "今日".to_string()),
            ("は".to_string(), "は".to_string()),
        ];
        h.record_candidate(&cand);
        assert!(h.get("きょうは", "今日は").is_some());
        assert!(h.get("きょう", "今日").is_some());
        assert!(h.get("は", "は").is_some());
    }

    #[test]
    fn rerank_moves_recent_first() {
        let mut h = UserHistory::new();
        h.record("きょう", "強");
        h.record("きょう", "京");

        let mut cands = vec![
            Candidate::new("今日", "きょう", 0, CandidateSource::Conversion),
            Candidate::new("京", "きょう", 0, CandidateSource::Conversion),
            Candidate::new("強", "きょう", 0, CandidateSource::Conversion),
            Candidate::new("教", "きょう", 0, CandidateSource::Conversion),
        ];
        h.rerank(&mut cands);
        let surfaces: Vec<&str> = cands.iter().map(|c| c.surface.as_str()).collect();
        assert_eq!(surfaces, vec!["京", "強", "今日", "教"]);
    }

    #[test]
    fn prune_keeps_recent() {
        let mut h = UserHistory::new();
        for i in 1..=5 {
            h.record(&format!("a{i}"), "x");
        }
        h.prune(2);
        assert_eq!(h.len(), 2);
        assert!(h.get("a5", "x").is_some());
        assert!(h.get("a4", "x").is_some());
        assert!(h.get("a1", "x").is_none());
    }

    #[test]
    fn forget_entry() {
        let mut h = UserHistory::new();
        h.record("きょう", "京");
        assert!(h.forget("きょう", "京"));
        assert!(!h.forget("きょう", "京"));
    }

    #[test]
    fn old_history_without_reset_seq_loads() {
        let json = r#"{"entries":{"きょう\t京":{"count":2,"last_used":1}},"clock":2}"#;
        let h: UserHistory = serde_json::from_str(json).unwrap();
        assert_eq!(h.reset_seq(), 0);
        let entry = h.get("きょう", "京").expect("kept entry");
        assert_eq!(entry.count, 2);
        assert_eq!(entry.last_used, 1);
        assert_eq!(h.clock, 2);
    }

    #[test]
    fn reset_if_newer_clears_only_newer_sequences() {
        let mut h = UserHistory::new();
        h.record("きょう", "京");
        assert!(!h.reset_if_newer(0));
        assert_eq!(h.len(), 1);

        assert!(h.reset_if_newer(1));
        assert!(h.is_empty());
        assert_eq!(h.reset_seq(), 1);

        h.record("あした", "明日");
        assert!(!h.reset_if_newer(1));
        assert_eq!(h.len(), 1);
        assert!(h.get("あした", "明日").is_some());

        assert!(h.reset_if_newer(2));
        assert!(h.is_empty());
        assert_eq!(h.reset_seq(), 2);
    }

    #[test]
    fn reset_seq_roundtrips_through_save_and_load() {
        let dir = temp_dir("reset_seq_roundtrip");
        let path = dir.join("history.json");
        let mut h = UserHistory::new();
        h.record("きょう", "京");
        assert!(h.reset_if_newer(3));
        h.record("あした", "明日");
        h.save(&path).unwrap();

        let loaded = UserHistory::load(&path).unwrap();
        assert_eq!(loaded, h);
        assert_eq!(loaded.reset_seq(), 3);
        assert!(loaded.get("あした", "明日").is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_and_load_roundtrip() {
        let dir = temp_dir("save_and_load_roundtrip");
        let path = dir.join("sub").join("history.json");
        let mut h = UserHistory::new();
        h.record("きょう", "京");
        h.record("あした", "明日");
        h.save(&path).unwrap();

        let loaded = UserHistory::load(&path).unwrap();
        assert_eq!(loaded, h);

        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        assert!(!PathBuf::from(tmp).exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_missing_is_empty() {
        let dir = temp_dir("load_missing_is_empty");
        let path = dir.join("nonexistent.json");
        let loaded = UserHistory::load(&path).unwrap();
        assert!(loaded.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_history_is_moved_aside_and_saves_are_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = temp_dir("corrupt_recover");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("history.json");
        std::fs::write(&path, b"{\"entries\":{\"x").unwrap();
        let (h, note) = UserHistory::load_or_recover(&path);
        assert!(h.is_empty());
        assert!(note.unwrap().contains("moved it to"));
        assert!(!path.exists());
        let backups: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("history.json.corrupt-"))
            .collect();
        assert_eq!(backups.len(), 1);
        // A missing file is not a problem.
        let (_, note) = UserHistory::load_or_recover(&path);
        assert!(note.is_none());
        // Saved files are readable by the owner only.
        let mut h = UserHistory::new();
        h.record("きょう", "今日");
        h.save(&path).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn load_corrupt_is_error() {
        let dir = temp_dir("load_corrupt_is_error");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("corrupt.json");
        std::fs::write(&path, "not json").unwrap();
        let err = UserHistory::load(&path).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn starting_with_filters_and_orders() {
        let mut h = UserHistory::new();
        h.record("てんき", "天気");
        h.record("てんき", "転機");
        h.record("てん", "点");
        h.record("にほん", "日本");

        let got: Vec<(String, String)> = h
            .starting_with("てん")
            .into_iter()
            .map(|(r, s, _)| (r, s))
            .collect();
        assert_eq!(
            got,
            vec![
                ("てんき".to_string(), "転機".to_string()),
                ("てんき".to_string(), "天気".to_string()),
            ]
        );
    }

    #[test]
    fn record_and_get_boundary() {
        let mut h = UserHistory::new();
        assert!(!h.has_boundaries());
        assert_eq!(h.boundary_len(), 0);

        h.record_boundary("きょうは", &[2, 2]);
        let entry = h.get_boundary("きょうは").unwrap();
        assert_eq!(entry.lengths, vec![2, 2]);
        assert_eq!(entry.count, 1);
        assert_eq!(entry.last_used, 1);
        assert_eq!(h.boundary_len(), 1);

        // Recording again overwrites the lengths and bumps count / last_used.
        h.record_boundary("きょうは", &[3, 1]);
        let entry = h.get_boundary("きょうは").unwrap();
        assert_eq!(entry.lengths, vec![3, 1]);
        assert_eq!(entry.count, 2);
        assert_eq!(entry.last_used, 2);
        assert_eq!(h.boundary_len(), 1);
    }

    #[test]
    fn record_boundary_rejects_invalid() {
        let mut h = UserHistory::new();
        // Empty reading.
        h.record_boundary("", &[1]);
        // Sum does not match the reading's char count.
        h.record_boundary("きょう", &[1, 1]);
        // A zero-length segment.
        h.record_boundary("きょう", &[0, 3]);
        // Reading longer than MAX_BOUNDARY_KEY_CHARS chars.
        let too_long = "あ".repeat(MAX_BOUNDARY_KEY_CHARS + 1);
        h.record_boundary(&too_long, &vec![1; MAX_BOUNDARY_KEY_CHARS + 1]);
        // Control character in the reading.
        h.record_boundary("きょ\nう", &[2, 2]);

        assert!(!h.has_boundaries());
        assert_eq!(h.boundary_len(), 0);
    }

    #[test]
    fn record_boundary_edit_extracts_minimal_changed_spans() {
        // "きのう / ここでは / きものを / ぬいだ" becomes
        // "きのう / ここで / はきものを / ぬいだ": only the middle span changed.
        let mut h = UserHistory::new();
        h.record_boundary_edit(
            "きのうここではきものをぬいだ",
            &[3, 4, 4, 3],
            &[3, 3, 5, 3],
        );
        assert_eq!(
            h.get_boundary("きのうここではきものをぬいだ")
                .unwrap()
                .lengths,
            vec![3, 3, 5, 3]
        );
        assert_eq!(
            h.get_boundary("ここではきものを").unwrap().lengths,
            vec![3, 5]
        );
        assert!(h.get_boundary("きのう").is_none());
        assert!(h.get_boundary("ぬいだ").is_none());
        assert_eq!(h.boundary_len(), 2);

        // A changed span of 3 chars or less is below MIN_SUBSTRING_BOUNDARY_CHARS,
        // so only the whole reading is recorded.
        let mut h = UserHistory::new();
        h.record_boundary_edit("きしゃをみる", &[3, 3], &[1, 2, 3]);
        assert_eq!(
            h.get_boundary("きしゃをみる").unwrap().lengths,
            vec![1, 2, 3]
        );
        assert!(h.get_boundary("きしゃ").is_none());
        assert_eq!(h.boundary_len(), 1);

        // No change at all records nothing.
        let mut h = UserHistory::new();
        h.record_boundary_edit("きょうは", &[2, 2], &[2, 2]);
        assert!(!h.has_boundaries());
    }

    #[test]
    fn prune_boundaries_keeps_newest() {
        let mut h = UserHistory::new();
        for i in 1..=5 {
            h.record_boundary(&format!("あ{i}"), &[1, 1]);
        }
        assert_eq!(h.boundary_len(), 5);
        h.prune_boundaries(2);
        assert_eq!(h.boundary_len(), 2);
        assert!(h.get_boundary("あ5").is_some());
        assert!(h.get_boundary("あ4").is_some());
        assert!(h.get_boundary("あ1").is_none());
    }

    #[test]
    fn boundaries_roundtrip_and_backwards_compat() {
        // A history saved before boundaries existed loads with none.
        let json = r#"{"entries":{"きょう\t京":{"count":2,"last_used":1}},"clock":2}"#;
        let old: UserHistory = serde_json::from_str(json).unwrap();
        assert!(!old.has_boundaries());
        assert_eq!(old.boundary_len(), 0);
        assert!(old.get("きょう", "京").is_some());

        // With no boundaries the field is omitted, keeping the old JSON shape.
        let mut plain = UserHistory::new();
        plain.record("きょう", "京");
        let serialized = serde_json::to_string(&plain).unwrap();
        assert!(!serialized.contains("\"boundaries\""));

        // Learned boundaries survive save/load.
        let dir = temp_dir("boundaries_roundtrip");
        let path = dir.join("history.json");
        let mut h = UserHistory::new();
        h.record("きょう", "京");
        h.record_boundary("きょうは", &[2, 2]);
        h.record_boundary_edit("きのうここではきものをぬいだ", &[3, 4, 4, 3], &[3, 3, 5, 3]);
        h.save(&path).unwrap();
        let mut loaded = UserHistory::load(&path).unwrap();
        assert_eq!(loaded, h);
        assert_eq!(
            loaded.get_boundary("きょうは").unwrap().lengths,
            vec![2, 2]
        );
        assert_eq!(
            loaded.get_boundary("ここではきものを").unwrap().lengths,
            vec![3, 5]
        );

        // reset_if_newer clears the boundaries too.
        assert!(loaded.reset_if_newer(1));
        assert!(!loaded.has_boundaries());
        assert_eq!(loaded.boundary_len(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn record_and_query_bigrams_ordered_by_recency() {
        let mut h = UserHistory::new();
        h.record_bigram("今日", "は");
        h.record_bigram("今日", "の");
        h.record_bigram("今日", "を");

        let words = h.next_words("今日");
        let surfaces: Vec<&str> = words.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(surfaces, vec!["を", "の", "は"]);
        assert_eq!(h.bigram_key_len(), 1);

        // Re-recording an existing pair bumps its count and last_used.
        h.record_bigram("今日", "は");
        let words = h.next_words("今日");
        assert_eq!(words[0].0, "は");
        assert_eq!(words[0].1.count, 2);
        assert_eq!(words[0].1.last_used, 4);
        assert_eq!(words[1].0, "を");
        assert_eq!(words[1].1.count, 1);
        assert_eq!(words[1].1.last_used, 3);

        assert!(h.next_words("明日").is_empty());
    }

    #[test]
    fn bigram_ignores_invalid_and_punctuation_only() {
        let mut h = UserHistory::new();
        let too_long = "あ".repeat(MAX_BIGRAM_SURFACE_CHARS + 1);
        for invalid in ["", "   ", "。", "、", "\t\n", "あ\nい", too_long.as_str()] {
            h.record_bigram(invalid, "次");
            h.record_bigram("前", invalid);
        }
        assert_eq!(h.bigram_key_len(), 0);

        // Digits and symbols are valid surfaces.
        h.record_bigram("@", "3");
        assert_eq!(h.bigram_key_len(), 1);
        let words = h.next_words("@");
        assert_eq!(words.len(), 1);
        assert_eq!(words[0].0, "3");

        for invalid in [
            "", "　", "。", "、", "，", "．", ",", ".", "!", "?", "！", "？", " 。",
        ] {
            assert!(!is_bigram_surface(invalid), "{invalid:?} must be rejected");
        }
        assert!(!is_bigram_surface(&too_long));
        assert!(is_bigram_surface(&"あ".repeat(MAX_BIGRAM_SURFACE_CHARS)));
        assert!(is_bigram_surface("よろしく"));
        assert!(is_bigram_surface("お願いします"));
    }

    #[test]
    fn bigram_caps_followers_per_key_and_prunes_keys() {
        let mut h = UserHistory::new();
        for i in 0..(MAX_BIGRAMS_PER_KEY + 1) {
            h.record_bigram("前", &format!("次{i}"));
        }
        let words = h.next_words("前");
        assert_eq!(words.len(), MAX_BIGRAMS_PER_KEY);
        // The oldest follower was dropped.
        assert!(!words.iter().any(|(s, _)| s == "次0"));
        assert_eq!(words[0].0, format!("次{}", MAX_BIGRAMS_PER_KEY));

        // Two more recent keys: pruning keeps only the newest two.
        h.record_bigram("中", "次");
        h.record_bigram("後", "次");
        assert_eq!(h.bigram_key_len(), 3);
        h.prune_bigrams(2);
        assert_eq!(h.bigram_key_len(), 2);
        assert!(h.next_words("前").is_empty());
        assert!(!h.next_words("中").is_empty());
        assert!(!h.next_words("後").is_empty());

        h.prune_bigrams(0);
        assert_eq!(h.bigram_key_len(), 0);
    }

    #[test]
    fn bigrams_roundtrip_backwards_compat_and_reset() {
        // A history saved before bigrams existed loads with none.
        let json = r#"{"entries":{"きょう\t京":{"count":2,"last_used":1}},"clock":2}"#;
        let old: UserHistory = serde_json::from_str(json).unwrap();
        assert_eq!(old.bigram_key_len(), 0);
        assert!(old.next_words("きょう").is_empty());
        assert!(old.get("きょう", "京").is_some());

        // With no bigrams the field is omitted, keeping the old JSON shape.
        let mut plain = UserHistory::new();
        plain.record("きょう", "京");
        let serialized = serde_json::to_string(&plain).unwrap();
        assert!(!serialized.contains("\"bigrams\""));

        // Bigrams survive save/load.
        let dir = temp_dir("bigrams_roundtrip");
        let path = dir.join("history.json");
        let mut h = UserHistory::new();
        h.record("きょう", "京");
        h.record_bigram("今日", "は");
        h.record_bigram("今日", "の");
        h.record_bigram("は", "今日");
        h.save(&path).unwrap();
        let mut loaded = UserHistory::load(&path).unwrap();
        assert_eq!(loaded, h);
        assert_eq!(loaded.bigram_key_len(), 2);
        assert_eq!(loaded.next_words("今日").len(), 2);
        assert_eq!(loaded.next_words("今日")[0].0, "の");

        // reset_if_newer clears the bigrams too.
        assert!(loaded.reset_if_newer(1));
        assert_eq!(loaded.bigram_key_len(), 0);
        assert!(loaded.next_words("今日").is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
