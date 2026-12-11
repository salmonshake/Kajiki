use std::cmp::Reverse;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::candidate::Candidate;

/// 保持する最大件数。超えたら最も古いものから消す。
pub const MAX_ENTRIES: usize = 50_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub count: u32,
    /// record した時点の論理時計（大きいほど新しい）
    pub last_used: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UserHistory {
    /// キーは format!("{reading}\t{surface}")
    entries: HashMap<String, HistoryEntry>,
    clock: u64,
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

    /// ラティスの単語コストに足す値。履歴が無ければ 0。あれば -(1000 + 500 * min(count, 6))。
    pub fn cost_adjustment(&self, reading: &str, surface: &str) -> i32 {
        match self.get(reading, surface) {
            None => 0,
            Some(entry) => -(1000 + 500 * (entry.count.min(6) as i32)),
        }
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
    fn cost_adjustment_values() {
        let mut h = UserHistory::new();
        assert_eq!(h.cost_adjustment("きょう", "京"), 0);
        h.record("きょう", "京");
        assert_eq!(h.cost_adjustment("きょう", "京"), -1500);
        for _ in 0..9 {
            h.record("きょう", "京");
        }
        assert_eq!(h.cost_adjustment("きょう", "京"), -4000);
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
}
