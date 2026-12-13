//! Compact open-addressed lexical stem-bigram table (`LEXB` section).

use std::ops::Range;

use crate::bits::{EliasFanoMeta, encode_elias_fano_stride, read_u32};
use crate::error::{DictError, Result};

use crate::pos::PosClass;

pub const LEX_TAG_IGNORE: u8 = 0;
pub const LEX_TAG_ADJ: u8 = 1;
pub const LEX_TAG_VERB: u8 = 2;
pub const LEX_TAG_ADV: u8 = 3;
pub const LEX_TAG_NOUN: u8 = 4;

/// Maps an IPA POS class + full POS name to a coarse lexical tag.
pub fn lex_pos_tag(pos_class: PosClass, pos_name: &str) -> u8 {
    if pos_class.is_functional() || pos_class == PosClass::Symbol || pos_name.starts_with("BOS/EOS")
    {
        LEX_TAG_IGNORE
    } else if pos_name.starts_with("動詞,自立") {
        LEX_TAG_VERB
    } else if pos_name.starts_with("形容詞,自立") {
        LEX_TAG_ADJ
    } else if pos_name.starts_with("副詞,") {
        LEX_TAG_ADV
    } else {
        LEX_TAG_NOUN
    }
}

/// Returns `true` for CJK ideographs and Japanese kanji iteration/numeral marks.
#[inline]
pub fn is_kanji(c: char) -> bool {
    matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0xF900..=0xFAFF)
        || matches!(c, '々' | '〆' | '〇')
}

/// Extracts the stem used for lexical bigram lookup: leading kanji prefix for
/// verbs and adjectives (when non-empty), or the full surface otherwise.
pub fn lex_stem(tag: u8, surface: &str) -> &str {
    if tag == LEX_TAG_VERB || tag == LEX_TAG_ADJ {
        let mut kanji_end = 0usize;
        for (idx, c) in surface.char_indices() {
            if is_kanji(c) {
                kanji_end = idx + c.len_utf8();
            } else {
                break;
            }
        }
        if kanji_end > 0 {
            return &surface[..kanji_end];
        }
    }
    surface
}

/// FNV-1a over `(tag1, stem1, 0xFF)`, before the SplitMix64 finalizer.
#[inline]
pub fn lex_stem_prefix_hash(tag1: u8, stem1: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let prime = 0x0000_0100_0000_01B3u64;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(prime);
        }
    };
    feed(&[tag1]);
    feed(stem1.as_bytes());
    feed(&[0xFF]);
    h
}

/// Continues [`lex_stem_prefix_hash`] with `(tag2, stem2)` and applies the
/// SplitMix64 finalizer, matching [`lex_pair_hash`] bit for bit.
#[inline]
pub fn lex_pair_hash_from_prefix(prefix_hash: u64, tag2: u8, stem2: &str) -> u64 {
    let mut h = prefix_hash;
    let prime = 0x0000_0100_0000_01B3u64;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(prime);
        }
    };
    feed(&[tag2]);
    feed(stem2.as_bytes());

    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^= h >> 31;
    h
}

/// 64-bit FNV-1a over `(tag1, stem1, 0xFF, tag2, stem2)` with SplitMix64 finalizer.
#[inline]
pub fn lex_pair_hash(tag1: u8, stem1: &str, tag2: u8, stem2: &str) -> u64 {
    lex_pair_hash_from_prefix(lex_stem_prefix_hash(tag1, stem1), tag2, stem2)
}

/// Internal layout of a parsed `LEXB` section.
#[derive(Clone, Copy)]
enum LexLayout {
    /// Legacy `format == 0` open-addressed slot table.
    OpenAddressed { capacity: u32, slots_offset: usize },
    /// Compact `format == 1` CSR bucket table.
    CompactCsr {
        buckets: u32,
        offsets: EliasFanoMeta,
        fps_offset: usize,
        qs_offset: usize,
    },
}

/// Zero-copy lexical bigram table backed by a `LEXB` section.
#[derive(Clone, Copy)]
pub struct LexBigramTable {
    scale: i16,
    count: u32,
    layout: LexLayout,
}

impl std::fmt::Debug for LexBigramTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let layout = match self.layout {
            LexLayout::OpenAddressed {
                capacity,
                slots_offset,
            } => format!("OpenAddressed {{ capacity: {capacity}, slots_offset: {slots_offset} }}"),
            LexLayout::CompactCsr {
                buckets,
                offsets,
                fps_offset,
                qs_offset,
            } => format!(
                "CompactCsr {{ buckets: {buckets}, offsets: {:?}, fps_offset: {fps_offset}, qs_offset: {qs_offset} }}",
                offsets.count
            ),
        };
        f.debug_struct("LexBigramTable")
            .field("scale", &self.scale)
            .field("count", &self.count)
            .field("layout", &layout)
            .finish()
    }
}

impl LexBigramTable {
    pub fn parse(data: &[u8], range: Range<usize>) -> Result<Self> {
        let len = range.len();
        if len < 12 {
            return Err(DictError::Format("lex bigram section too short".into()));
        }
        let s = range.start;
        let scale = i16::from_le_bytes([data[s], data[s + 1]]);
        if scale <= 0 {
            return Err(DictError::Format("invalid lex bigram header".into()));
        }
        let format = u16::from_le_bytes([data[s + 2], data[s + 3]]);
        match format {
            0 => {
                let capacity = read_u32(data, s + 4);
                let count = read_u32(data, s + 8);
                if capacity < 16 || !capacity.is_power_of_two() {
                    return Err(DictError::Format("invalid lex bigram header".into()));
                }
                let expected = (capacity as usize)
                    .checked_mul(6)
                    .and_then(|n| n.checked_add(12));
                if expected != Some(len) {
                    return Err(DictError::Format("lex bigram section size mismatch".into()));
                }
                Ok(Self {
                    scale,
                    count,
                    layout: LexLayout::OpenAddressed {
                        capacity,
                        slots_offset: s + 12,
                    },
                })
            }
            1 => {
                if len < 16 {
                    return Err(DictError::Format("lex bigram section too short".into()));
                }
                let buckets = read_u32(data, s + 4);
                let count = read_u32(data, s + 8);
                let ef_len = read_u32(data, s + 12);
                if buckets < 16 || !buckets.is_power_of_two() || buckets > (1u32 << 24) {
                    return Err(DictError::Format("invalid lex bigram header".into()));
                }
                let ef_start = s + 16;
                let ef_end = ef_start
                    .checked_add(ef_len as usize)
                    .ok_or_else(|| DictError::Format("lex bigram section size overflow".into()))?;
                if ef_end > range.end {
                    return Err(DictError::Format("lex bigram section size mismatch".into()));
                }
                let (offsets, next) = EliasFanoMeta::parse(data, ef_start, ef_end)?;
                if offsets.count != buckets as usize + 1 || next != ef_end {
                    return Err(DictError::Format("invalid lex bigram offsets".into()));
                }
                let fps_bytes = (count as usize)
                    .checked_mul(4)
                    .ok_or_else(|| DictError::Format("lex bigram section size overflow".into()))?;
                let expected = 16usize
                    .checked_add(ef_len as usize)
                    .and_then(|n| n.checked_add(fps_bytes))
                    .and_then(|n| n.checked_add(count as usize));
                if expected != Some(len) {
                    return Err(DictError::Format("lex bigram section size mismatch".into()));
                }
                let qs_offset = ef_end
                    .checked_add(fps_bytes)
                    .ok_or_else(|| DictError::Format("lex bigram section size overflow".into()))?;
                Ok(Self {
                    scale,
                    count,
                    layout: LexLayout::CompactCsr {
                        buckets,
                        offsets,
                        fps_offset: ef_end,
                        qs_offset,
                    },
                })
            }
            _ => Err(DictError::Format("unsupported lex bigram format".into())),
        }
    }

    #[inline]
    pub fn count(&self) -> usize {
        self.count as usize
    }

    #[inline]
    pub fn get(&self, data: &[u8], hash: u64) -> i32 {
        if self.count == 0 {
            return 0;
        }
        match self.layout {
            LexLayout::OpenAddressed {
                capacity,
                slots_offset,
            } => {
                let fp = (hash >> 24) & 0xFF_FFFF_FFFF;
                let fp = if fp == 0 { 1 } else { fp };
                let mask = (capacity - 1) as usize;
                let mut idx = (hash as usize) & mask;
                for _ in 0..capacity {
                    let off = slots_offset + idx * 6;
                    let b = &data[off..off + 6];
                    let slot = u64::from(b[0])
                        | (u64::from(b[1]) << 8)
                        | (u64::from(b[2]) << 16)
                        | (u64::from(b[3]) << 24)
                        | (u64::from(b[4]) << 32)
                        | (u64::from(b[5]) << 40);
                    if slot == 0 {
                        return 0;
                    }
                    if (slot >> 8) == fp {
                        let q = (slot & 0xFF) as u8 as i8;
                        return i32::from(q) * i32::from(self.scale);
                    }
                    idx = (idx + 1) & mask;
                }
                0
            }
            LexLayout::CompactCsr {
                buckets,
                offsets,
                fps_offset,
                qs_offset,
            } => {
                let bucket = (hash as usize) & ((buckets - 1) as usize);
                let (start, end) = offsets.get_pair(data, bucket);
                let fp = (hash >> 24) as u32;
                for idx in (start as usize)..(end as usize) {
                    if read_u32(data, fps_offset + idx * 4) == fp {
                        return i32::from(data[qs_offset + idx] as i8) * i32::from(self.scale);
                    }
                }
                0
            }
        }
    }
}

/// Encodes `(pair_hash, cost_delta)` entries into a `LEXB` section payload.
pub fn encode_lex_bigrams(entries: &[(u64, i32)], scale: i16) -> Vec<u8> {
    let scale = scale.max(1);
    // Keep only non-zero quantized costs. A later non-zero entry for the same hash
    // overwrites an earlier one, matching `BTreeMap::insert`.
    let mut pairs: Vec<(u64, i8)> = Vec::with_capacity(entries.len());
    for &(hash, score) in entries {
        let q = (score as f64 / f64::from(scale))
            .round()
            .clamp(-127.0, 127.0) as i8;
        if q != 0 {
            pairs.push((hash, q));
        }
    }
    // Ordered, so the table (and the dictionary file) is the same on every build.
    // Stable sort keeps original relative order within each equal-hash run.
    pairs.sort_by_key(|&(hash, _)| hash);
    // Drop duplicate hashes in place, keeping the last (non-zero) `q` in each run.
    let mut write = 0usize;
    let mut read = 0usize;
    while read < pairs.len() {
        let mut end = read + 1;
        while end < pairs.len() && pairs[end].0 == pairs[read].0 {
            end += 1;
        }
        pairs[write] = pairs[end - 1];
        write += 1;
        read = end;
    }
    pairs.truncate(write);

    let count = pairs.len();
    let buckets = ((count / 3).max(16)).next_power_of_two().min(1usize << 24);

    // CSR offsets: `offsets[b]` is the first slot of bucket `b`, and
    // `offsets[b + 1]` is the end (exclusive) of that bucket.
    let mut offsets = vec![0u32; buckets + 1];
    for &(hash, _) in &pairs {
        let bucket = (hash as usize) & (buckets - 1);
        offsets[bucket + 1] += 1;
    }
    let mut running = 0u32;
    for item in offsets.iter_mut().skip(1) {
        running += *item;
        *item = running;
    }

    // Entries are already sorted by hash, so filling in input order keeps the
    // encoding deterministic (and sorted within each bucket).
    let mut cursor = offsets.clone();
    let mut fps = vec![0u32; count];
    let mut qs = vec![0u8; count];
    for &(hash, q) in &pairs {
        let bucket = (hash as usize) & (buckets - 1);
        let pos = cursor[bucket] as usize;
        cursor[bucket] += 1;
        fps[pos] = (hash >> 24) as u32;
        qs[pos] = q as u8;
    }

    let ef = encode_elias_fano_stride(&offsets, 6);
    let mut out = Vec::with_capacity(16 + ef.len() + count * 5);
    out.extend_from_slice(&scale.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(buckets as u32).to_le_bytes());
    out.extend_from_slice(&(count as u32).to_le_bytes());
    out.extend_from_slice(&(ef.len() as u32).to_le_bytes());
    out.extend_from_slice(&ef);
    for &fp in &fps {
        out.extend_from_slice(&fp.to_le_bytes());
    }
    out.extend_from_slice(&qs);

    out
}

fn parse_tag(s: &str) -> Result<u8> {
    match s.trim() {
        "N" | "4" => Ok(LEX_TAG_NOUN),
        "V" | "2" => Ok(LEX_TAG_VERB),
        "A" | "1" => Ok(LEX_TAG_ADJ),
        "D" | "3" => Ok(LEX_TAG_ADV),
        other => Err(DictError::Format(format!("invalid lex tag: {other:?}"))),
    }
}

/// Parses a TSV of `tag1\tstem1\ttag2\tstem2\tcost_delta`.
pub fn parse_lex_bigrams_tsv(text: &str) -> Result<Vec<(u64, i32)>> {
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let mut cols = line.split('\t');
        let (Some(c0), Some(c1), Some(c2), Some(c3), Some(c4)) = (
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
        ) else {
            return Err(DictError::Format(format!(
                "lex bigram line {}: expected 5 columns",
                idx + 1
            )));
        };
        let tag1 = parse_tag(c0)?;
        let stem1 = c1.trim();
        let tag2 = parse_tag(c2)?;
        let stem2 = c3.trim();
        let delta: i32 = c4.trim().parse().map_err(|_| {
            DictError::Format(format!("lex bigram line {}: invalid cost_delta", idx + 1))
        })?;
        out.push((lex_pair_hash(tag1, stem1, tag2, stem2), delta));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stemming_and_tags() {
        assert_eq!(
            lex_pos_tag(PosClass::Particle, "助詞,格助詞,一般,*"),
            LEX_TAG_IGNORE
        );
        assert_eq!(
            lex_pos_tag(PosClass::Symbol, "記号,一般,*,*"),
            LEX_TAG_IGNORE
        );
        assert_eq!(
            lex_pos_tag(PosClass::Other, "BOS/EOS,*,*,*"),
            LEX_TAG_IGNORE
        );
        assert_eq!(
            lex_pos_tag(PosClass::Verb, "動詞,自立,*,*,一段,連用形"),
            LEX_TAG_VERB
        );
        assert_eq!(
            lex_pos_tag(
                PosClass::Adjective,
                "形容詞,自立,*,*,形容詞・アウオ段,基本形"
            ),
            LEX_TAG_ADJ
        );
        assert_eq!(
            lex_pos_tag(PosClass::Adverb, "副詞,一般,*,*,*,*"),
            LEX_TAG_ADV
        );
        assert_eq!(
            lex_pos_tag(PosClass::Noun, "名詞,一般,*,*,*,*"),
            LEX_TAG_NOUN
        );

        assert_eq!(lex_stem(LEX_TAG_VERB, "降って"), "降");
        assert_eq!(lex_stem(LEX_TAG_VERB, "する"), "する");
        assert_eq!(lex_stem(LEX_TAG_ADJ, "熱い"), "熱");
        assert_eq!(lex_stem(LEX_TAG_NOUN, "写真"), "写真");
    }

    #[test]
    fn prefix_hash_matches_pair_hash() {
        let cases = [
            (LEX_TAG_NOUN, "", LEX_TAG_VERB, ""),
            (LEX_TAG_IGNORE, "", LEX_TAG_ADV, ""),
            (LEX_TAG_NOUN, "ame", LEX_TAG_VERB, "furu"),
            (LEX_TAG_NOUN, "雨", LEX_TAG_VERB, "降"),
            (LEX_TAG_ADJ, "熱", LEX_TAG_NOUN, "スープ"),
            (
                LEX_TAG_VERB,
                "食べさせられる",
                LEX_TAG_VERB,
                "とても長い後語幹のテスト文字列",
            ),
            (
                LEX_TAG_ADV,
                "abcdefghijklmnopqrstuvwxyz0123456789",
                LEX_TAG_NOUN,
                "あいうえおかきくけこ",
            ),
        ];
        for &(tag1, stem1, tag2, stem2) in &cases {
            let prefix = lex_stem_prefix_hash(tag1, stem1);
            assert_eq!(
                lex_pair_hash_from_prefix(prefix, tag2, stem2),
                lex_pair_hash(tag1, stem1, tag2, stem2),
                "({tag1}, {stem1:?}, {tag2}, {stem2:?})"
            );
        }
    }

    #[test]
    fn encode_decode_roundtrip_and_zero_entry() {
        let empty = encode_lex_bigrams(&[], 16);
        let t_empty = LexBigramTable::parse(&empty, 0..empty.len()).unwrap();
        assert_eq!(t_empty.count(), 0);
        assert_eq!(
            t_empty.get(
                &empty,
                lex_pair_hash(LEX_TAG_NOUN, "雨", LEX_TAG_VERB, "降")
            ),
            0
        );

        let h1 = lex_pair_hash(LEX_TAG_NOUN, "雨", LEX_TAG_VERB, "降");
        let h2 = lex_pair_hash(LEX_TAG_NOUN, "写真", LEX_TAG_VERB, "撮");
        let h3 = lex_pair_hash(LEX_TAG_NOUN, "風邪", LEX_TAG_VERB, "診");
        let bytes = encode_lex_bigrams(&[(h1, -400), (h2, 320), (h3, 4)], 16);
        let table = LexBigramTable::parse(&bytes, 0..bytes.len()).unwrap();
        // h3 quantizes to round(4/16)=0 so it is skipped.
        assert_eq!(table.count(), 2);
        assert_eq!(table.get(&bytes, h1), -25 * 16);
        assert_eq!(table.get(&bytes, h2), 20 * 16);
        assert_eq!(table.get(&bytes, h3), 0);
    }

    #[test]
    fn linear_probing_handles_collisions() {
        // Insert enough entries with adjacent low bits to exercise probing.
        let mut entries = Vec::new();
        for i in 0u64..12 {
            let h = ((i + 1) << 24) | 0x03; // all hash to slot 3 in cap=32, distinct fps
            entries.push((h, -160 - (i as i32) * 16));
        }
        let bytes = encode_lex_bigrams(&entries, 16);
        let table = LexBigramTable::parse(&bytes, 0..bytes.len()).unwrap();
        assert_eq!(table.count(), 12);
        for (h, expected) in entries {
            assert_eq!(table.get(&bytes, h), expected);
        }
        assert_eq!(table.get(&bytes, (99u64 << 24) | 0x03), 0);
    }

    #[test]
    fn parse_tsv_works() {
        let tsv = "# comment\n\nN\t雨\tV\t降\t-480\nA\t熱\tN\tスープ\t-320\n";
        let entries = parse_lex_bigrams_tsv(tsv).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries[0].0,
            lex_pair_hash(LEX_TAG_NOUN, "雨", LEX_TAG_VERB, "降")
        );
        assert_eq!(entries[0].1, -480);
        assert_eq!(
            entries[1].0,
            lex_pair_hash(LEX_TAG_ADJ, "熱", LEX_TAG_NOUN, "スープ")
        );
        assert_eq!(entries[1].1, -320);
    }

    #[test]
    fn duplicate_hashes_keep_last_non_zero_q() {
        let h = lex_pair_hash(LEX_TAG_NOUN, "雨", LEX_TAG_VERB, "降");

        // The last non-zero quantized value wins; a later `q == 0` is skipped.
        let bytes = encode_lex_bigrams(&[(h, 160), (h, -320), (h, 0)], 16);
        let table = LexBigramTable::parse(&bytes, 0..bytes.len()).unwrap();
        assert_eq!(table.count(), 1);
        assert_eq!(table.get(&bytes, h), -320);

        // A skipped `q == 0` must not overwrite an earlier non-zero value.
        let bytes = encode_lex_bigrams(&[(h, 160), (h, 0)], 16);
        let table = LexBigramTable::parse(&bytes, 0..bytes.len()).unwrap();
        assert_eq!(table.count(), 1);
        assert_eq!(table.get(&bytes, h), 160);
    }

    #[test]
    fn large_table_roundtrip() {
        let mut entries = Vec::new();
        for i in 0u64..20_000 {
            // Distinct 40-bit fingerprints, with the low bits spread across the table.
            let hash = ((i + 1) << 24) | (i.wrapping_mul(0x9E37_79B9_7F4A_7C15) & 0xFF_FFFF);
            let score = (i % 255) as i32 - 127;
            entries.push((hash, score));
        }
        let bytes = encode_lex_bigrams(&entries, 1);
        let table = LexBigramTable::parse(&bytes, 0..bytes.len()).unwrap();
        let expected_count = entries.iter().filter(|&&(_, score)| score != 0).count();
        assert_eq!(table.count(), expected_count);
        for &(hash, score) in &entries {
            assert_eq!(table.get(&bytes, hash), score, "hash {hash:#x}");
        }
    }

    #[test]
    fn legacy_format_zero_remains_readable() {
        let h1 = (7u64 << 24) | 3;
        let h2 = (9u64 << 24) | 5;
        let capacity = 16usize;
        let mut bytes = vec![0u8; 12 + capacity * 6];
        bytes[0..2].copy_from_slice(&16i16.to_le_bytes());
        bytes[2..4].copy_from_slice(&0u16.to_le_bytes());
        bytes[4..8].copy_from_slice(&(capacity as u32).to_le_bytes());
        bytes[8..12].copy_from_slice(&2u32.to_le_bytes());

        for (hash, q) in [(h1, -25i8), (h2, 9i8)] {
            let fp = (hash >> 24) & 0xFF_FFFF_FFFF;
            let slot = (fp << 8) | u64::from(q as u8);
            let idx = (hash as usize) & (capacity - 1);
            let off = 12 + idx * 6;
            bytes[off..off + 6].copy_from_slice(&slot.to_le_bytes()[..6]);
        }

        let table = LexBigramTable::parse(&bytes, 0..bytes.len()).unwrap();
        assert_eq!(table.count(), 2);
        assert_eq!(table.get(&bytes, h1), -25 * 16);
        assert_eq!(table.get(&bytes, h2), 9 * 16);
        assert_eq!(table.get(&bytes, (11u64 << 24) | 3), 0);

        // An empty legacy table is also valid.
        let mut empty = bytes[..12].to_vec();
        empty[8..12].copy_from_slice(&0u32.to_le_bytes());
        empty.resize(12 + capacity * 6, 0);
        let table = LexBigramTable::parse(&empty, 0..empty.len()).unwrap();
        assert_eq!(table.count(), 0);
        assert_eq!(table.get(&empty, h1), 0);
    }

    #[test]
    fn compact_csr_is_smaller_and_roundtrips() {
        let mut entries = Vec::new();
        for i in 0u64..20_000 {
            let hash = ((i + 1) << 24) | (i.wrapping_mul(0x9E37_79B9_7F4A_7C15) & 0xFF_FFFF);
            let score = (i % 255) as i32 - 127;
            entries.push((hash, score));
        }
        let bytes = encode_lex_bigrams(&entries, 1);
        let table = LexBigramTable::parse(&bytes, 0..bytes.len()).unwrap();
        let count = table.count();
        assert_eq!(
            count,
            entries.iter().filter(|&&(_, score)| score != 0).count()
        );

        // The legacy open-addressed encoder sizes its slot table at capacity * 6.
        let mut legacy_capacity = 16usize;
        while count * 10 > legacy_capacity * 6 {
            legacy_capacity *= 2;
        }
        let legacy_size = 12 + legacy_capacity * 6;
        assert!(
            bytes.len() < legacy_size,
            "compact format {} bytes is not smaller than legacy {} bytes",
            bytes.len(),
            legacy_size
        );
        assert!(
            bytes.len() < count * 6,
            "compact format {} bytes exceeds 6 bytes/entry for {} entries",
            bytes.len(),
            count
        );

        for &(hash, score) in &entries {
            assert_eq!(table.get(&bytes, hash), score, "hash {hash:#x}");
        }
    }

    #[test]
    fn parse_rejects_corrupt_sections() {
        assert!(LexBigramTable::parse(&[], 0..0).is_err());
        assert!(LexBigramTable::parse(&[0u8; 11], 0..11).is_err());

        // Non-positive scale.
        let mut bad = vec![0u8; 12 + 16 * 6];
        bad[0..2].copy_from_slice(&0i16.to_le_bytes());
        bad[4..8].copy_from_slice(&16u32.to_le_bytes());
        assert!(LexBigramTable::parse(&bad, 0..bad.len()).is_err());

        // Unknown format version.
        let mut bad = vec![0u8; 16];
        bad[0..2].copy_from_slice(&16i16.to_le_bytes());
        bad[2..4].copy_from_slice(&2u16.to_le_bytes());
        assert!(LexBigramTable::parse(&bad, 0..bad.len()).is_err());

        // Legacy format 0 with a size mismatch.
        let mut bad = vec![0u8; 12];
        bad[0..2].copy_from_slice(&16i16.to_le_bytes());
        bad[4..8].copy_from_slice(&16u32.to_le_bytes());
        assert!(LexBigramTable::parse(&bad, 0..bad.len()).is_err());

        // Format 1 with a truncated header.
        let mut bad = vec![0u8; 12];
        bad[0..2].copy_from_slice(&16i16.to_le_bytes());
        bad[2..4].copy_from_slice(&1u16.to_le_bytes());
        assert!(LexBigramTable::parse(&bad, 0..bad.len()).is_err());

        let hash = lex_pair_hash(LEX_TAG_NOUN, "雨", LEX_TAG_VERB, "降");
        let valid = encode_lex_bigrams(&[(hash, 16)], 16);

        // Invalid bucket count (not a power of two).
        let mut bad = valid.clone();
        bad[4..8].copy_from_slice(&17u32.to_le_bytes());
        assert!(LexBigramTable::parse(&bad, 0..bad.len()).is_err());

        // Size mismatch after truncation.
        let short = &valid[..valid.len() - 1];
        assert!(LexBigramTable::parse(short, 0..short.len()).is_err());

        // Size mismatch caused by a wrong `ef_len`.
        let ef_len = read_u32(&valid, 12);
        let mut bad = valid.clone();
        bad[12..16].copy_from_slice(&(ef_len + 1).to_le_bytes());
        assert!(LexBigramTable::parse(&bad, 0..bad.len()).is_err());
    }
}
