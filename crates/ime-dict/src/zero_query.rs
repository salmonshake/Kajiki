//! Mozc `zero_query.def` / `zero_query_number.def` parsers and the optional
//! `ZQRY` section.
//!
//! The `ZQRY` payload groups candidate values by `(kind, key)` so that a lookup
//! is a binary search over `key_offsets` followed by a zero-allocation walk over
//! the matching group. All integers are little-endian:
//!
//! - header: `key_count` u32 | `value_count` u32 | `keys_blob_len` u32 |
//!   `values_blob_len` u32
//! - `key_offsets`: u32[key_count + 1] (byte offsets into `keys_blob`)
//! - `value_group_starts`: u32[key_count + 1] (value indices)
//! - `value_offsets`: u32[value_count + 1] (byte offsets into `values_blob`)
//! - `key_kinds`: u8[key_count]
//! - `keys_blob`: u8[keys_blob_len]
//! - `values_blob`: u8[values_blob_len]

use std::collections::HashMap;
use std::ops::Range;

use crate::error::{DictError, Result};

const HEADER_SIZE: usize = 16;

/// The kind of a zero-query table entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum ZeroQueryKind {
    /// Entries from Mozc's `zero_query.def` (general preceding text).
    General = 0,
    /// Entries from Mozc's `zero_query_number.def` (counters after numbers;
    /// key is ASCII digits or `"default"`).
    Number = 1,
}

impl ZeroQueryKind {
    #[inline]
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::General),
            1 => Some(Self::Number),
            _ => None,
        }
    }
}

/// A parsed zero-query entry before it is serialized into the dictionary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawZeroQueryEntry {
    pub kind: ZeroQueryKind,
    pub key: String,
    pub values: Vec<String>,
}

#[inline]
fn has_control(s: &str) -> bool {
    s.chars().any(char::is_control)
}

/// Trims a raw TSV line and strips a trailing carriage return.
#[inline]
fn clean_line(line: &str) -> &str {
    line.strip_suffix('\r').unwrap_or(line)
}

/// Parses Mozc `zero_query.def` or `zero_query_number.def`.
///
/// Each non-comment line is `key<TAB>value[,value...]`. Invalid keys, invalid
/// values, and lines without usable values are dropped.
pub fn parse_zero_query_def(text: &str, kind: ZeroQueryKind) -> Vec<RawZeroQueryEntry> {
    let mut out = Vec::new();
    for raw in text.split('\n') {
        let line = clean_line(raw);
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let mut cols = line.split('\t');
        let (Some(col0), Some(col1)) = (cols.next(), cols.next()) else {
            continue;
        };
        let key = col0.trim();
        if key.is_empty() || has_control(key) {
            continue;
        }
        let mut values = Vec::new();
        for value in col1.split(',') {
            let value = value.trim();
            if value.is_empty() || has_control(value) {
                continue;
            }
            values.push(value.to_string());
        }
        if values.is_empty() {
            continue;
        }
        out.push(RawZeroQueryEntry {
            kind,
            key: key.to_string(),
            values,
        });
    }
    out
}

/// Serializes zero-query entries into a `ZQRY` section payload.
///
/// Invalid keys and values are dropped. Entries sharing the same `(kind, key)`
/// are merged preserving the first-seen value order, duplicate values are
/// removed, and keys are sorted by kind then UTF-8 bytes. Empty keys are not
/// emitted.
pub fn encode_zero_query(entries: &[RawZeroQueryEntry]) -> Vec<u8> {
    struct Group {
        kind: ZeroQueryKind,
        key: String,
        values: Vec<String>,
    }

    let mut groups: Vec<Group> = Vec::new();
    let mut index: HashMap<(u8, &str), usize> = HashMap::new();
    for entry in entries {
        if entry.key.is_empty() || has_control(&entry.key) {
            continue;
        }
        let mut values: Vec<&str> = Vec::new();
        for value in &entry.values {
            if value.is_empty() || has_control(value) {
                continue;
            }
            values.push(value.as_str());
        }
        if values.is_empty() {
            continue;
        }
        let map_key = (entry.kind as u8, entry.key.as_str());
        match index.get(&map_key) {
            Some(&at) => {
                let group = &mut groups[at];
                for value in values {
                    if !group
                        .values
                        .iter()
                        .any(|existing| existing.as_str() == value)
                    {
                        group.values.push(value.to_string());
                    }
                }
            }
            None => {
                index.insert(map_key, groups.len());
                let mut merged = Vec::with_capacity(values.len());
                for value in values {
                    if !merged
                        .iter()
                        .any(|existing: &String| existing.as_str() == value)
                    {
                        merged.push(value.to_string());
                    }
                }
                groups.push(Group {
                    kind: entry.kind,
                    key: entry.key.clone(),
                    values: merged,
                });
            }
        }
    }

    // `str` ordering is UTF-8 byte ordering, so this matches `key.as_bytes()`.
    groups.sort_by(|a, b| {
        (a.kind as u8)
            .cmp(&(b.kind as u8))
            .then_with(|| a.key.as_bytes().cmp(b.key.as_bytes()))
    });
    groups.retain(|group| !group.key.is_empty() && !group.values.is_empty());

    let key_count = groups.len();
    let value_count: usize = groups.iter().map(|g| g.values.len()).sum();

    let mut key_offsets = Vec::with_capacity(key_count + 1);
    let mut keys_blob = Vec::new();
    key_offsets.push(0u32);
    for group in &groups {
        keys_blob.extend_from_slice(group.key.as_bytes());
        key_offsets.push(keys_blob.len() as u32);
    }

    let mut value_group_starts = Vec::with_capacity(key_count + 1);
    let mut value_offsets = Vec::with_capacity(value_count + 1);
    let mut values_blob = Vec::new();
    value_group_starts.push(0u32);
    value_offsets.push(0u32);
    let mut value_index = 0u32;
    for group in &groups {
        for value in &group.values {
            values_blob.extend_from_slice(value.as_bytes());
            value_offsets.push(values_blob.len() as u32);
            value_index += 1;
        }
        value_group_starts.push(value_index);
    }

    let mut out = Vec::with_capacity(
        HEADER_SIZE
            + (key_offsets.len() + value_group_starts.len() + value_offsets.len()) * 4
            + key_count
            + keys_blob.len()
            + values_blob.len(),
    );
    out.extend_from_slice(&(key_count as u32).to_le_bytes());
    out.extend_from_slice(&(value_count as u32).to_le_bytes());
    out.extend_from_slice(&(keys_blob.len() as u32).to_le_bytes());
    out.extend_from_slice(&(values_blob.len() as u32).to_le_bytes());
    for offset in &key_offsets {
        out.extend_from_slice(&offset.to_le_bytes());
    }
    for start in &value_group_starts {
        out.extend_from_slice(&start.to_le_bytes());
    }
    for offset in &value_offsets {
        out.extend_from_slice(&offset.to_le_bytes());
    }
    for group in &groups {
        out.push(group.kind as u8);
    }
    out.extend_from_slice(&keys_blob);
    out.extend_from_slice(&values_blob);
    out
}

#[inline]
fn read_u32(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
}

fn format_err(msg: impl Into<String>) -> DictError {
    DictError::Format(msg.into())
}

/// Validates that an offset table is non-decreasing, starts at 0, and that its
/// last entry equals `limit`.
fn check_offsets(data: &[u8], start: usize, count: usize, limit: usize) -> Result<()> {
    let mut prev = read_u32(data, start) as usize;
    if prev != 0 {
        return Err(format_err("zero query offset table must start at 0"));
    }
    let mut i = 1usize;
    while i < count {
        let cur = read_u32(data, start + i * 4) as usize;
        if cur < prev || cur > limit {
            return Err(format_err("zero query offset table is not monotonic"));
        }
        prev = cur;
        i += 1;
    }
    if prev != limit {
        return Err(format_err(
            "zero query offset table does not cover its blob",
        ));
    }
    Ok(())
}

fn check_char_boundaries(data: &[u8], start: usize, count: usize, blob: &str) -> Result<()> {
    let mut i = 0usize;
    while i < count {
        let offset = read_u32(data, start + i * 4) as usize;
        if !blob.is_char_boundary(offset) {
            return Err(format_err("zero query offset is not a char boundary"));
        }
        i += 1;
    }
    Ok(())
}

/// Zero-copy view over a `ZQRY` section.
#[derive(Debug, Clone)]
pub struct ZeroQueryTable {
    key_count: usize,
    value_count: usize,
    key_offsets: Range<usize>,
    value_group_starts: Range<usize>,
    value_offsets: Range<usize>,
    key_kinds: Range<usize>,
    keys_blob: Range<usize>,
    values_blob: Range<usize>,
    max_general_key_chars: usize,
}

impl ZeroQueryTable {
    pub fn parse(data: &[u8], range: Range<usize>) -> Result<Self> {
        if range.start > range.end || range.end > data.len() {
            return Err(format_err("zero query section out of bounds"));
        }
        if range.len() < HEADER_SIZE {
            return Err(format_err("zero query section too short"));
        }
        let s = range.start;
        let key_count = read_u32(data, s) as usize;
        let value_count = read_u32(data, s + 4) as usize;
        let keys_blob_len = read_u32(data, s + 8) as usize;
        let values_blob_len = read_u32(data, s + 12) as usize;

        let key_slots = key_count
            .checked_add(1)
            .ok_or_else(|| format_err("zero query key count overflow"))?;
        let value_slots = value_count
            .checked_add(1)
            .ok_or_else(|| format_err("zero query value count overflow"))?;
        let key_slots_bytes = key_slots
            .checked_mul(4)
            .ok_or_else(|| format_err("zero query key table overflow"))?;
        let value_slots_bytes = value_slots
            .checked_mul(4)
            .ok_or_else(|| format_err("zero query value table overflow"))?;

        let key_offsets_start = s
            .checked_add(HEADER_SIZE)
            .ok_or_else(|| format_err("zero query section overflow"))?;
        let value_group_starts_start = key_offsets_start
            .checked_add(key_slots_bytes)
            .ok_or_else(|| format_err("zero query section overflow"))?;
        let value_offsets_start = value_group_starts_start
            .checked_add(key_slots_bytes)
            .ok_or_else(|| format_err("zero query section overflow"))?;
        let key_kinds_start = value_offsets_start
            .checked_add(value_slots_bytes)
            .ok_or_else(|| format_err("zero query section overflow"))?;
        let keys_blob_start = key_kinds_start
            .checked_add(key_count)
            .ok_or_else(|| format_err("zero query section overflow"))?;
        let values_blob_start = keys_blob_start
            .checked_add(keys_blob_len)
            .ok_or_else(|| format_err("zero query section overflow"))?;
        let end = values_blob_start
            .checked_add(values_blob_len)
            .ok_or_else(|| format_err("zero query section overflow"))?;
        if end != range.end {
            return Err(format_err("zero query section size mismatch"));
        }

        check_offsets(data, key_offsets_start, key_slots, keys_blob_len)?;
        check_offsets(data, value_group_starts_start, key_slots, value_count)?;
        check_offsets(data, value_offsets_start, value_slots, values_blob_len)?;

        let keys_blob = std::str::from_utf8(&data[keys_blob_start..values_blob_start])
            .map_err(|_| format_err("zero query keys are not valid UTF-8"))?;
        let values_blob = std::str::from_utf8(&data[values_blob_start..end])
            .map_err(|_| format_err("zero query values are not valid UTF-8"))?;
        check_char_boundaries(data, key_offsets_start, key_slots, keys_blob)?;
        check_char_boundaries(data, value_offsets_start, value_slots, values_blob)?;

        let mut i = 0usize;
        while i < key_count {
            if data[key_kinds_start + i] > ZeroQueryKind::Number as u8 {
                return Err(format_err("invalid zero query kind"));
            }
            i += 1;
        }

        let mut table = Self {
            key_count,
            value_count,
            key_offsets: key_offsets_start..value_group_starts_start,
            value_group_starts: value_group_starts_start..value_offsets_start,
            value_offsets: value_offsets_start..key_kinds_start,
            key_kinds: key_kinds_start..keys_blob_start,
            keys_blob: keys_blob_start..values_blob_start,
            values_blob: values_blob_start..end,
            max_general_key_chars: 0,
        };

        let mut prev: Option<(ZeroQueryKind, &str)> = None;
        for index in 0..key_count {
            let cur = (table.kind_at(data, index), table.key_at(data, index));
            if let Some(prev) = prev
                && prev >= cur
            {
                return Err(format_err("zero query keys are not strictly ascending"));
            }
            if let ZeroQueryKind::General = cur.0 {
                table.max_general_key_chars =
                    table.max_general_key_chars.max(cur.1.chars().count());
            }
            prev = Some(cur);
        }

        Ok(table)
    }

    #[inline]
    pub fn key_count(&self) -> usize {
        self.key_count
    }

    #[inline]
    pub fn entry_count(&self) -> usize {
        self.value_count
    }

    #[inline]
    pub fn max_general_key_chars(&self) -> usize {
        self.max_general_key_chars
    }

    #[inline]
    fn kind_at(&self, data: &[u8], index: usize) -> ZeroQueryKind {
        ZeroQueryKind::from_u8(data[self.key_kinds.start + index]).unwrap_or(ZeroQueryKind::General)
    }

    fn key_at<'a>(&self, data: &'a [u8], index: usize) -> &'a str {
        let offsets = self.key_offsets.start + index * 4;
        let start = read_u32(data, offsets) as usize;
        let end = read_u32(data, offsets + 4) as usize;
        let blob_start = self.keys_blob.start;
        std::str::from_utf8(&data[blob_start + start..blob_start + end]).unwrap_or("")
    }

    fn value_at<'a>(&self, data: &'a [u8], index: usize) -> &'a str {
        let offsets = self.value_offsets.start + index * 4;
        let start = read_u32(data, offsets) as usize;
        let end = read_u32(data, offsets + 4) as usize;
        let blob_start = self.values_blob.start;
        std::str::from_utf8(&data[blob_start + start..blob_start + end]).unwrap_or("")
    }

    /// Calls `f` with every value registered for `(kind, key)`.
    ///
    /// Performs a binary search over `(kind, key)` and never allocates.
    pub fn for_each(&self, data: &[u8], kind: ZeroQueryKind, key: &str, f: impl FnMut(&str)) {
        self.for_each_ref(data, kind, key, f);
    }

    /// Borrowing variant of [`Self::for_each`] used to build owned results.
    pub(crate) fn for_each_ref<'a>(
        &self,
        data: &'a [u8],
        kind: ZeroQueryKind,
        key: &str,
        mut f: impl FnMut(&'a str),
    ) {
        let mut lo = 0usize;
        let mut hi = self.key_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match (self.kind_at(data, mid), self.key_at(data, mid)).cmp(&(kind, key)) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let group_start =
                        read_u32(data, self.value_group_starts.start + mid * 4) as usize;
                    let group_end =
                        read_u32(data, self.value_group_starts.start + (mid + 1) * 4) as usize;
                    for index in group_start..group_end {
                        f(self.value_at(data, index));
                    }
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(kind: ZeroQueryKind, key: &str, values: &[&str]) -> RawZeroQueryEntry {
        RawZeroQueryEntry {
            kind,
            key: key.to_string(),
            values: values.iter().map(|v| (*v).to_string()).collect(),
        }
    }

    fn lookup(table: &ZeroQueryTable, data: &[u8], kind: ZeroQueryKind, key: &str) -> Vec<String> {
        let mut out = Vec::new();
        table.for_each(data, kind, key, |value| out.push(value.to_string()));
        out
    }

    #[test]
    fn kind_from_u8() {
        assert_eq!(ZeroQueryKind::from_u8(0), Some(ZeroQueryKind::General));
        assert_eq!(ZeroQueryKind::from_u8(1), Some(ZeroQueryKind::Number));
        assert_eq!(ZeroQueryKind::from_u8(2), None);
        assert_eq!(ZeroQueryKind::from_u8(255), None);
    }

    #[test]
    fn parse_zero_query_def_basic() {
        let text = concat!(
            "# comment\n",
            "\n",
            "   \n",
            "key1\tA, B ,,A\r\n",
            "key2\tC\n",
            "key1\tD,B\n",
            "no_values\t , ,\n",
            "no_tab\n",
            "\tA\n",
            "bad\u{7}key\tA\n",
            "key3\tE,\u{7}F\n",
            "key4\tG\thidden\n",
        );
        let entries = parse_zero_query_def(text, ZeroQueryKind::General);
        let got: Vec<(&str, Vec<&str>)> = entries
            .iter()
            .map(|e| {
                (
                    e.key.as_str(),
                    e.values.iter().map(|v| v.as_str()).collect(),
                )
            })
            .collect();
        let expected: Vec<(&str, Vec<&str>)> = vec![
            ("key1", vec!["A", "B", "A"]),
            ("key2", vec!["C"]),
            ("key1", vec!["D", "B"]),
            ("key3", vec!["E"]),
            ("key4", vec!["G"]),
        ];
        assert_eq!(got, expected);
        assert!(entries.iter().all(|e| e.kind == ZeroQueryKind::General));

        // Encoding merges duplicate keys and removes duplicate values.
        let bytes = encode_zero_query(&entries);
        let table = ZeroQueryTable::parse(&bytes, 0..bytes.len()).unwrap();
        assert_eq!(
            lookup(&table, &bytes, ZeroQueryKind::General, "key1"),
            vec!["A", "B", "D"]
        );
        assert_eq!(
            lookup(&table, &bytes, ZeroQueryKind::General, "key2"),
            vec!["C"]
        );
        assert_eq!(
            lookup(&table, &bytes, ZeroQueryKind::General, "key3"),
            vec!["E"]
        );
        assert_eq!(
            lookup(&table, &bytes, ZeroQueryKind::General, "key4"),
            vec!["G"]
        );
    }

    #[test]
    fn encode_decode_roundtrip() {
        let entries = vec![
            raw(ZeroQueryKind::General, "default", &["一般", "汎用"]),
            raw(ZeroQueryKind::Number, "default", &["個"]),
            raw(ZeroQueryKind::Number, "1", &["月", "ヶ月"]),
            raw(ZeroQueryKind::General, "ありがとうございます", &["感謝"]),
            raw(ZeroQueryKind::Number, "1234567890", &["数字"]),
            raw(ZeroQueryKind::General, "", &["empty key"]),
            raw(ZeroQueryKind::General, "bad\u{7}", &["control key"]),
            raw(ZeroQueryKind::General, "ok", &["", "good", "bad\u{7}"]),
        ];
        let bytes = encode_zero_query(&entries);
        let table = ZeroQueryTable::parse(&bytes, 0..bytes.len()).unwrap();

        assert_eq!(table.key_count(), 6);
        assert_eq!(table.entry_count(), 8);
        assert_eq!(table.max_general_key_chars(), 10);

        assert_eq!(
            lookup(&table, &bytes, ZeroQueryKind::General, "default"),
            vec!["一般", "汎用"]
        );
        assert_eq!(
            lookup(&table, &bytes, ZeroQueryKind::Number, "default"),
            vec!["個"]
        );
        // Namespaces are separated: `Number("default")` is not `General("default")`.
        assert!(lookup(&table, &bytes, ZeroQueryKind::General, "1").is_empty());
        assert_eq!(
            lookup(&table, &bytes, ZeroQueryKind::Number, "1"),
            vec!["月", "ヶ月"]
        );
        assert_eq!(
            lookup(&table, &bytes, ZeroQueryKind::Number, "1234567890"),
            vec!["数字"]
        );
        assert_eq!(
            lookup(&table, &bytes, ZeroQueryKind::General, "ok"),
            vec!["good"]
        );
        assert!(lookup(&table, &bytes, ZeroQueryKind::General, "missing").is_empty());
    }

    #[test]
    fn empty_section_parses() {
        let bytes = encode_zero_query(&[]);
        let table = ZeroQueryTable::parse(&bytes, 0..bytes.len()).unwrap();
        assert_eq!(table.key_count(), 0);
        assert_eq!(table.entry_count(), 0);
        assert_eq!(table.max_general_key_chars(), 0);
        let mut calls = 0;
        table.for_each(&bytes, ZeroQueryKind::General, "x", |_| calls += 1);
        assert_eq!(calls, 0);
    }

    #[test]
    fn rejects_corrupt_sections() {
        let entries = vec![
            raw(ZeroQueryKind::General, "あ", &["x"]),
            raw(ZeroQueryKind::General, "い", &["y"]),
            raw(ZeroQueryKind::Number, "う", &["z"]),
        ];
        let good = encode_zero_query(&entries);
        let table = ZeroQueryTable::parse(&good, 0..good.len()).unwrap();
        let key_count = table.key_count();
        let value_count = table.entry_count();
        let key_offsets_start = HEADER_SIZE;
        let value_group_starts_start = key_offsets_start + (key_count + 1) * 4;
        let value_offsets_start = value_group_starts_start + (key_count + 1) * 4;
        let key_kinds_start = value_offsets_start + (value_count + 1) * 4;
        let keys_blob_start = key_kinds_start + key_count;

        // Truncated payload.
        assert!(ZeroQueryTable::parse(&good, 0..good.len() - 1).is_err());

        // Invalid header counts.
        let mut bad = good.clone();
        bad[0..4].copy_from_slice(&1000u32.to_le_bytes());
        assert!(ZeroQueryTable::parse(&bad, 0..bad.len()).is_err());

        // Non-monotonic key offsets.
        let mut bad = good.clone();
        bad[key_offsets_start + 4..key_offsets_start + 8].copy_from_slice(&2u32.to_le_bytes());
        bad[key_offsets_start + 8..key_offsets_start + 12].copy_from_slice(&1u32.to_le_bytes());
        assert!(ZeroQueryTable::parse(&bad, 0..bad.len()).is_err());

        // Offset in the middle of a multi-byte character.
        let mut bad = good.clone();
        // keys are "あ", "い", "う": offsets are [0, 3, 6, 9].
        bad[key_offsets_start + 4..key_offsets_start + 8].copy_from_slice(&1u32.to_le_bytes());
        assert!(ZeroQueryTable::parse(&bad, 0..bad.len()).is_err());

        // Invalid kind byte.
        let mut bad = good.clone();
        bad[key_kinds_start] = 2;
        assert!(ZeroQueryTable::parse(&bad, 0..bad.len()).is_err());

        // Non-ascending `(kind, key)` order: swap the first two key blobs.
        let mut bad = good.clone();
        let first = bad[keys_blob_start..keys_blob_start + 3].to_vec();
        let second = bad[keys_blob_start + 3..keys_blob_start + 6].to_vec();
        bad[keys_blob_start..keys_blob_start + 3].copy_from_slice(&second);
        bad[keys_blob_start + 3..keys_blob_start + 6].copy_from_slice(&first);
        assert!(ZeroQueryTable::parse(&bad, 0..bad.len()).is_err());

        // Invalid UTF-8 in the keys blob.
        let mut bad = good.clone();
        bad[keys_blob_start] = 0xFF;
        assert!(ZeroQueryTable::parse(&bad, 0..bad.len()).is_err());

        // Invalid UTF-8 in the values blob.
        let values_blob_start =
            keys_blob_start + u32::from_le_bytes([good[8], good[9], good[10], good[11]]) as usize;
        let mut bad = good.clone();
        bad[values_blob_start] = 0xFF;
        assert!(ZeroQueryTable::parse(&bad, 0..bad.len()).is_err());

        // Out-of-bounds section range.
        assert!(ZeroQueryTable::parse(&good, 0..good.len() + 1).is_err());
        assert!(ZeroQueryTable::parse(&good, good.len()..0).is_err());
    }
}
