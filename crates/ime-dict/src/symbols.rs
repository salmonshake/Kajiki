//! Mozc emoji / symbol / emoticon parsers and the optional `SYMB` section.
//!
//! The `SYMB` payload groups surfaces by reading so that a lookup is a binary
//! search over `reading_offsets` followed by a zero-allocation walk over the
//! matching group. All integers are little-endian:
//!
//! - header: `reading_count` u32 | `entry_count` u32 | `readings_blob_len` u32 |
//!   `surfaces_blob_len` u32
//! - `reading_offsets`: u32[reading_count + 1] (byte offsets into `readings_blob`)
//! - `entry_group_starts`: u32[reading_count + 1] (entry indices)
//! - `surface_offsets`: u32[entry_count + 1] (byte offsets into `surfaces_blob`)
//! - `entry_kinds`: u8[entry_count]
//! - `readings_blob`: u8[readings_blob_len]
//! - `surfaces_blob`: u8[surfaces_blob_len]

use std::cmp::Ordering;
use std::ops::Range;

use crate::error::{DictError, Result};

const HEADER_SIZE: usize = 16;

/// The kind of a symbol-table entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum SymbolKind {
    Symbol = 0,
    Emoji = 1,
    Emoticon = 2,
}

impl SymbolKind {
    #[inline]
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Symbol),
            1 => Some(Self::Emoji),
            2 => Some(Self::Emoticon),
            _ => None,
        }
    }
}

/// A parsed symbol entry before it is serialized into the dictionary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawSymbolEntry {
    pub reading: String,
    pub surface: String,
    pub kind: SymbolKind,
}

/// A borrowed symbol entry returned by lookups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SymbolEntry<'a> {
    pub surface: &'a str,
    pub kind: SymbolKind,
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

/// Pushes one `(reading, surface, kind)` record for every valid whitespace
/// separated reading token in `column`.
fn push_readings(out: &mut Vec<RawSymbolEntry>, column: &str, surface: &str, kind: SymbolKind) {
    for reading in column.split_whitespace() {
        if reading.is_empty() || has_control(reading) {
            continue;
        }
        out.push(RawSymbolEntry {
            reading: reading.to_string(),
            surface: surface.to_string(),
            kind,
        });
    }
}

/// Decodes Mozc's space-separated hexadecimal code point notation.
///
/// A leading run of `>` is optional, each token may carry a `U+`/`u+` prefix,
/// and every token must be 4..=6 ASCII hex digits denoting a valid,
/// non-control (`cp >= 0x20`) scalar value.
fn decode_hex_codepoints(s: &str) -> Option<String> {
    let s = s.trim().trim_start_matches('>').trim();
    if s.is_empty() {
        return None;
    }
    let mut out = String::new();
    for token in s.split_whitespace() {
        let digits = token
            .strip_prefix("U+")
            .or_else(|| token.strip_prefix("u+"))
            .unwrap_or(token);
        if digits.len() < 4 || digits.len() > 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let cp = u32::from_str_radix(digits, 16).ok()?;
        if cp < 0x20 {
            return None;
        }
        out.push(char::from_u32(cp)?);
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Parses Mozc `emoji_data.tsv`.
pub fn parse_emoji_tsv(text: &str) -> Vec<RawSymbolEntry> {
    let mut out = Vec::new();
    for raw in text.split('\n') {
        let line = clean_line(raw);
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let mut cols = line.split('\t');
        let (Some(c0), Some(c1), Some(c2)) = (cols.next(), cols.next(), cols.next()) else {
            continue;
        };
        let c0 = c0.trim();
        if c0.is_empty() {
            continue;
        }
        let surface = match decode_hex_codepoints(c0) {
            Some(decoded) => {
                let c1 = c1.trim();
                if !c1.is_empty() && !c1.is_ascii() {
                    c1.to_string()
                } else {
                    decoded
                }
            }
            None => {
                if c0.is_ascii() {
                    continue;
                }
                c0.to_string()
            }
        };
        push_readings(&mut out, c2, &surface, SymbolKind::Emoji);
    }
    out
}

/// Parses Mozc `symbol.tsv` (`POS`, surface, readings).
pub fn parse_symbol_tsv(text: &str) -> Vec<RawSymbolEntry> {
    let mut out = Vec::new();
    for raw in text.split('\n') {
        let line = clean_line(raw);
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let mut cols = line.split('\t');
        let (Some(_c0), Some(c1), Some(c2)) = (cols.next(), cols.next(), cols.next()) else {
            continue;
        };
        let surface = c1;
        if surface.is_empty() || has_control(surface) {
            continue;
        }
        push_readings(&mut out, c2, surface, SymbolKind::Symbol);
    }
    out
}

/// Parses Mozc `emoticon.tsv` (emoticon, readings).
pub fn parse_emoticon_tsv(text: &str) -> Vec<RawSymbolEntry> {
    let mut out = Vec::new();
    for raw in text.split('\n') {
        let line = clean_line(raw);
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let mut cols = line.split('\t');
        let (Some(c0), Some(c1)) = (cols.next(), cols.next()) else {
            continue;
        };
        let surface = c0;
        if surface.is_empty() || has_control(surface) {
            continue;
        }
        push_readings(&mut out, c1, surface, SymbolKind::Emoticon);
    }
    out
}

/// Serializes symbol entries into a `SYMB` section payload.
///
/// Empty readings/surfaces are dropped. Readings are ordered by their UTF-8
/// bytes; within a reading, entries are ordered by kind and then by their
/// original input order, and duplicate surfaces keep the first occurrence.
pub fn encode_symbols(entries: &[RawSymbolEntry]) -> Vec<u8> {
    let mut filtered: Vec<&RawSymbolEntry> = entries
        .iter()
        .filter(|e| !e.reading.is_empty() && !e.surface.is_empty())
        .collect();
    // `sort_by` is stable, so entries with the same reading & kind keep their
    // original input order.
    filtered.sort_by(|a, b| {
        a.reading
            .as_bytes()
            .cmp(b.reading.as_bytes())
            .then_with(|| (a.kind as u8).cmp(&(b.kind as u8)))
    });

    let mut readings: Vec<&str> = Vec::new();
    let mut entry_group_starts: Vec<u32> = Vec::new();
    let mut surfaces: Vec<&str> = Vec::new();
    let mut kinds: Vec<u8> = Vec::new();
    let mut seen: Vec<&str> = Vec::new();

    let mut i = 0usize;
    while i < filtered.len() {
        let reading = filtered[i].reading.as_str();
        readings.push(reading);
        entry_group_starts.push(surfaces.len() as u32);
        seen.clear();
        let mut j = i;
        while j < filtered.len() && filtered[j].reading == reading {
            let entry = filtered[j];
            let surface = entry.surface.as_str();
            if !seen.contains(&surface) {
                seen.push(surface);
                surfaces.push(surface);
                kinds.push(entry.kind as u8);
            }
            j += 1;
        }
        i = j;
    }
    entry_group_starts.push(surfaces.len() as u32);

    let mut readings_blob = Vec::new();
    let mut reading_offsets = Vec::with_capacity(readings.len() + 1);
    reading_offsets.push(0u32);
    for reading in &readings {
        readings_blob.extend_from_slice(reading.as_bytes());
        reading_offsets.push(readings_blob.len() as u32);
    }

    let mut surfaces_blob = Vec::new();
    let mut surface_offsets = Vec::with_capacity(surfaces.len() + 1);
    surface_offsets.push(0u32);
    for surface in &surfaces {
        surfaces_blob.extend_from_slice(surface.as_bytes());
        surface_offsets.push(surfaces_blob.len() as u32);
    }

    let mut out = Vec::with_capacity(
        HEADER_SIZE
            + (reading_offsets.len() + entry_group_starts.len() + surface_offsets.len()) * 4
            + kinds.len()
            + readings_blob.len()
            + surfaces_blob.len(),
    );
    out.extend_from_slice(&(readings.len() as u32).to_le_bytes());
    out.extend_from_slice(&(surfaces.len() as u32).to_le_bytes());
    out.extend_from_slice(&(readings_blob.len() as u32).to_le_bytes());
    out.extend_from_slice(&(surfaces_blob.len() as u32).to_le_bytes());
    for offset in &reading_offsets {
        out.extend_from_slice(&offset.to_le_bytes());
    }
    for offset in &entry_group_starts {
        out.extend_from_slice(&offset.to_le_bytes());
    }
    for offset in &surface_offsets {
        out.extend_from_slice(&offset.to_le_bytes());
    }
    out.extend_from_slice(&kinds);
    out.extend_from_slice(&readings_blob);
    out.extend_from_slice(&surfaces_blob);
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
        return Err(format_err("symbol offset table must start at 0"));
    }
    let mut i = 1usize;
    while i < count {
        let cur = read_u32(data, start + i * 4) as usize;
        if cur < prev || cur > limit {
            return Err(format_err("symbol offset table is not monotonic"));
        }
        prev = cur;
        i += 1;
    }
    if prev != limit {
        return Err(format_err("symbol offset table does not cover its blob"));
    }
    Ok(())
}

fn check_char_boundaries(data: &[u8], start: usize, count: usize, blob: &str) -> Result<()> {
    let mut i = 0usize;
    while i < count {
        let offset = read_u32(data, start + i * 4) as usize;
        if !blob.is_char_boundary(offset) {
            return Err(format_err("symbol offset is not a char boundary"));
        }
        i += 1;
    }
    Ok(())
}

/// Zero-copy view over a `SYMB` section.
#[derive(Debug, Clone)]
pub struct SymbolTable {
    reading_count: usize,
    entry_count: usize,
    reading_offsets: Range<usize>,
    entry_group_starts: Range<usize>,
    surface_offsets: Range<usize>,
    entry_kinds: Range<usize>,
    readings_blob: Range<usize>,
    surfaces_blob: Range<usize>,
}

impl SymbolTable {
    pub fn parse(data: &[u8], range: Range<usize>) -> Result<Self> {
        if range.start > range.end || range.end > data.len() {
            return Err(format_err("symbol section out of bounds"));
        }
        if range.len() < HEADER_SIZE {
            return Err(format_err("symbol section too short"));
        }
        let s = range.start;
        let reading_count = read_u32(data, s) as usize;
        let entry_count = read_u32(data, s + 4) as usize;
        let readings_blob_len = read_u32(data, s + 8) as usize;
        let surfaces_blob_len = read_u32(data, s + 12) as usize;

        let reading_slots = reading_count
            .checked_add(1)
            .ok_or_else(|| format_err("symbol reading count overflow"))?;
        let entry_slots = entry_count
            .checked_add(1)
            .ok_or_else(|| format_err("symbol entry count overflow"))?;
        let reading_slots_bytes = reading_slots
            .checked_mul(4)
            .ok_or_else(|| format_err("symbol reading table overflow"))?;
        let entry_slots_bytes = entry_slots
            .checked_mul(4)
            .ok_or_else(|| format_err("symbol surface table overflow"))?;

        let reading_offsets_start = s
            .checked_add(HEADER_SIZE)
            .ok_or_else(|| format_err("symbol section overflow"))?;
        let entry_group_starts_start = reading_offsets_start
            .checked_add(reading_slots_bytes)
            .ok_or_else(|| format_err("symbol section overflow"))?;
        let surface_offsets_start = entry_group_starts_start
            .checked_add(reading_slots_bytes)
            .ok_or_else(|| format_err("symbol section overflow"))?;
        let entry_kinds_start = surface_offsets_start
            .checked_add(entry_slots_bytes)
            .ok_or_else(|| format_err("symbol section overflow"))?;
        let readings_blob_start = entry_kinds_start
            .checked_add(entry_count)
            .ok_or_else(|| format_err("symbol section overflow"))?;
        let surfaces_blob_start = readings_blob_start
            .checked_add(readings_blob_len)
            .ok_or_else(|| format_err("symbol section overflow"))?;
        let end = surfaces_blob_start
            .checked_add(surfaces_blob_len)
            .ok_or_else(|| format_err("symbol section overflow"))?;
        if end != range.end {
            return Err(format_err("symbol section size mismatch"));
        }

        check_offsets(
            data,
            reading_offsets_start,
            reading_slots,
            readings_blob_len,
        )?;
        check_offsets(data, entry_group_starts_start, reading_slots, entry_count)?;
        check_offsets(data, surface_offsets_start, entry_slots, surfaces_blob_len)?;

        let readings_blob = std::str::from_utf8(&data[readings_blob_start..surfaces_blob_start])
            .map_err(|_| format_err("symbol readings are not valid UTF-8"))?;
        let surfaces_blob = std::str::from_utf8(&data[surfaces_blob_start..end])
            .map_err(|_| format_err("symbol surfaces are not valid UTF-8"))?;
        check_char_boundaries(data, reading_offsets_start, reading_slots, readings_blob)?;
        check_char_boundaries(data, surface_offsets_start, entry_slots, surfaces_blob)?;

        let mut i = 0usize;
        while i < entry_count {
            if data[entry_kinds_start + i] > SymbolKind::Emoticon as u8 {
                return Err(format_err("invalid symbol kind"));
            }
            i += 1;
        }

        Ok(Self {
            reading_count,
            entry_count,
            reading_offsets: reading_offsets_start..entry_group_starts_start,
            entry_group_starts: entry_group_starts_start..surface_offsets_start,
            surface_offsets: surface_offsets_start..entry_kinds_start,
            entry_kinds: entry_kinds_start..readings_blob_start,
            readings_blob: readings_blob_start..surfaces_blob_start,
            surfaces_blob: surfaces_blob_start..end,
        })
    }

    #[inline]
    pub fn reading_count(&self) -> usize {
        self.reading_count
    }

    #[inline]
    pub fn entry_count(&self) -> usize {
        self.entry_count
    }

    fn reading_at<'a>(&self, data: &'a [u8], index: usize) -> &'a str {
        let offsets = self.reading_offsets.start + index * 4;
        let start = read_u32(data, offsets) as usize;
        let end = read_u32(data, offsets + 4) as usize;
        let blob_start = self.readings_blob.start;
        std::str::from_utf8(&data[blob_start + start..blob_start + end]).unwrap_or("")
    }

    /// Calls `f` with every `(surface, kind)` in the group for `reading`.
    ///
    /// Performs a binary search over `reading_offsets` and never allocates.
    pub fn for_each(&self, data: &[u8], reading: &str, f: impl FnMut(&str, SymbolKind)) {
        self.for_each_ref(data, reading, f);
    }

    /// Borrowing variant of [`Self::for_each`] used to build owned results.
    pub(crate) fn for_each_ref<'a>(
        &self,
        data: &'a [u8],
        reading: &str,
        mut f: impl FnMut(&'a str, SymbolKind),
    ) {
        let mut lo = 0usize;
        let mut hi = self.reading_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match self.reading_at(data, mid).cmp(reading) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => {
                    let group_start =
                        read_u32(data, self.entry_group_starts.start + mid * 4) as usize;
                    let group_end =
                        read_u32(data, self.entry_group_starts.start + (mid + 1) * 4) as usize;
                    let surfaces = &data[self.surfaces_blob.clone()];
                    for index in group_start..group_end {
                        let off = read_u32(data, self.surface_offsets.start + index * 4) as usize;
                        let next =
                            read_u32(data, self.surface_offsets.start + (index + 1) * 4) as usize;
                        let surface = std::str::from_utf8(&surfaces[off..next]).unwrap_or("");
                        let kind = SymbolKind::from_u8(data[self.entry_kinds.start + index])
                            .unwrap_or(SymbolKind::Symbol);
                        f(surface, kind);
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

    fn raw(reading: &str, surface: &str, kind: SymbolKind) -> RawSymbolEntry {
        RawSymbolEntry {
            reading: reading.to_string(),
            surface: surface.to_string(),
            kind,
        }
    }

    fn decode_all(bytes: &[u8]) -> (usize, Vec<(String, String, SymbolKind)>) {
        let table = SymbolTable::parse(bytes, 0..bytes.len()).unwrap();
        let mut out = Vec::new();
        // Recover the readings by walking the offset table and looking each one up.
        let reading_count = table.reading_count();
        for i in 0..reading_count {
            let reading = table.reading_at(bytes, i).to_string();
            table.for_each(bytes, &reading, |surface, kind| {
                out.push((reading.clone(), surface.to_string(), kind));
            });
        }
        (reading_count, out)
    }

    #[test]
    fn kind_from_u8() {
        assert_eq!(SymbolKind::from_u8(0), Some(SymbolKind::Symbol));
        assert_eq!(SymbolKind::from_u8(1), Some(SymbolKind::Emoji));
        assert_eq!(SymbolKind::from_u8(2), Some(SymbolKind::Emoticon));
        assert_eq!(SymbolKind::from_u8(3), None);
        assert_eq!(SymbolKind::from_u8(255), None);
    }

    #[test]
    fn parse_symbol_tsv_basic() {
        let text = concat!(
            "# comment\n",
            "\n",
            "名詞,記号,一般,*\t→\tやじるし ヤジルシ\r\n",
            "名詞,記号,一般,*\t \tすぺーす\n",
            "too\tfew\n",
            "名詞,記号,一般,*\t＋\t！ ＋ plus\n",
            "名詞,記号,一般,*\t\u{7}\tこんとろーる\n",
        );
        let entries = parse_symbol_tsv(text);
        let got: Vec<(&str, &str, SymbolKind)> = entries
            .iter()
            .map(|e| (e.reading.as_str(), e.surface.as_str(), e.kind))
            .collect();
        assert_eq!(
            got,
            vec![
                ("やじるし", "→", SymbolKind::Symbol),
                ("ヤジルシ", "→", SymbolKind::Symbol),
                ("すぺーす", " ", SymbolKind::Symbol),
                ("！", "＋", SymbolKind::Symbol),
                ("＋", "＋", SymbolKind::Symbol),
                ("plus", "＋", SymbolKind::Symbol),
            ]
        );
    }

    #[test]
    fn parse_emoticon_tsv_basic() {
        let text = concat!(
            "# comment\n",
            "(´・ω・｀)\tかおもじ かお\r\n",
            "\tよみなし\n",
            "(*^^*)\n",
            "ok\t\n",
            "(;_;)\t\u{7}こんとろーる なき\n",
        );
        let entries = parse_emoticon_tsv(text);
        let got: Vec<(&str, &str, SymbolKind)> = entries
            .iter()
            .map(|e| (e.reading.as_str(), e.surface.as_str(), e.kind))
            .collect();
        assert_eq!(
            got,
            vec![
                ("かおもじ", "(´・ω・｀)", SymbolKind::Emoticon),
                ("かお", "(´・ω・｀)", SymbolKind::Emoticon),
                ("なき", "(;_;)", SymbolKind::Emoticon),
            ]
        );
    }

    #[test]
    fn parse_emoji_tsv_hex_and_utf8_forms() {
        let text = concat!(
            "# comment\n",
            "\n",
            ">1F600\t😀\tえがお にっこり\r\n",
            "1F601\t\tわらい\n",
            ">U+1F602 u+1F603\t😄\tほほえみ\n",
            "😢\t\tなみだ\n",
            "\t\tから\n",
            "abc\t\tあすきー\n",
            "001F\t\tせいぎょ\n",
            "D800\t\tsurrogate\n",
            "0041\t\tえー\n",
        );
        let entries = parse_emoji_tsv(text);
        let got: Vec<(&str, &str, SymbolKind)> = entries
            .iter()
            .map(|e| (e.reading.as_str(), e.surface.as_str(), e.kind))
            .collect();
        assert_eq!(
            got,
            vec![
                ("えがお", "😀", SymbolKind::Emoji),
                ("にっこり", "😀", SymbolKind::Emoji),
                ("わらい", "😁", SymbolKind::Emoji),
                ("ほほえみ", "😄", SymbolKind::Emoji),
                ("なみだ", "😢", SymbolKind::Emoji),
                ("えー", "A", SymbolKind::Emoji),
            ]
        );
    }

    #[test]
    fn parse_emoji_tsv_decode_rules() {
        assert_eq!(decode_hex_codepoints("1F600").as_deref(), Some("😀"));
        assert_eq!(decode_hex_codepoints("> 1F600").as_deref(), Some("😀"));
        assert_eq!(decode_hex_codepoints(">>1F600").as_deref(), Some("😀"));
        assert_eq!(
            decode_hex_codepoints("U+0041 u+0042").as_deref(),
            Some("AB")
        );
        assert_eq!(decode_hex_codepoints(""), None);
        assert_eq!(decode_hex_codepoints(">"), None);
        assert_eq!(decode_hex_codepoints("abc"), None);
        assert_eq!(decode_hex_codepoints("123"), None);
        assert_eq!(decode_hex_codepoints("1234567"), None);
        assert_eq!(decode_hex_codepoints("001F"), None);
        assert_eq!(decode_hex_codepoints("D800"), None);
        assert_eq!(decode_hex_codepoints("110000"), None);
        assert_eq!(decode_hex_codepoints("1F600 nope"), None);
    }

    #[test]
    fn encode_orders_kinds_and_drops_duplicates() {
        let entries = vec![
            raw("よみ", "b", SymbolKind::Emoticon),
            raw("よみ", "a", SymbolKind::Emoji),
            raw("よみ", "a", SymbolKind::Symbol),
            raw("よみ", "b", SymbolKind::Symbol),
            raw("よみ", "c", SymbolKind::Emoticon),
            raw("あ", "x", SymbolKind::Symbol),
            raw("", "y", SymbolKind::Symbol),
            raw("z", "", SymbolKind::Symbol),
            raw("あ", "x", SymbolKind::Symbol),
            raw("え", "w", SymbolKind::Emoji),
        ];
        let bytes = encode_symbols(&entries);
        let (reading_count, decoded) = decode_all(&bytes);
        assert_eq!(reading_count, 3);
        assert_eq!(
            decoded,
            vec![
                ("あ".to_string(), "x".to_string(), SymbolKind::Symbol),
                ("え".to_string(), "w".to_string(), SymbolKind::Emoji),
                ("よみ".to_string(), "a".to_string(), SymbolKind::Symbol),
                ("よみ".to_string(), "b".to_string(), SymbolKind::Symbol),
                ("よみ".to_string(), "c".to_string(), SymbolKind::Emoticon),
            ]
        );
        let table = SymbolTable::parse(&bytes, 0..bytes.len()).unwrap();
        assert_eq!(table.entry_count(), 5);
        // Missing readings find nothing.
        let mut calls = 0;
        table.for_each(&bytes, "ない", |_, _| calls += 1);
        assert_eq!(calls, 0);
    }

    #[test]
    fn encode_decode_roundtrip() {
        let entries = vec![
            raw("やじるし", "→", SymbolKind::Symbol),
            raw("やじるし", "←", SymbolKind::Symbol),
            raw("えがお", "😀", SymbolKind::Emoji),
            raw("かお", "(^^)", SymbolKind::Emoticon),
        ];
        let bytes = encode_symbols(&entries);
        let (reading_count, decoded) = decode_all(&bytes);
        assert_eq!(reading_count, 3);
        assert_eq!(
            decoded,
            vec![
                ("えがお".to_string(), "😀".to_string(), SymbolKind::Emoji),
                ("かお".to_string(), "(^^)".to_string(), SymbolKind::Emoticon),
                ("やじるし".to_string(), "→".to_string(), SymbolKind::Symbol),
                ("やじるし".to_string(), "←".to_string(), SymbolKind::Symbol),
            ]
        );
    }

    #[test]
    fn empty_section_parses() {
        let bytes = encode_symbols(&[]);
        let table = SymbolTable::parse(&bytes, 0..bytes.len()).unwrap();
        assert_eq!(table.reading_count(), 0);
        assert_eq!(table.entry_count(), 0);
        let mut calls = 0;
        table.for_each(&bytes, "x", |_, _| calls += 1);
        assert_eq!(calls, 0);
    }

    #[test]
    fn rejects_corrupt_sections() {
        let entries = vec![
            raw("あ", "→", SymbolKind::Symbol),
            raw("い", "😀", SymbolKind::Emoji),
        ];
        let good = encode_symbols(&entries);

        // Truncated payload.
        assert!(SymbolTable::parse(&good, 0..good.len() - 1).is_err());

        // Invalid header counts.
        let mut bad = good.clone();
        bad[0..4].copy_from_slice(&1000u32.to_le_bytes());
        assert!(SymbolTable::parse(&bad, 0..bad.len()).is_err());

        let table = SymbolTable::parse(&good, 0..good.len()).unwrap();
        let rc = table.reading_count();
        let ec = table.entry_count();

        // Non-monotonic reading offsets (second slot jumps past the blob, the
        // following slot is smaller).
        let mut bad = good.clone();
        let ro = HEADER_SIZE;
        let first_len =
            u32::from_le_bytes([good[ro + 4], good[ro + 5], good[ro + 6], good[ro + 7]]);
        bad[ro + 4..ro + 8].copy_from_slice(&(first_len + 1).to_le_bytes());
        bad[ro + 8..ro + 12].copy_from_slice(&first_len.to_le_bytes());
        assert!(SymbolTable::parse(&bad, 0..bad.len()).is_err());

        // Offset in the middle of a multi-byte character.
        let mut bad = encode_symbols(&[raw("あ", "x", SymbolKind::Symbol)]);
        // reading_offsets = [0, 1, 3] -- 1 is not a char boundary.
        bad[HEADER_SIZE + 4..HEADER_SIZE + 8].copy_from_slice(&1u32.to_le_bytes());
        assert!(SymbolTable::parse(&bad, 0..bad.len()).is_err());

        // Invalid kind byte.
        let kinds_start = HEADER_SIZE + 8 * (rc + 1) + 4 * (ec + 1);
        let mut bad = good.clone();
        bad[kinds_start] = 3;
        assert!(SymbolTable::parse(&bad, 0..bad.len()).is_err());

        // Invalid UTF-8 in the readings blob.
        let readings_start = kinds_start + ec;
        let mut bad = good.clone();
        bad[readings_start] = 0xFF;
        assert!(SymbolTable::parse(&bad, 0..bad.len()).is_err());

        // Out-of-bounds section range.
        assert!(SymbolTable::parse(&good, 0..good.len() + 1).is_err());
        assert!(SymbolTable::parse(&good, good.len()..0).is_err());
    }
}
