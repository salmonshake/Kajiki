use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeMap, HashMap};
use std::ops::Bound;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::candidate::Candidate;
use crate::private_file::read_private_file;

/// 保持する最大件数。超えたら最も古いものから消す。
pub const MAX_ENTRIES: usize = 50_000;
/// When the history goes over `MAX_ENTRIES` it is pruned down to this many, so
/// the full prune (a sort of every entry) runs once per few thousand new words
/// rather than on every commit once the history is full.
pub const PRUNE_TARGET: usize = MAX_ENTRIES - MAX_ENTRIES / 16;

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

/// `overlay` がこれを超えたら `base_entries` へ線形マージする。
const OVERLAY_MERGE_THRESHOLD: usize = 512;

const SNAPSHOT_MAGIC: &[u8; 8] = b"RMZCHIST";
const SNAPSHOT_VERSION: u32 = 1;
/// Version of the encrypted snapshot (see [`HistoryCipher`]).
pub const SNAPSHOT_VERSION_ENCRYPTED: u32 = 2;
/// Size of the clear v2 header: magic, version, reset_seq and reserved u32.
pub const ENCRYPTED_HEADER_LEN: usize = 24;
const SNAPSHOT_HEADER_LEN: usize = 44;
const SNAPSHOT_ENTRY_LEN: usize = 20;
const SNAPSHOT_CHECKSUM_LEN: usize = 8;

/// Authenticated encryption for history snapshots, supplied by the host (the
/// macOS input method keeps its key in the keychain).
pub trait HistoryCipher: Send + Sync + std::fmt::Debug {
    /// Encrypts and authenticates `plain`, also authenticating `aad`.
    fn seal(&self, aad: &[u8], plain: &[u8]) -> std::io::Result<Vec<u8>>;
    /// Inverse of `seal`. A failed authentication is `ErrorKind::InvalidData`.
    fn open(&self, aad: &[u8], sealed: &[u8]) -> std::io::Result<Vec<u8>>;
}

/// 最小の boundary レコード長: r_len(4) + r(0) + len_count(2) + lengths(0)
/// + count(4) + last_used(8)。
const MIN_BOUNDARY_RECORD_LEN: usize = 18;
/// 最小の bigram レコード長: p_len(4) + prev(0) + f_count(4)。
const MIN_BIGRAM_RECORD_LEN: usize = 8;
/// 最小の follower レコード長: n_len(4) + next(0) + count(4) + last_used(8)。
const MIN_FOLLOWER_RECORD_LEN: usize = 16;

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

/// Whether `text` looks like something that must not be learned: a card
/// number, PIN, phone number, e-mail address, URL or password.
pub fn is_sensitive_text(text: &str) -> bool {
    // Fold full-width ASCII and the ideographic space to ASCII so a secret
    // typed in either width is recognised. One buffer, filled in one pass.
    let mut mapped = String::with_capacity(text.len());
    for c in text.chars() {
        mapped.push(match c {
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            '\u{3000}' => ' ',
            other => other,
        });
    }

    let mut digit_run = 0usize;
    let mut graphic_run = 0usize;
    let mut graphic_has_letter = false;
    let mut graphic_has_digit = false;
    let mut prev: Option<char> = None;

    for (idx, c) in mapped.char_indices() {
        if c == '@' {
            let before_ok = prev.is_some_and(|p| !p.is_whitespace() && p != '@');
            let after_ok = mapped[idx + c.len_utf8()..]
                .chars()
                .next()
                .is_some_and(|next| !next.is_whitespace() && next != '@');
            if before_ok && after_ok {
                return true;
            }
        }

        if c.is_ascii_digit() {
            digit_run += 1;
            if digit_run >= 4 {
                return true;
            }
        } else {
            digit_run = 0;
        }

        if c.is_ascii_graphic() {
            graphic_run += 1;
            graphic_has_letter |= c.is_ascii_alphabetic();
            graphic_has_digit |= c.is_ascii_digit();
            if graphic_run >= 8 && graphic_has_letter && graphic_has_digit {
                return true;
            }
        } else {
            graphic_run = 0;
            graphic_has_letter = false;
            graphic_has_digit = false;
        }

        prev = Some(c);
    }

    mapped.contains("://")
        || mapped
            .as_bytes()
            .windows(4)
            .any(|window| window.eq_ignore_ascii_case(b"www."))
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

/// キー（`reading\t surface`）を `base_arena` の 1 スライスとして指す固定長
/// レコード。計 24 バイトでパディングはない。
#[derive(Debug, Clone, Copy)]
struct PackedEntry {
    start: u32,
    len: u32,
    tab_off: u32,
    /// 0 は削除済み（forget のトゥームストーン）
    count: u32,
    last_used: u64,
}

#[derive(Debug, Clone, Default)]
pub struct UserHistory {
    /// キー文字列をキー昇順で連結したもの。
    base_arena: String,
    /// キーの UTF-8 バイト昇順・一意なインデックス。
    base_entries: Vec<PackedEntry>,
    /// `base_entries` に未登録のキーだけを保持する（`count > 0` のみ）。
    overlay: BTreeMap<Box<str>, HistoryEntry>,
    /// 生存エントリ総数（`len()` / `is_empty()` を O(1) にする）。
    live_count: usize,
    clock: u64,
    reset_seq: u64,
    /// Reading -> learned segment char lengths.
    boundaries: HashMap<String, BoundaryEntry>,
    /// Preceding committed surface -> following committed surfaces.
    bigrams: HashMap<String, HashMap<String, HistoryEntry>>,
}

/// JSON 出力用のプロキシ。従来のスキーマと完全互換にする。
#[derive(Serialize)]
struct UserHistoryJson {
    entries: HashMap<String, HistoryEntry>,
    clock: u64,
    reset_seq: u64,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    boundaries: HashMap<String, BoundaryEntry>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    bigrams: HashMap<String, HashMap<String, HistoryEntry>>,
}

/// JSON 入力用のプロキシ。旧バージョンで欠けていたフィールドは default で補う。
#[derive(Deserialize)]
struct UserHistoryJsonInput {
    #[serde(default)]
    entries: HashMap<String, HistoryEntry>,
    #[serde(default)]
    clock: u64,
    #[serde(default)]
    reset_seq: u64,
    #[serde(default)]
    boundaries: HashMap<String, BoundaryEntry>,
    #[serde(default)]
    bigrams: HashMap<String, HashMap<String, HistoryEntry>>,
}

fn cmp_key_parts(key: &str, reading: &str, surface: &str) -> Ordering {
    let key_bytes = key.as_bytes();
    let mut index = 0usize;
    for part in [reading.as_bytes(), b"\t".as_slice(), surface.as_bytes()] {
        for &expected in part {
            let Some(&actual) = key_bytes.get(index) else {
                return Ordering::Less;
            };
            index += 1;
            if actual != expected {
                return actual.cmp(&expected);
            }
        }
    }
    key_bytes.len().cmp(&index)
}

/// `reading\t surface` をヒープ確保なしで作れるときはスタック上で作って渡す。
fn with_key_str<R>(reading: &str, surface: &str, f: impl FnOnce(&str) -> R) -> R {
    let total = reading
        .len()
        .saturating_add(surface.len())
        .saturating_add(1);
    if total <= 256 {
        let mut buf = [0u8; 256];
        buf[..reading.len()].copy_from_slice(reading.as_bytes());
        buf[reading.len()] = b'\t';
        let surface_start = reading.len() + 1;
        buf[surface_start..total].copy_from_slice(surface.as_bytes());
        let key = std::str::from_utf8(&buf[..total]).expect("reading and surface are UTF-8");
        f(key)
    } else {
        f(&format!("{reading}\t{surface}"))
    }
}

/// 順位付け: `last_used` が大きい方が高く、同値なら `(reading, surface)`
/// 昇順の方が高い。`Ordering::Less` は `a` の方が上位であることを表す。
#[inline]
fn entry_rank_cmp(
    a_reading: &str,
    a_surface: &str,
    a: HistoryEntry,
    b_reading: &str,
    b_surface: &str,
    b: HistoryEntry,
) -> Ordering {
    b.last_used
        .cmp(&a.last_used)
        .then_with(|| a_reading.cmp(b_reading))
        .then_with(|| a_surface.cmp(b_surface))
}

/// 上位 `limit` 件を降順に保ちながら 1 件を提示する。同一 surface は上位の
/// ものだけを残す。
#[inline]
fn offer_top<'a>(
    top: &mut Vec<(&'a str, &'a str, HistoryEntry)>,
    reading: &'a str,
    surface: &'a str,
    entry: HistoryEntry,
    limit: usize,
) {
    if let Some(pos) = top.iter().position(|item| item.1 == surface) {
        let (existing_reading, existing_surface, existing_entry) = top[pos];
        // 新しい方が上位のときだけ置換する。走査順は常に降順ではないため、
        // 既存の同一 surface より上位になり得る。
        if entry_rank_cmp(
            reading,
            surface,
            entry,
            existing_reading,
            existing_surface,
            existing_entry,
        ) == Ordering::Less
        {
            top.remove(pos);
            let at = top.partition_point(|item| {
                entry_rank_cmp(item.0, item.1, item.2, reading, surface, entry) == Ordering::Less
            });
            top.insert(at, (reading, surface, entry));
        }
        return;
    }
    if top.len() >= limit {
        let (worst_reading, worst_surface, worst_entry) = top[limit - 1];
        if entry_rank_cmp(
            reading,
            surface,
            entry,
            worst_reading,
            worst_surface,
            worst_entry,
        ) != Ordering::Less
        {
            return;
        }
        top.pop();
    }
    let at = top.partition_point(|item| {
        entry_rank_cmp(item.0, item.1, item.2, reading, surface, entry) == Ordering::Less
    });
    top.insert(at, (reading, surface, entry));
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Largest history file that is read (a full history is about 2 MiB).
const MAX_HISTORY_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// How many `<history>.corrupt-<secs>` backups are kept.
const KEPT_CORRUPT_BACKUPS: usize = 2;

/// Deletes all but the newest `keep` `<path>.corrupt-<secs>` backups.
fn remove_old_corrupt_backups(path: &Path, keep: usize) {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else {
        return;
    };
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let prefix = format!("{name}.corrupt-");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut backups: Vec<(u64, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let file_name = entry.file_name();
            let secs = file_name
                .to_str()?
                .strip_prefix(&prefix)?
                .parse::<u64>()
                .ok()?;
            Some((secs, entry.path()))
        })
        .collect();
    backups.sort_unstable();
    let excess = backups.len().saturating_sub(keep);
    for (_, old) in backups.into_iter().take(excess) {
        let _ = std::fs::remove_file(old);
    }
}

/// Removes what a history at `path` can leave beside itself: every
/// `<path>.corrupt-<secs>` backup and a stale `<path>.tmp`. Called when the
/// user clears the history, so nothing they typed stays behind in those.
pub fn remove_history_leftovers(path: &Path) {
    remove_old_corrupt_backups(path, 0);
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let _ = std::fs::remove_file(PathBuf::from(tmp));
}

fn invalid_snapshot() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid history snapshot")
}

fn push_u16(buf: &mut Vec<u8>, value: u16) {
    buf.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(buf: &mut Vec<u8>, value: u32) {
    buf.extend_from_slice(&value.to_le_bytes());
}

fn push_u64(buf: &mut Vec<u8>, value: u64) {
    buf.extend_from_slice(&value.to_le_bytes());
}

fn le_u32_at(bytes: &[u8], offset: usize) -> std::io::Result<u32> {
    let end = offset.checked_add(4).ok_or_else(invalid_snapshot)?;
    let slice = bytes.get(offset..end).ok_or_else(invalid_snapshot)?;
    Ok(u32::from_le_bytes(
        slice.try_into().map_err(|_| invalid_snapshot())?,
    ))
}

fn le_u64_at(bytes: &[u8], offset: usize) -> std::io::Result<u64> {
    let end = offset.checked_add(8).ok_or_else(invalid_snapshot)?;
    let slice = bytes.get(offset..end).ok_or_else(invalid_snapshot)?;
    Ok(u64::from_le_bytes(
        slice.try_into().map_err(|_| invalid_snapshot())?,
    ))
}

struct SnapshotReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> SnapshotReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len() - self.pos
    }

    fn take(&mut self, len: usize) -> std::io::Result<&'a [u8]> {
        let end = self.pos.checked_add(len).ok_or_else(invalid_snapshot)?;
        if end > self.bytes.len() {
            return Err(invalid_snapshot());
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn u16(&mut self) -> std::io::Result<u16> {
        let bytes = self.take(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn u32(&mut self) -> std::io::Result<u32> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn u64(&mut self) -> std::io::Result<u64> {
        let bytes = self.take(8)?;
        Ok(u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn utf8(&mut self, len: usize) -> std::io::Result<&'a str> {
        std::str::from_utf8(self.take(len)?).map_err(|_| invalid_snapshot())
    }
}

/// バイナリスナップショットをデコードする。壊れた入力ではパニックせず
/// `InvalidData` を返す。
fn decode_binary(bytes: &[u8]) -> std::io::Result<UserHistory> {
    if bytes.len() < SNAPSHOT_HEADER_LEN + SNAPSHOT_CHECKSUM_LEN {
        return Err(invalid_snapshot());
    }
    let body_len = bytes.len() - SNAPSHOT_CHECKSUM_LEN;
    let (body, checksum_bytes) = bytes.split_at(body_len);
    let stored = u64::from_le_bytes(checksum_bytes.try_into().map_err(|_| invalid_snapshot())?);
    if fnv1a64(body) != stored {
        return Err(invalid_snapshot());
    }

    if body.get(..8) != Some(SNAPSHOT_MAGIC.as_slice()) {
        return Err(invalid_snapshot());
    }
    if le_u32_at(body, 8)? != SNAPSHOT_VERSION {
        return Err(invalid_snapshot());
    }
    let reset_seq = le_u64_at(body, 12)?;
    let clock = le_u64_at(body, 20)?;
    let entries_len = le_u32_at(body, 28)? as usize;
    let arena_len = le_u32_at(body, 32)? as usize;
    let boundaries_len = le_u32_at(body, 36)? as usize;
    let bigrams_len = le_u32_at(body, 40)? as usize;

    let entries_bytes = entries_len
        .checked_mul(SNAPSHOT_ENTRY_LEN)
        .ok_or_else(invalid_snapshot)?;
    let arena_end = SNAPSHOT_HEADER_LEN
        .checked_add(arena_len)
        .ok_or_else(invalid_snapshot)?;
    let arena_bytes = body
        .get(SNAPSHOT_HEADER_LEN..arena_end)
        .ok_or_else(invalid_snapshot)?;
    let arena_str = std::str::from_utf8(arena_bytes).map_err(|_| invalid_snapshot())?;
    let entries_end = arena_end
        .checked_add(entries_bytes)
        .ok_or_else(invalid_snapshot)?;
    let record_bytes = body
        .get(arena_end..entries_end)
        .ok_or_else(invalid_snapshot)?;
    let offset = entries_end;

    let mut base_entries = Vec::with_capacity(entries_len);
    let mut start = 0usize;
    let mut previous_key: Option<&str> = None;
    let (records, _) = record_bytes.as_chunks::<SNAPSHOT_ENTRY_LEN>();
    for record in records {
        let len = u32::from_le_bytes([record[0], record[1], record[2], record[3]]) as usize;
        let tab_off = u32::from_le_bytes([record[4], record[5], record[6], record[7]]) as usize;
        let count = u32::from_le_bytes([record[8], record[9], record[10], record[11]]);
        let last_used = u64::from_le_bytes([
            record[12], record[13], record[14], record[15], record[16], record[17], record[18],
            record[19],
        ]);
        let end = start.checked_add(len).ok_or_else(invalid_snapshot)?;
        if end > arena_bytes.len() || tab_off >= len {
            return Err(invalid_snapshot());
        }
        let key = arena_str.get(start..end).ok_or_else(invalid_snapshot)?;
        if arena_bytes[start + tab_off] != b'\t' {
            return Err(invalid_snapshot());
        }
        if let Some(previous) = previous_key
            && previous >= key
        {
            return Err(invalid_snapshot());
        }
        previous_key = Some(key);
        let start_u32 = u32::try_from(start).map_err(|_| invalid_snapshot())?;
        let len_u32 = u32::try_from(len).map_err(|_| invalid_snapshot())?;
        let tab_u32 = u32::try_from(tab_off).map_err(|_| invalid_snapshot())?;
        base_entries.push(PackedEntry {
            start: start_u32,
            len: len_u32,
            tab_off: tab_u32,
            count,
            last_used,
        });
        start = end;
    }
    if start != arena_bytes.len() {
        return Err(invalid_snapshot());
    }
    let base_arena = arena_str.to_string();
    let live_count = base_entries.iter().filter(|entry| entry.count > 0).count();

    let mut reader = SnapshotReader::new(&body[offset..]);
    if boundaries_len > reader.remaining() / MIN_BOUNDARY_RECORD_LEN {
        return Err(invalid_snapshot());
    }
    let mut boundaries = HashMap::with_capacity(boundaries_len);
    for _ in 0..boundaries_len {
        let reading_len = reader.u32()? as usize;
        let reading = reader.utf8(reading_len)?.to_string();
        let length_count = reader.u16()? as usize;
        if length_count > reader.remaining() / 2 {
            return Err(invalid_snapshot());
        }
        let mut lengths = Vec::with_capacity(length_count);
        for _ in 0..length_count {
            lengths.push(reader.u16()?);
        }
        let count = reader.u32()?;
        let last_used = reader.u64()?;
        boundaries.insert(
            reading,
            BoundaryEntry {
                lengths,
                count,
                last_used,
            },
        );
    }

    if bigrams_len > reader.remaining() / MIN_BIGRAM_RECORD_LEN {
        return Err(invalid_snapshot());
    }
    let mut bigrams = HashMap::with_capacity(bigrams_len);
    for _ in 0..bigrams_len {
        let prev_len = reader.u32()? as usize;
        let prev = reader.utf8(prev_len)?.to_string();
        let follower_count = reader.u32()? as usize;
        if follower_count > reader.remaining() / MIN_FOLLOWER_RECORD_LEN {
            return Err(invalid_snapshot());
        }
        let mut followers = HashMap::with_capacity(follower_count);
        for _ in 0..follower_count {
            let next_len = reader.u32()? as usize;
            let next = reader.utf8(next_len)?.to_string();
            let count = reader.u32()?;
            let last_used = reader.u64()?;
            followers.insert(next, HistoryEntry { count, last_used });
        }
        bigrams.insert(prev, followers);
    }

    if reader.remaining() != 0 {
        return Err(invalid_snapshot());
    }

    Ok(UserHistory {
        base_arena,
        base_entries,
        overlay: BTreeMap::new(),
        live_count,
        clock,
        reset_seq,
        boundaries,
        bigrams,
    })
}

impl UserHistory {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.live_count
    }

    pub fn is_empty(&self) -> bool {
        self.live_count == 0
    }

    pub fn reset_seq(&self) -> u64 {
        self.reset_seq
    }

    /// Number of learned items of every kind: words, segment boundaries and
    /// words with learned next words.
    pub fn total_len(&self) -> usize {
        self.live_count + self.boundaries.len() + self.bigrams.len()
    }

    fn base_key(&self, entry: PackedEntry) -> &str {
        let start = entry.start as usize;
        let end = start + entry.len as usize;
        &self.base_arena[start..end]
    }

    fn find_base(&self, reading: &str, surface: &str) -> Option<usize> {
        if self.base_entries.is_empty() {
            return None;
        }
        self.base_entries
            .binary_search_by(|entry| cmp_key_parts(self.base_key(*entry), reading, surface))
            .ok()
    }

    /// `base_entries` の生存分と `overlay` をキー昇順で 1 回ずつ走査する。
    /// コールバックには `(key, tab_off, count, last_used)` が渡る。
    fn for_each_merged_live<'a, F>(&'a self, mut f: F)
    where
        F: FnMut(&'a str, u32, u32, u64),
    {
        let mut base = self
            .base_entries
            .iter()
            .copied()
            .filter(|entry| entry.count > 0);
        let mut base_next = base.next();
        let mut overlay = self.overlay.iter();
        let mut overlay_next = overlay.next();
        loop {
            match (base_next, overlay_next) {
                (None, None) => break,
                (Some(entry), None) => {
                    f(
                        self.base_key(entry),
                        entry.tab_off,
                        entry.count,
                        entry.last_used,
                    );
                    base_next = base.next();
                }
                (None, Some((key, entry))) => {
                    let key_str: &str = key;
                    f(
                        key_str,
                        key_str.find('\t').unwrap_or(key_str.len()) as u32,
                        entry.count,
                        entry.last_used,
                    );
                    overlay_next = overlay.next();
                }
                (Some(entry), Some((key, overlay_entry))) => {
                    let base_key = self.base_key(entry);
                    let key_str: &str = key;
                    match base_key.as_bytes().cmp(key_str.as_bytes()) {
                        Ordering::Less => {
                            f(base_key, entry.tab_off, entry.count, entry.last_used);
                            base_next = base.next();
                        }
                        Ordering::Greater => {
                            f(
                                key_str,
                                key_str.find('\t').unwrap_or(key_str.len()) as u32,
                                overlay_entry.count,
                                overlay_entry.last_used,
                            );
                            overlay_next = overlay.next();
                        }
                        Ordering::Equal => {
                            // The invariant says this cannot happen, but prefer
                            // the overlay entry if it ever does.
                            f(
                                key_str,
                                key_str.find('\t').unwrap_or(key_str.len()) as u32,
                                overlay_entry.count,
                                overlay_entry.last_used,
                            );
                            base_next = base.next();
                            overlay_next = overlay.next();
                        }
                    }
                }
            }
        }
    }

    /// `base_entries`（生存分）と `overlay` を 2 ポインタ線形マージし、
    /// 新しい `base_arena` / `base_entries` にする。
    fn compact_in_memory(&mut self) {
        let mut arena = String::with_capacity(
            self.base_arena.len() + self.overlay.keys().map(|key| key.len()).sum::<usize>(),
        );
        let mut entries = Vec::with_capacity(self.live_count);
        self.for_each_merged_live(|key, tab_off, count, last_used| {
            let start = arena.len();
            let len = key.len();
            arena.push_str(key);
            entries.push(PackedEntry {
                start: start as u32,
                len: len as u32,
                tab_off,
                count,
                last_used,
            });
        });
        self.base_arena = arena;
        self.base_entries = entries;
        self.overlay.clear();
        self.live_count = self.base_entries.len();
    }

    /// Applies a reset request that is newer than the last one seen. Replaying
    /// the same sequence again (for example after learning more) does nothing.
    /// Returns whether the history was cleared.
    pub fn reset_if_newer(&mut self, seq: u64) -> bool {
        if seq <= self.reset_seq {
            return false;
        }
        self.base_arena.clear();
        self.base_entries.clear();
        self.overlay.clear();
        self.boundaries.clear();
        self.bigrams.clear();
        self.live_count = 0;
        self.clock = 0;
        self.reset_seq = seq;
        true
    }

    /// clock を 1 進め、count を飽和加算で +1、last_used = clock。件数が MAX_ENTRIES を超えたら prune(PRUNE_TARGET)。
    /// reading か surface が空なら何もしない。
    pub fn record(&mut self, reading: &str, surface: &str) {
        if reading.is_empty() || surface.is_empty() {
            return;
        }
        self.clock = self.clock.saturating_add(1);
        let last_used = self.clock;
        if let Some(index) = self.find_base(reading, surface) {
            let entry = &mut self.base_entries[index];
            if entry.count == 0 {
                self.live_count += 1;
            }
            entry.count = entry.count.saturating_add(1);
            entry.last_used = last_used;
        } else {
            let overlay = &mut self.overlay;
            let mut inserted = false;
            with_key_str(reading, surface, |key| match overlay.get_mut(key) {
                Some(entry) => {
                    entry.count = entry.count.saturating_add(1);
                    entry.last_used = last_used;
                }
                None => {
                    overlay.insert(
                        key.into(),
                        HistoryEntry {
                            count: 1,
                            last_used,
                        },
                    );
                    inserted = true;
                }
            });
            if inserted {
                self.live_count += 1;
            }
        }
        if self.live_count > MAX_ENTRIES {
            self.prune(PRUNE_TARGET);
        }
        // Merging the overlay into the sorted base is linear in the history
        // size: let the overlay grow with the base so the merge stays rare
        // (amortized O(1) per new word) while lookups in it stay O(log n).
        if self.overlay.len() > OVERLAY_MERGE_THRESHOLD.max(self.base_entries.len() / 8) {
            self.compact_in_memory();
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
        if self.live_count == 0 {
            return None;
        }
        if let Some(index) = self.find_base(reading, surface) {
            let entry = self.base_entries[index];
            return (entry.count > 0).then_some(HistoryEntry {
                count: entry.count,
                last_used: entry.last_used,
            });
        }
        let overlay = &self.overlay;
        with_key_str(reading, surface, |key| overlay.get(key).copied())
    }

    /// 候補を並べ替える（安定）: 履歴のある候補（キーは各候補の reading と surface）を先頭に集め、last_used の大きい順に並べる。
    /// 履歴の無い候補は元の相対順のまま後ろに続く。
    pub fn rerank(&self, candidates: &mut Vec<Candidate>) {
        if self.is_empty() || candidates.len() <= 1 {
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
        if self.live_count <= max {
            return;
        }
        if max == 0 {
            self.base_arena.clear();
            self.base_entries.clear();
            self.overlay.clear();
            self.live_count = 0;
            return;
        }
        let mut items: Vec<(String, HistoryEntry)> = Vec::with_capacity(self.live_count);
        self.for_each_merged_live(|key, _, count, last_used| {
            items.push((key.to_string(), HistoryEntry { count, last_used }));
        });
        items.sort_by(|a, b| {
            b.1.last_used
                .cmp(&a.1.last_used)
                .then_with(|| a.0.cmp(&b.0))
        });
        items.truncate(max);
        items.sort_by(|a, b| a.0.cmp(&b.0));

        let mut arena = String::with_capacity(items.iter().map(|(key, _)| key.len()).sum());
        let mut base_entries = Vec::with_capacity(items.len());
        for (key, entry) in items {
            let Some(tab_off) = key.find('\t') else {
                continue;
            };
            let start = arena.len();
            let len = key.len();
            arena.push_str(&key);
            base_entries.push(PackedEntry {
                start: start as u32,
                len: len as u32,
                tab_off: tab_off as u32,
                count: entry.count,
                last_used: entry.last_used,
            });
        }
        self.base_arena = arena;
        self.base_entries = base_entries;
        self.overlay.clear();
        self.live_count = self.base_entries.len();
    }

    /// 消したら true。
    pub fn forget(&mut self, reading: &str, surface: &str) -> bool {
        if let Some(index) = self.find_base(reading, surface) {
            let entry = &mut self.base_entries[index];
            if entry.count > 0 {
                entry.count = 0;
                self.live_count -= 1;
                return true;
            }
            return false;
        }
        let overlay = &mut self.overlay;
        let removed = with_key_str(reading, surface, |key| overlay.remove(key).is_some());
        if removed {
            self.live_count -= 1;
        }
        removed
    }

    /// Entries whose reading starts with `prefix` and is longer than it
    /// (in chars), newest first (`last_used` descending), as (reading, surface, entry).
    pub fn starting_with(&self, prefix: &str) -> Vec<(String, String, HistoryEntry)> {
        if self.live_count == 0 {
            return Vec::new();
        }
        let mut matches: Vec<(String, String, HistoryEntry)> = Vec::new();
        let start = self
            .base_entries
            .partition_point(|entry| self.base_key(*entry) < prefix);
        let rest = &self.base_entries[start..];
        let end = rest.partition_point(|entry| self.base_key(*entry).starts_with(prefix));
        for &entry in &rest[..end] {
            let key = self.base_key(entry);
            if entry.count > 0 && (entry.tab_off as usize) > prefix.len() {
                let tab = entry.tab_off as usize;
                matches.push((
                    key[..tab].to_string(),
                    key[tab + 1..].to_string(),
                    HistoryEntry {
                        count: entry.count,
                        last_used: entry.last_used,
                    },
                ));
            }
        }
        if !self.overlay.is_empty() {
            for (key, entry) in self
                .overlay
                .range::<str, _>((Bound::Included(prefix), Bound::Unbounded))
            {
                let key_str: &str = key;
                if !key_str.starts_with(prefix) {
                    break;
                }
                let Some((reading, surface)) = key_str.split_once('\t') else {
                    continue;
                };
                if reading.len() > prefix.len() {
                    matches.push((reading.to_string(), surface.to_string(), *entry));
                }
            }
        }
        matches.sort_by(|a, b| {
            b.2.last_used
                .cmp(&a.2.last_used)
                .then_with(|| a.0.cmp(&b.0))
                .then_with(|| a.1.cmp(&b.1))
        });
        matches
    }

    /// Bounded Top-K variant of [`Self::starting_with`]. Returns at most
    /// `limit` entries, deduplicated by surface exactly like `Engine::predict`.
    pub fn starting_with_top(
        &self,
        prefix: &str,
        limit: usize,
    ) -> Vec<(String, String, HistoryEntry)> {
        if prefix.is_empty() || limit == 0 || self.live_count == 0 {
            return Vec::new();
        }
        let mut top: Vec<(&str, &str, HistoryEntry)> =
            Vec::with_capacity(limit.min(self.live_count));

        let start = self
            .base_entries
            .partition_point(|entry| self.base_key(*entry) < prefix);
        let rest = &self.base_entries[start..];
        let end = rest.partition_point(|entry| self.base_key(*entry).starts_with(prefix));
        // Walk the range from the high-key end: in practice recent entries are
        // spread across the key range, and starting with newer candidates lets
        // the `last_used` cut-off reject the bulk of the range immediately.
        for &entry in rest[..end].iter().rev() {
            // 99% 以上は arena を読まずにここで落とす。
            if entry.count == 0 || (entry.tab_off as usize) <= prefix.len() {
                continue;
            }
            if top.len() == limit {
                let worst_last_used = top[limit - 1].2.last_used;
                if entry.last_used < worst_last_used {
                    continue;
                }
                if entry.last_used == worst_last_used {
                    let (worst_reading, worst_surface, _) = top[limit - 1];
                    let key = self.base_key(entry);
                    let tab = entry.tab_off as usize;
                    if (&key[..tab], &key[tab + 1..]) > (worst_reading, worst_surface) {
                        continue;
                    }
                }
            }
            let key = self.base_key(entry);
            let tab = entry.tab_off as usize;
            offer_top(
                &mut top,
                &key[..tab],
                &key[tab + 1..],
                HistoryEntry {
                    count: entry.count,
                    last_used: entry.last_used,
                },
                limit,
            );
        }

        if !self.overlay.is_empty() {
            for (key, entry) in self
                .overlay
                .range::<str, _>((Bound::Included(prefix), Bound::Unbounded))
            {
                let key_str: &str = key;
                if !key_str.starts_with(prefix) {
                    break;
                }
                let Some((reading, surface)) = key_str.split_once('\t') else {
                    continue;
                };
                if reading.len() <= prefix.len() {
                    continue;
                }
                if top.len() == limit {
                    let worst_last_used = top[limit - 1].2.last_used;
                    if entry.last_used < worst_last_used {
                        continue;
                    }
                    if entry.last_used == worst_last_used {
                        let (worst_reading, worst_surface, _) = top[limit - 1];
                        if (reading, surface) > (worst_reading, worst_surface) {
                            continue;
                        }
                    }
                }
                offer_top(&mut top, reading, surface, *entry, limit);
            }
        }

        top.into_iter()
            .map(|(reading, surface, entry)| (reading.to_string(), surface.to_string(), entry))
            .collect()
    }

    /// `reading` を読みに持つ生存エントリがあるか。surface は問わない。
    pub fn has_reading(&self, reading: &str) -> bool {
        if reading.is_empty() || self.live_count == 0 {
            return false;
        }
        with_key_str(reading, "", |prefix| {
            let start = self
                .base_entries
                .partition_point(|entry| self.base_key(*entry) < prefix);
            for entry in &self.base_entries[start..] {
                let key = self.base_key(*entry);
                if !key.starts_with(prefix) {
                    break;
                }
                if entry.count > 0 {
                    return true;
                }
            }
            if !self.overlay.is_empty()
                && let Some((key, _)) = self
                    .overlay
                    .range::<str, _>((Bound::Included(prefix), Bound::Unbounded))
                    .next()
            {
                let key_str: &str = key;
                return key_str.starts_with(prefix);
            }
            false
        })
    }

    /// Collects all distinct readings currently stored in the live entries.
    pub fn collect_readings(&self) -> rustc_hash::FxHashSet<String> {
        let mut readings = rustc_hash::FxHashSet::default();
        self.for_each_merged_live(|key, tab_off, _, _| {
            if let Some(reading) = key.get(..tab_off as usize) {
                readings.insert(reading.to_string());
            }
        });
        readings
    }

    /// バイナリスナップショットを返す。`&self` のまま `base` と `overlay` を
    /// マージしてエンコードする。
    fn encode_binary_ref(&self) -> Vec<u8> {
        let mut entries_len = 0usize;
        let mut arena_len = 0usize;
        self.for_each_merged_live(|key, _, _, _| {
            entries_len += 1;
            arena_len += key.len();
        });
        let capacity = SNAPSHOT_HEADER_LEN
            .saturating_add(arena_len)
            .saturating_add(entries_len.saturating_mul(SNAPSHOT_ENTRY_LEN))
            .saturating_add(SNAPSHOT_CHECKSUM_LEN);
        let mut buf = Vec::with_capacity(capacity);

        let mut header = [0u8; SNAPSHOT_HEADER_LEN];
        header[0..8].copy_from_slice(SNAPSHOT_MAGIC);
        header[8..12].copy_from_slice(&SNAPSHOT_VERSION.to_le_bytes());
        header[12..20].copy_from_slice(&self.reset_seq.to_le_bytes());
        header[20..28].copy_from_slice(&self.clock.to_le_bytes());
        header[28..32].copy_from_slice(
            &u32::try_from(entries_len)
                .expect("history entry count fits u32")
                .to_le_bytes(),
        );
        header[32..36].copy_from_slice(
            &u32::try_from(arena_len)
                .expect("history arena fits u32")
                .to_le_bytes(),
        );
        header[36..40].copy_from_slice(
            &u32::try_from(self.boundaries.len())
                .expect("boundary count fits u32")
                .to_le_bytes(),
        );
        header[40..44].copy_from_slice(
            &u32::try_from(self.bigrams.len())
                .expect("bigram count fits u32")
                .to_le_bytes(),
        );
        buf.extend_from_slice(&header);

        self.for_each_merged_live(|key, _, _, _| {
            buf.extend_from_slice(key.as_bytes());
        });
        self.for_each_merged_live(|key, tab_off, count, last_used| {
            let mut record = [0u8; SNAPSHOT_ENTRY_LEN];
            record[0..4].copy_from_slice(
                &u32::try_from(key.len())
                    .expect("history key length fits u32")
                    .to_le_bytes(),
            );
            record[4..8].copy_from_slice(&tab_off.to_le_bytes());
            record[8..12].copy_from_slice(&count.to_le_bytes());
            record[12..20].copy_from_slice(&last_used.to_le_bytes());
            buf.extend_from_slice(&record);
        });

        for (reading, entry) in &self.boundaries {
            push_u32(
                &mut buf,
                u32::try_from(reading.len()).expect("reading length fits u32"),
            );
            buf.extend_from_slice(reading.as_bytes());
            push_u16(
                &mut buf,
                u16::try_from(entry.lengths.len()).expect("segment count fits u16"),
            );
            for &length in &entry.lengths {
                push_u16(&mut buf, length);
            }
            push_u32(&mut buf, entry.count);
            push_u64(&mut buf, entry.last_used);
        }

        for (prev, followers) in &self.bigrams {
            push_u32(
                &mut buf,
                u32::try_from(prev.len()).expect("bigram key length fits u32"),
            );
            buf.extend_from_slice(prev.as_bytes());
            push_u32(
                &mut buf,
                u32::try_from(followers.len()).expect("follower count fits u32"),
            );
            for (next, entry) in followers {
                push_u32(
                    &mut buf,
                    u32::try_from(next.len()).expect("follower length fits u32"),
                );
                buf.extend_from_slice(next.as_bytes());
                push_u32(&mut buf, entry.count);
                push_u64(&mut buf, entry.last_used);
            }
        }

        buf
    }

    fn from_parts(
        entries: HashMap<String, HistoryEntry>,
        clock: u64,
        reset_seq: u64,
        boundaries: HashMap<String, BoundaryEntry>,
        bigrams: HashMap<String, HashMap<String, HistoryEntry>>,
    ) -> Self {
        let mut items: Vec<(String, HistoryEntry)> = entries
            .into_iter()
            .filter(|(key, entry)| entry.count > 0 && key.contains('\t'))
            .collect();
        items.sort_unstable_by(|a, b| a.0.cmp(&b.0));

        let mut base_arena = String::with_capacity(items.iter().map(|(key, _)| key.len()).sum());
        let mut base_entries = Vec::with_capacity(items.len());
        for (key, entry) in items {
            let tab_off = key.find('\t').expect("keys were filtered for a tab");
            let start = base_arena.len();
            let len = key.len();
            base_arena.push_str(&key);
            base_entries.push(PackedEntry {
                start: u32::try_from(start).expect("history arena fits u32"),
                len: u32::try_from(len).expect("history key length fits u32"),
                tab_off: u32::try_from(tab_off).expect("history tab offset fits u32"),
                count: entry.count,
                last_used: entry.last_used,
            });
        }
        let live_count = base_entries.len();
        Self {
            base_arena,
            base_entries,
            overlay: BTreeMap::new(),
            live_count,
            clock,
            reset_seq,
            boundaries,
            bigrams,
        }
    }

    fn from_json_bytes(bytes: &[u8]) -> std::io::Result<Self> {
        // serde_json's messages can quote the offending value (a word the user
        // typed); keep only where and what kind of error it was.
        let input: UserHistoryJsonInput = serde_json::from_slice(bytes).map_err(|e| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "invalid JSON at line {}, column {} ({:?})",
                    e.line(),
                    e.column(),
                    e.classify()
                ),
            )
        })?;
        Ok(Self::from_parts(
            input.entries,
            input.clock,
            input.reset_seq,
            input.boundaries,
            input.bigrams,
        ))
    }

    /// The history encoded as a binary snapshot (what `save` writes).
    pub fn encode_snapshot(&self) -> Vec<u8> {
        Self::finish_snapshot(self.encode_snapshot_body())
    }

    /// The snapshot without its trailing checksum: the part that needs the
    /// history itself. Callers holding a lock take only this under it and add
    /// the checksum (a pass over every byte) with `finish_snapshot` afterwards.
    pub fn encode_snapshot_body(&self) -> Vec<u8> {
        self.encode_binary_ref()
    }

    /// Appends the checksum to a body from `encode_snapshot_body`.
    pub fn finish_snapshot(mut body: Vec<u8>) -> Vec<u8> {
        let checksum = fnv1a64(&body);
        push_u64(&mut body, checksum);
        body
    }

    /// バイナリスナップショットで保存する。親ディレクトリが無ければ作る。
    /// path に ".tmp" を付けたファイル（例: history.json → history.json.tmp）に
    /// 書いてから rename する。
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        Self::write_snapshot(path, &self.encode_snapshot())
    }

    /// Writes snapshot `bytes` (from `encode_snapshot`) to `path` atomically:
    /// `<path>.tmp` (user-only), fsync, rename.
    pub fn write_snapshot(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        use std::io::Write as _;
        use std::os::unix::fs::MetadataExt as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
            // Only write into a directory this user owns.
            // SAFETY: getuid has no preconditions and cannot fail.
            let uid = unsafe { libc::getuid() };
            if std::fs::metadata(parent)?.uid() != uid {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "history directory is owned by another user",
                ));
            }
        }
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        let tmp_path = PathBuf::from(tmp);
        // A stale temp file (or a link planted there) is removed, and the new
        // one is created exclusively without following links: the write can
        // only land in a fresh file of ours.
        match std::fs::remove_file(&tmp_path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        // The history is what the user typed: readable by the user only. Flush
        // it to disk before the rename, so a crash or power loss right after
        // leaves either the old file or the complete new one, never a torn one.
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp_path, path)?;
        Ok(())
    }

    /// 読み込む。ファイルが無い（ErrorKind::NotFound）なら Ok(UserHistory::default())。
    /// 先頭が `RMZCHIST` ならバイナリ、それ以外は従来の JSON として読む。
    /// どちらも壊れていれば Err(InvalidData)。
    pub fn load(path: &Path) -> std::io::Result<Self> {
        Self::load_with(path, None)
    }

    /// Like [`Self::load`], but decrypts a v2 snapshot with `cipher`. An
    /// encrypted snapshot without a cipher is `PermissionDenied`; with a
    /// cipher, a file that is not an encrypted snapshot is `InvalidData`.
    pub fn load_with(path: &Path, cipher: Option<&dyn HistoryCipher>) -> std::io::Result<Self> {
        match read_private_file(path, MAX_HISTORY_FILE_BYTES) {
            Ok(bytes) => {
                let encrypted = bytes.starts_with(SNAPSHOT_MAGIC)
                    && bytes.len() >= 12
                    && le_u32_at(&bytes, 8)? == SNAPSHOT_VERSION_ENCRYPTED;
                if encrypted {
                    decode_encrypted(&bytes, cipher)
                } else if cipher.is_some() {
                    // With a key, only an authenticated snapshot is trusted: a
                    // plain file here was not written by this build, and
                    // reading it would let anyone who can write the file plant
                    // a history past the MAC.
                    Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "history is not encrypted",
                    ))
                } else if bytes.starts_with(SNAPSHOT_MAGIC) {
                    decode_binary(&bytes)
                } else {
                    Self::from_json_bytes(&bytes)
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }

    /// Loads the history for an engine that must start regardless. A missing
    /// file gives an empty history. A file that cannot be parsed is renamed to
    /// `<name>.corrupt-<unix seconds>` (kept for inspection, not overwritten by
    /// the next save) and an empty history is used. Any other read error (a
    /// missing key, permissions) also gives an empty history but leaves the
    /// file alone. The second value says what happened, for the log.
    pub fn load_or_recover(path: &Path) -> (Self, Option<String>) {
        let outcome = load_for_engine(path, None);
        (outcome.history, outcome.note)
    }
}

/// Decodes a v2 snapshot: the header is the AAD, the rest is the sealed v1
/// snapshot.
fn decode_encrypted(
    bytes: &[u8],
    cipher: Option<&dyn HistoryCipher>,
) -> std::io::Result<UserHistory> {
    let Some(cipher) = cipher else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "history is encrypted and no key is available",
        ));
    };
    if bytes.len() < ENCRYPTED_HEADER_LEN || le_u32_at(bytes, 20)? != 0 {
        return Err(invalid_snapshot());
    }
    let plain = cipher.open(
        &bytes[..ENCRYPTED_HEADER_LEN],
        &bytes[ENCRYPTED_HEADER_LEN..],
    )?;
    let history = decode_binary(&plain)?;
    if le_u64_at(bytes, 12)? != history.reset_seq() {
        return Err(invalid_snapshot());
    }
    Ok(history)
}

/// Encrypts a complete v1 `snapshot` into a v2 snapshot: the clear header
/// (magic, version 2, reset_seq, reserved) followed by the sealed v1 bytes.
pub fn encrypt_snapshot(snapshot: &[u8], cipher: &dyn HistoryCipher) -> std::io::Result<Vec<u8>> {
    if snapshot.len() < 20
        || snapshot.get(..8) != Some(SNAPSHOT_MAGIC.as_slice())
        || le_u32_at(snapshot, 8)? != SNAPSHOT_VERSION
    {
        return Err(invalid_snapshot());
    }
    let mut header = [0u8; ENCRYPTED_HEADER_LEN];
    header[..8].copy_from_slice(SNAPSHOT_MAGIC);
    header[8..12].copy_from_slice(&SNAPSHOT_VERSION_ENCRYPTED.to_le_bytes());
    header[12..20].copy_from_slice(&snapshot[12..20]);
    // The reserved u32 stays zero.
    let sealed = cipher.seal(&header, snapshot)?;
    let mut encrypted = Vec::with_capacity(ENCRYPTED_HEADER_LEN + sealed.len());
    encrypted.extend_from_slice(&header);
    encrypted.extend_from_slice(&sealed);
    Ok(encrypted)
}

/// What [`load_for_engine`] found.
#[derive(Debug, Clone)]
pub struct LoadOutcome {
    pub history: UserHistory,
    /// What happened, for the log (never contains history text).
    pub note: Option<String>,
    /// Whether saving may overwrite the file. False when it exists but could
    /// not be read for a reason other than corruption (no key, permissions):
    /// writing then would destroy the user's history.
    pub persist: bool,
}

/// Loads the history for an engine that must start regardless, keeping the
/// encrypted file intact when no key is available.
pub fn load_for_engine(path: &Path, cipher: Option<&dyn HistoryCipher>) -> LoadOutcome {
    match UserHistory::load_with(path, cipher) {
        Ok(history) => LoadOutcome {
            history,
            note: None,
            persist: true,
        },
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
            let secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let mut backup = path.as_os_str().to_owned();
            backup.push(format!(".corrupt-{secs}"));
            let moved = std::fs::rename(path, &backup);
            if moved.is_ok() {
                // Backups hold what the user typed: keep only the newest few.
                remove_old_corrupt_backups(path, KEPT_CORRUPT_BACKUPS);
            }
            let note = match moved {
                Ok(()) => format!(
                    "history was unreadable ({e}); moved it to {}",
                    PathBuf::from(&backup).display()
                ),
                Err(m) => {
                    format!("history was unreadable ({e}) and could not be moved aside ({m})")
                }
            };
            LoadOutcome {
                history: UserHistory::default(),
                note: Some(note),
                persist: true,
            }
        }
        Err(e) => LoadOutcome {
            history: UserHistory::default(),
            note: Some(format!(
                "history could not be read ({:?}); learning is kept in memory only",
                e.kind()
            )),
            persist: false,
        },
    }
}

impl PartialEq for UserHistory {
    fn eq(&self, other: &Self) -> bool {
        if self.clock != other.clock
            || self.reset_seq != other.reset_seq
            || self.live_count != other.live_count
            || self.boundaries != other.boundaries
            || self.bigrams != other.bigrams
        {
            return false;
        }
        let mut mine: Vec<(&str, HistoryEntry)> = Vec::with_capacity(self.live_count);
        self.for_each_merged_live(|key, _, count, last_used| {
            mine.push((key, HistoryEntry { count, last_used }));
        });
        let mut theirs: Vec<(&str, HistoryEntry)> = Vec::with_capacity(other.live_count);
        other.for_each_merged_live(|key, _, count, last_used| {
            theirs.push((key, HistoryEntry { count, last_used }));
        });
        mine == theirs
    }
}

impl Serialize for UserHistory {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut entries = HashMap::with_capacity(self.live_count);
        self.for_each_merged_live(|key, _, count, last_used| {
            entries.insert(key.to_string(), HistoryEntry { count, last_used });
        });
        UserHistoryJson {
            entries,
            clock: self.clock,
            reset_seq: self.reset_seq,
            boundaries: self.boundaries.clone(),
            bigrams: self.bigrams.clone(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for UserHistory {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let input = UserHistoryJsonInput::deserialize(deserializer)?;
        Ok(Self::from_parts(
            input.entries,
            input.clock,
            input.reset_seq,
            input.boundaries,
            input.bigrams,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secure_test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ime-core-history-secure-{}-{name}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn save_does_not_write_through_a_planted_temp_symlink() {
        let dir = secure_test_dir("symlink");
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, b"keep").unwrap();
        let path = dir.join("history.json");
        std::os::unix::fs::symlink(&victim, dir.join("history.json.tmp")).unwrap();
        let mut h = UserHistory::default();
        h.record("きょう", "今日");
        h.save(&path).unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        assert_eq!(UserHistory::load(&path).unwrap(), h);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_does_not_follow_a_symlinked_history() {
        let dir = secure_test_dir("load-link");
        let mut h = UserHistory::default();
        h.record("きょう", "今日");
        let real = dir.join("elsewhere.bin");
        h.save(&real).unwrap();
        let path = dir.join("history.json");
        std::os::unix::fs::symlink(&real, &path).unwrap();
        assert!(UserHistory::load(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_the_newest_corrupt_backups_are_kept() {
        let dir = secure_test_dir("backups");
        let path = dir.join("history.json");
        for secs in [100, 300, 200, 50] {
            std::fs::write(dir.join(format!("history.json.corrupt-{secs}")), b"x").unwrap();
        }
        std::fs::write(dir.join("history.json.corrupt-notes"), b"x").unwrap();
        std::fs::write(&path, b"not json").unwrap();
        let (h, note) = UserHistory::load_or_recover(&path);
        assert_eq!(h, UserHistory::default());
        assert!(note.is_some());
        let mut left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        // The fresh backup (now) and the newest old one (300) remain; the
        // non-numeric name is not ours and stays.
        assert_eq!(left.len(), 3, "{left:?}");
        assert!(left.contains(&"history.json.corrupt-300".to_string()));
        assert!(left.contains(&"history.json.corrupt-notes".to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreadable_json_history_error_does_not_quote_contents() {
        let json = br#"{"entries":{"\u3072\u307f\t\u79d8\u5bc6":{"count":"secret-word","last_used":1}},"clock":1}"#;
        let err = UserHistory::from_json_bytes(json).expect_err("bad count type");
        let message = err.to_string();
        assert!(!message.contains("secret-word"), "{message}");
        assert!(message.contains("line 1"), "{message}");
    }
    use crate::candidate::CandidateSource;

    fn temp_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "kajiki-history-test-{}-{}",
            std::process::id(),
            name
        ))
    }

    fn reference_top(
        history: &UserHistory,
        prefix: &str,
        limit: usize,
    ) -> Vec<(String, String, HistoryEntry)> {
        let mut seen = rustc_hash::FxHashSet::default();
        history
            .starting_with(prefix)
            .into_iter()
            .filter(|(_, surface, _)| seen.insert(surface.clone()))
            .take(limit)
            .collect()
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
    fn is_sensitive_text_detects_secret_like_text() {
        for text in [
            "4111111111111111",
            "暗証番号は1234です",
            "０９０１２３４５６７８",
            "090-1234-5678",
            "foo@example.com",
            "ｆｏｏ＠ｅｘａｍｐｌｅ．ｃｏｍ",
            "https://example.com",
            "WWW.example",
            "abcd1234",
            "pass12345word",
        ] {
            assert!(is_sensitive_text(text), "{text:?} should be sensitive");
        }

        for text in [
            "",
            "きょう",
            "今日は晴れ",
            "123",
            "2月3日",
            "@",
            "abc",
            "abcdefgh",
            "12abc",
            "ＡＢＣ",
            "iPhone",
            "1,234",
        ] {
            assert!(!is_sensitive_text(text), "{text:?} should not be sensitive");
        }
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
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("history.json.corrupt-")
            })
            .collect();
        assert_eq!(backups.len(), 1);
        // A missing file is not a problem.
        let (_, note) = UserHistory::load_or_recover(&path);
        assert!(note.is_none());
        // Saved files are readable by the owner only.
        let mut h = UserHistory::new();
        h.record("きょう", "今日");
        h.save(&path).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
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
        h.record_boundary_edit("きのうここではきものをぬいだ", &[3, 4, 4, 3], &[3, 3, 5, 3]);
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
        assert_eq!(loaded.get_boundary("きょうは").unwrap().lengths, vec![2, 2]);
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

    #[test]
    fn starting_with_top_matches_reference_with_dedup_and_forget() {
        let mut h = UserHistory::new();
        // Cross the overlay threshold so the entries are split between the
        // base index and the overlay.
        for i in 0..(OVERLAY_MERGE_THRESHOLD + 1) {
            h.record(&format!("きょう{i:04}"), "x");
        }
        assert!(!h.base_entries.is_empty());
        h.record("きょう", "今日");
        h.record("きょう", "京");
        h.record("きょうがく", "今日");
        h.record("きょう", "今日");
        h.record("きょうい", "京");
        assert!(!h.overlay.is_empty());
        assert!(h.forget("きょう", "京"));
        assert!(h.forget("きょう0001", "x"));

        for limit in 0..=8 {
            assert_eq!(
                h.starting_with_top("き", limit),
                reference_top(&h, "き", limit),
                "limit={limit}"
            );
        }
        // surface dedup keeps the newest reading for the same surface.
        let top = h.starting_with_top("き", 20);
        let today: Vec<&str> = top
            .iter()
            .filter(|(_, surface, _)| surface == "今日")
            .map(|(reading, _, _)| reading.as_str())
            .collect();
        assert_eq!(today, vec!["きょう"]);
        assert!(
            !top.iter()
                .any(|(reading, surface, _)| reading == "きょう" && surface == "京")
        );
    }

    #[test]
    fn has_reading_handles_base_overlay_forget_and_prefixes() {
        let mut h = UserHistory::new();
        assert!(!h.has_reading("き"));
        h.record("きょう", "今日");
        assert!(h.has_reading("きょう"));
        assert!(!h.has_reading("き"));
        assert!(!h.has_reading(""));
        h.record("き", "木");
        assert!(h.has_reading("き"));
        assert!(h.has_reading("きょう"));
        assert!(h.forget("きょう", "今日"));
        assert!(!h.has_reading("きょう"));
        assert!(h.has_reading("き"));

        // Put one entry in the base index and another in the overlay.
        for i in 0..(OVERLAY_MERGE_THRESHOLD + 1) {
            h.record(&format!("よみ{i:04}"), "語");
        }
        assert!(!h.base_entries.is_empty());
        h.record("おーバーレイ", "重");
        assert!(!h.overlay.is_empty());
        assert!(h.has_reading("よみ0000"));
        assert!(h.has_reading("おーバーレイ"));
        assert!(!h.has_reading("よみ"));
        assert!(h.forget("よみ0000", "語"));
        assert!(!h.has_reading("よみ0000"));
    }

    #[test]
    fn binary_snapshot_roundtrip_permissions_and_corruption() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = temp_dir("binary_snapshot");
        let path = dir.join("history.bin");
        let mut h = UserHistory::new();
        assert!(h.reset_if_newer(7));
        h.record("きょう", "京");
        h.record("あした", "明日");
        h.record_boundary("きょうは", &[2, 2]);
        h.record_bigram("今日", "は");
        h.record_bigram("今日", "の");
        h.save(&path).unwrap();

        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.starts_with(SNAPSHOT_MAGIC));
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let loaded = UserHistory::load(&path).unwrap();
        assert_eq!(loaded, h);
        assert_eq!(loaded.reset_seq(), 7);
        assert_eq!(loaded.clock, h.clock);
        assert_eq!(loaded.get_boundary("きょうは").unwrap().lengths, vec![2, 2]);
        assert_eq!(loaded.next_words("今日").len(), 2);

        // A flipped checksum byte is rejected.
        let mut tampered = bytes.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0xff;
        std::fs::write(&path, &tampered).unwrap();
        let err = UserHistory::load(&path).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);

        let (recovered, note) = UserHistory::load_or_recover(&path);
        assert!(recovered.is_empty());
        assert!(note.unwrap().contains("moved it to"));
        assert!(!path.exists());
        let backups: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("history.bin.corrupt-")
            })
            .collect();
        assert_eq!(backups.len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_json_is_migrated_to_binary() {
        let dir = temp_dir("json_migration");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("history.json");
        let json = r#"{"entries":{"きょう\t京":{"count":2,"last_used":1},"あした\t明日":{"count":1,"last_used":2}},"clock":3,"reset_seq":4,"boundaries":{"きょう":{"lengths":[1,1],"count":2,"last_used":2}},"bigrams":{"今日":{"は":{"count":1,"last_used":3}}}}"#;
        std::fs::write(&path, json).unwrap();

        let loaded = UserHistory::load(&path).unwrap();
        assert!(loaded.get("きょう", "京").is_some());
        assert_eq!(loaded.reset_seq(), 4);
        assert_eq!(loaded.clock, 3);
        assert_eq!(loaded.boundary_len(), 1);
        assert_eq!(loaded.bigram_key_len(), 1);
        let before = loaded.clone();

        loaded.save(&path).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.starts_with(SNAPSHOT_MAGIC));
        let migrated = UserHistory::load(&path).unwrap();
        assert_eq!(migrated, before);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn overlay_merges_after_threshold() {
        let mut h = UserHistory::new();
        for i in 0..=OVERLAY_MERGE_THRESHOLD {
            h.record(&format!("よみ{i:04}"), &format!("語{i:04}"));
        }
        assert!(h.overlay.is_empty());
        assert_eq!(h.len(), OVERLAY_MERGE_THRESHOLD + 1);
        for i in 0..=OVERLAY_MERGE_THRESHOLD {
            assert_eq!(
                h.get(&format!("よみ{i:04}"), &format!("語{i:04}"))
                    .unwrap()
                    .count,
                1
            );
        }
        assert_eq!(h.starting_with("よみ").len(), OVERLAY_MERGE_THRESHOLD + 1);
        assert_eq!(h.starting_with_top("よみ", 10).len(), 10);
        assert_eq!(
            h.starting_with_top("よみ", 10),
            reference_top(&h, "よみ", 10)
        );

        let newest = format!("よみ{:04}", OVERLAY_MERGE_THRESHOLD);
        let newest_surface = format!("語{:04}", OVERLAY_MERGE_THRESHOLD);
        h.prune(100);
        assert_eq!(h.len(), 100);
        assert!(h.get(&newest, &newest_surface).is_some());
        assert!(h.get("よみ0000", "語0000").is_none());
        assert!(h.get("よみ0412", "語0412").is_none());
        assert_eq!(h.starting_with("よみ").len(), 100);
    }
}
