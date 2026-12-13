//! Mozc typing-model parser and the optional `TYPO` section.
//!
//! The typing model maps short ASCII key sequences (1..=3 characters) to a
//! typing cost. The binary payload is little-endian:
//!
//! - header: `count` u32 | `default_cost` u16 | `base_cost` u16
//! - `keys`: u32[count], strictly increasing packed keys
//! - `costs`: u16[count]
//!
//! A packed key is `(b0 << 24) | (b1 << 16) | (b2 << 8) | len`, where unused
//! bytes are zero. This keeps keys sortable by their packed integer value and
//! makes every key unique.

use std::collections::HashMap;
use std::ops::Range;

use crate::bits::{read_u16, read_u32};
use crate::error::{DictError, Result};

const HEADER_SIZE: usize = 8;
const BACKOFF_PENALTY: u16 = 300;

/// Number of symbols in the typo typing-model alphabet (BOS, `a`..=`z`, `-`, `'`).
pub const TYPO_ALPHA: usize = 29;
/// Length of the flat `TYPO_ALPHA^3` step-cost table.
pub const TYPO_TABLE_LEN: usize = TYPO_ALPHA * TYPO_ALPHA * TYPO_ALPHA;

/// Maps a typing-model byte to its index in the `TYPO_ALPHA` alphabet.
#[inline]
pub fn typo_sym_index(b: u8) -> Option<usize> {
    match b {
        0 => Some(0),
        b'a'..=b'z' => Some((b - b'a') as usize + 1),
        b'-' => Some(27),
        b'\'' => Some(28),
        _ => None,
    }
}

/// A parsed typing-model entry before it is serialized into the dictionary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawTypingEntry {
    pub key: [u8; 3],
    pub len: u8,
    pub cost: u16,
}

/// A parsed typing model before it is serialized into the dictionary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawTypingModel {
    pub entries: Vec<RawTypingEntry>,
    pub default_cost: u16,
    pub base_cost: u16,
}

#[inline]
fn printable_key_byte(b: u8) -> bool {
    (0x21..=0x7e).contains(&b)
}

/// Packs a 1..=3 byte printable ASCII key into a sortable `u32`.
fn pack_key(key: &[u8]) -> Option<u32> {
    if key.is_empty() || key.len() > 3 {
        return None;
    }
    if !key.iter().copied().all(printable_key_byte) {
        return None;
    }
    let mut packed = key.len() as u32;
    for (i, &b) in key.iter().enumerate() {
        packed |= u32::from(b) << (24 - i * 8);
    }
    Some(packed)
}

#[inline]
fn entry_from_packed(packed: u32, cost: u16) -> RawTypingEntry {
    RawTypingEntry {
        key: [
            (packed >> 24) as u8,
            (packed >> 16) as u8,
            (packed >> 8) as u8,
        ],
        len: (packed & 0xff) as u8,
        cost,
    }
}

#[inline]
fn has_fraction(cost: &str) -> bool {
    cost.bytes().any(|b| matches!(b, b'.' | b'e' | b'E'))
}

#[derive(Debug, Clone, Copy)]
enum Normalization {
    NegativeLog,
    Probability,
    PositiveLog,
    Scaled { max: f64 },
}

fn choose_normalization(values: &[f64], has_fraction: bool) -> Option<Normalization> {
    let mut iter = values.iter().copied();
    let first = iter.next()?;
    let (mut min_v, mut max_v) = (first, first);
    for v in iter {
        min_v = min_v.min(v);
        max_v = max_v.max(v);
    }
    if min_v < 0.0 {
        Some(Normalization::NegativeLog)
    } else if max_v <= 1.0 && has_fraction {
        Some(Normalization::Probability)
    } else if max_v <= 100.0 && has_fraction {
        Some(Normalization::PositiveLog)
    } else {
        Some(Normalization::Scaled { max: max_v })
    }
}

#[inline]
fn convert_cost(normalization: Normalization, value: f64) -> u16 {
    let scaled = match normalization {
        Normalization::NegativeLog => -value * 500.0,
        Normalization::Probability => -value.max(1e-12).ln() * 500.0,
        Normalization::PositiveLog => value * 500.0,
        Normalization::Scaled { max } => {
            if max > 60_000.0 {
                value * (60_000.0 / max)
            } else {
                value.max(0.0)
            }
        }
    };
    scaled.round().clamp(0.0, 60_000.0) as u16
}

fn parse_cost(line: usize, cost: &str) -> Result<f64> {
    // Mozc's qwerty.tsv right-aligns the cost column ("'\t   2458").
    let cost = cost.trim();
    let value: f64 = cost.parse().map_err(|_| DictError::Parse {
        line,
        msg: format!("invalid typing cost: {cost}"),
    })?;
    if !value.is_finite() {
        return Err(DictError::Parse {
            line,
            msg: format!("non-finite typing cost: {cost}"),
        });
    }
    Ok(value)
}

/// Parses Mozc's `qwerty.tsv` typing model.
pub fn parse_typing_tsv(text: &str) -> Result<RawTypingModel> {
    let mut raw_entries: Vec<(u32, f64)> = Vec::new();
    let mut default_raw: Option<f64> = None;
    let mut default_has_fraction = false;
    let mut entries_have_fraction = false;

    for (idx, raw_line) in text.split('\n').enumerate() {
        let line_no = idx + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let mut columns = line.split('\t');
        let (Some(key), Some(cost)) = (columns.next(), columns.next()) else {
            continue;
        };

        if key == "UNDEFINED" || key == "*" {
            default_raw = Some(parse_cost(line_no, cost)?);
            default_has_fraction = has_fraction(cost);
            continue;
        }

        let key_bytes = key.as_bytes();
        if key_bytes.is_empty() || key_bytes.len() > 3 {
            continue;
        }
        if !key_bytes.iter().copied().all(printable_key_byte) {
            continue;
        }
        let mut normalized = [0u8; 3];
        for (i, &b) in key_bytes.iter().enumerate() {
            normalized[i] = b.to_ascii_lowercase();
        }
        let Some(packed) = pack_key(&normalized[..key_bytes.len()]) else {
            continue;
        };

        let value = parse_cost(line_no, cost)?;
        entries_have_fraction |= has_fraction(cost);
        raw_entries.push((packed, value));
    }

    let values: Vec<f64> = raw_entries.iter().map(|&(_, value)| value).collect();
    let normalization = choose_normalization(&values, entries_have_fraction).or_else(|| {
        default_raw.and_then(|value| {
            choose_normalization(std::slice::from_ref(&value), default_has_fraction)
        })
    });

    let mut best: HashMap<u32, u16> = HashMap::with_capacity(raw_entries.len());
    if let Some(normalization) = normalization {
        for (packed, value) in raw_entries {
            let cost = convert_cost(normalization, value);
            best.entry(packed)
                .and_modify(|existing| *existing = (*existing).min(cost))
                .or_insert(cost);
        }
    }

    let mut sorted: Vec<(u32, u16)> = best.into_iter().collect();
    sorted.sort_unstable_by_key(|&(packed, _)| packed);

    let mut costs: Vec<u16> = sorted.iter().map(|&(_, cost)| cost).collect();
    costs.sort_unstable();
    let base_cost = if costs.is_empty() {
        1_500
    } else {
        costs[costs.len() / 4]
    };

    let default_cost = match (default_raw, normalization) {
        (Some(value), Some(normalization)) => convert_cost(normalization, value),
        (Some(_), None) => 5_000,
        (None, _) => costs
            .last()
            .map_or(5_000, |&max| max.saturating_add(1_000).min(60_000)),
    };

    let entries = sorted
        .into_iter()
        .map(|(packed, cost)| entry_from_packed(packed, cost))
        .collect();

    Ok(RawTypingModel {
        entries,
        default_cost,
        base_cost,
    })
}

/// Serializes a typing model into a `TYPO` section payload.
pub fn encode_typing_model(model: &RawTypingModel) -> Vec<u8> {
    let count = model.entries.len();
    let mut out = Vec::with_capacity(HEADER_SIZE + count * 6);
    out.extend_from_slice(&(count as u32).to_le_bytes());
    out.extend_from_slice(&model.default_cost.to_le_bytes());
    out.extend_from_slice(&model.base_cost.to_le_bytes());
    for entry in &model.entries {
        let packed = (u32::from(entry.key[0]) << 24)
            | (u32::from(entry.key[1]) << 16)
            | (u32::from(entry.key[2]) << 8)
            | u32::from(entry.len);
        out.extend_from_slice(&packed.to_le_bytes());
    }
    for entry in &model.entries {
        out.extend_from_slice(&entry.cost.to_le_bytes());
    }
    out
}

fn format_err(msg: impl Into<String>) -> DictError {
    DictError::Format(msg.into())
}

/// Zero-copy view over a `TYPO` section.
#[derive(Debug, Clone, Copy)]
pub struct TypingModel {
    keys_start: usize,
    keys_end: usize,
    costs_start: usize,
    costs_end: usize,
    count: usize,
    default_cost: u16,
    base_cost: u16,
    has_bos_caret: bool,
}

impl TypingModel {
    pub fn parse(data: &[u8], range: Range<usize>) -> Result<Self> {
        if range.start > range.end || range.end > data.len() {
            return Err(format_err("typing section out of bounds"));
        }
        if range.len() < HEADER_SIZE {
            return Err(format_err("typing section too short"));
        }
        let count = read_u32(data, range.start) as usize;
        let expected = count
            .checked_mul(6)
            .and_then(|size| size.checked_add(HEADER_SIZE))
            .ok_or_else(|| format_err("typing section size overflow"))?;
        if expected != range.len() {
            return Err(format_err("typing section size mismatch"));
        }

        let keys_start = range.start + HEADER_SIZE;
        let costs_start = keys_start + count * 4;
        let mut has_bos_caret = false;
        let mut prev: Option<u32> = None;
        for i in 0..count {
            let key = read_u32(data, keys_start + i * 4);
            if let Some(prev) = prev
                && key <= prev
            {
                return Err(format_err("typing keys are not strictly increasing"));
            }
            let len = (key & 0xff) as u8;
            if !(1..=3).contains(&len) {
                return Err(format_err("typing key length out of range"));
            }
            if (key >> 24) as u8 == b'^' {
                has_bos_caret = true;
            }
            prev = Some(key);
        }

        Ok(Self {
            keys_start,
            keys_end: costs_start,
            costs_start,
            costs_end: costs_start + count * 2,
            count,
            default_cost: read_u16(data, range.start + 4),
            base_cost: read_u16(data, range.start + 6),
            has_bos_caret,
        })
    }

    #[inline]
    pub fn entry_count(&self) -> usize {
        self.count
    }

    #[inline]
    pub fn default_cost(&self) -> u16 {
        self.default_cost
    }

    #[inline]
    pub fn base_cost(&self) -> u16 {
        self.base_cost
    }

    #[inline]
    pub fn has_bos_caret(&self) -> bool {
        self.has_bos_caret
    }

    /// Looks up the cost of an exact key sequence.
    pub fn lookup(&self, data: &[u8], key: &[u8]) -> Option<u16> {
        let packed = pack_key(key)?;
        if self.keys_end > data.len() || self.costs_end > data.len() {
            return None;
        }
        let mut lo = 0usize;
        let mut hi = self.count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let stored = read_u32(data, self.keys_start + mid * 4);
            match packed.cmp(&stored) {
                std::cmp::Ordering::Less => hi = mid,
                std::cmp::Ordering::Greater => lo = mid + 1,
                std::cmp::Ordering::Equal => {
                    return Some(read_u16(data, self.costs_start + mid * 2));
                }
            }
        }
        None
    }

    /// Returns the typing cost of `cur` after `prev2 prev1`, backing off from a
    /// trigram to a bigram to a unigram (and finally to `default_cost`).
    pub fn step_cost(&self, data: &[u8], prev2: u8, prev1: u8, cur: u8) -> u16 {
        if prev1 == 0 {
            if self.has_bos_caret
                && let Some(cost) = self.lookup(data, &[b'^', cur])
            {
                return cost;
            }
            if let Some(cost) = self.lookup(data, &[cur]) {
                return cost;
            }
            return self.default_cost;
        }

        if prev2 == 0 {
            if self.has_bos_caret
                && let Some(cost) = self.lookup(data, &[b'^', prev1, cur])
            {
                return cost;
            }
            if let Some(cost) = self.lookup(data, &[prev1, cur]) {
                return cost;
            }
            if let Some(cost) = self.lookup(data, &[cur]) {
                return cost.saturating_add(BACKOFF_PENALTY).min(self.default_cost);
            }
            return self.default_cost;
        }

        if let Some(cost) = self.lookup(data, &[prev2, prev1, cur]) {
            return cost;
        }
        if let Some(cost) = self.lookup(data, &[prev1, cur]) {
            return cost.saturating_add(BACKOFF_PENALTY).min(self.default_cost);
        }
        if let Some(cost) = self.lookup(data, &[cur]) {
            return cost
                .saturating_add(BACKOFF_PENALTY * 2)
                .min(self.default_cost);
        }
        self.default_cost
    }

    /// Builds a flat `29^3` lookup table indexed by
    /// `i2 * (TYPO_ALPHA * TYPO_ALPHA) + i1 * TYPO_ALPHA + ic`
    /// whose values equal `self.step_cost(data, b2, b1, bc)` for every symbol in
    /// `typo_sym_index`.
    pub fn build_ascii_step_table(&self, data: &[u8]) -> Box<[u16; TYPO_TABLE_LEN]> {
        if self.keys_end > data.len() || self.costs_end > data.len() {
            return vec![self.default_cost; TYPO_TABLE_LEN]
                .into_boxed_slice()
                .try_into()
                .unwrap();
        }

        let mut unigram = [None::<u16>; TYPO_ALPHA];
        let mut bos_unigram = [None::<u16>; TYPO_ALPHA];
        let mut bigram = [[None::<u16>; TYPO_ALPHA]; TYPO_ALPHA];
        let mut bos_bigram = [[None::<u16>; TYPO_ALPHA]; TYPO_ALPHA];

        for i in 0..self.count {
            let packed = read_u32(data, self.keys_start + i * 4);
            let cost = read_u16(data, self.costs_start + i * 2);
            let len = (packed & 0xff) as u8;
            let b0 = (packed >> 24) as u8;
            let b1 = (packed >> 16) as u8;
            let b2 = (packed >> 8) as u8;
            match len {
                1 => {
                    if let Some(c) = typo_sym_index(b0)
                        && c > 0
                    {
                        unigram[c] = Some(cost);
                    }
                }
                2 => {
                    if b0 == b'^' {
                        if let Some(c) = typo_sym_index(b1)
                            && c > 0
                        {
                            bos_unigram[c] = Some(cost);
                        }
                    } else if let (Some(p1), Some(c)) = (typo_sym_index(b0), typo_sym_index(b1))
                        && p1 > 0
                        && c > 0
                    {
                        bigram[p1][c] = Some(cost);
                    }
                }
                3 => {
                    if b0 == b'^'
                        && let (Some(p1), Some(c)) = (typo_sym_index(b1), typo_sym_index(b2))
                        && p1 > 0
                        && c > 0
                    {
                        bos_bigram[p1][c] = Some(cost);
                    }
                }
                _ => {}
            }
        }

        let default_cost = self.default_cost;
        let plane = TYPO_ALPHA * TYPO_ALPHA;
        let mut table: Box<[u16; TYPO_TABLE_LEN]> = vec![default_cost; TYPO_TABLE_LEN]
            .into_boxed_slice()
            .try_into()
            .unwrap();
        for (i2, plane_slice) in table.chunks_exact_mut(plane).enumerate() {
            for (i1, row) in plane_slice
                .as_chunks_mut::<TYPO_ALPHA>()
                .0
                .iter_mut()
                .enumerate()
            {
                for (ic, slot) in row.iter_mut().enumerate() {
                    *slot = if ic == 0 {
                        default_cost
                    } else if i1 == 0 {
                        if self.has_bos_caret {
                            bos_unigram[ic]
                        } else {
                            None
                        }
                        .or(unigram[ic])
                        .unwrap_or(default_cost)
                    } else if i2 == 0 {
                        let trigram = if self.has_bos_caret {
                            bos_bigram[i1][ic]
                        } else {
                            None
                        };
                        trigram
                            .or(bigram[i1][ic])
                            .or_else(|| {
                                unigram[ic]
                                    .map(|u| u.saturating_add(BACKOFF_PENALTY).min(default_cost))
                            })
                            .unwrap_or(default_cost)
                    } else {
                        bigram[i1][ic]
                            .map(|b| b.saturating_add(BACKOFF_PENALTY).min(default_cost))
                            .or_else(|| {
                                unigram[ic].map(|u| {
                                    u.saturating_add(BACKOFF_PENALTY * 2).min(default_cost)
                                })
                            })
                            .unwrap_or(default_cost)
                    };
                }
            }
        }

        for i in 0..self.count {
            let packed = read_u32(data, self.keys_start + i * 4);
            if (packed & 0xff) as u8 != 3 {
                continue;
            }
            let b0 = (packed >> 24) as u8;
            if b0 == b'^' {
                continue;
            }
            let b1 = (packed >> 16) as u8;
            let b2 = (packed >> 8) as u8;
            if let (Some(i2), Some(i1), Some(ic)) =
                (typo_sym_index(b0), typo_sym_index(b1), typo_sym_index(b2))
                && i2 > 0
                && i1 > 0
                && ic > 0
            {
                table[i2 * plane + i1 * TYPO_ALPHA + ic] = read_u16(data, self.costs_start + i * 2);
            }
        }

        table
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_model(entries: &[(&str, u16)], default_cost: u16, base_cost: u16) -> RawTypingModel {
        let mut entries: Vec<RawTypingEntry> = entries
            .iter()
            .map(|&(key, cost)| {
                let mut packed = [0u8; 3];
                packed[..key.len()].copy_from_slice(key.as_bytes());
                RawTypingEntry {
                    key: packed,
                    len: key.len() as u8,
                    cost,
                }
            })
            .collect();
        entries.sort_unstable_by_key(|entry| {
            pack_key(&entry.key[..entry.len as usize]).expect("test key")
        });
        RawTypingModel {
            entries,
            default_cost,
            base_cost,
        }
    }

    fn decode(model: &RawTypingModel) -> (Vec<u8>, TypingModel) {
        let bytes = encode_typing_model(model);
        let parsed = TypingModel::parse(&bytes, 0..bytes.len()).unwrap();
        (bytes, parsed)
    }

    #[test]
    fn pack_key_is_unique_and_sortable() {
        assert_eq!(pack_key(b"a"), Some((u32::from(b'a') << 24) | 1));
        assert_eq!(
            pack_key(b"ab"),
            Some((u32::from(b'a') << 24) | (u32::from(b'b') << 16) | 2)
        );
        assert_eq!(pack_key(b""), None);
        assert_eq!(pack_key(b"abcd"), None);
        assert_eq!(pack_key(b"a b"), None);
        assert!(pack_key(b"a").unwrap() < pack_key(b"aa").unwrap());
        assert!(pack_key(b"aa").unwrap() < pack_key(b"ab").unwrap());
        assert!(pack_key(b"ab").unwrap() < pack_key(b"b").unwrap());
    }

    #[test]
    fn parse_negative_log_probabilities() {
        let text = "# comment\n\na\t-0.5\nb\t-1.5\nUNDEFINED\t-2.0\n";
        let model = parse_typing_tsv(text).unwrap();
        let costs: Vec<(u8, u16)> = model
            .entries
            .iter()
            .map(|entry| (entry.key[0], entry.cost))
            .collect();
        assert_eq!(costs, vec![(b'a', 250), (b'b', 750)]);
        assert_eq!(model.default_cost, 1_000);
        assert_eq!(model.base_cost, 250);
    }

    #[test]
    fn parse_positive_log_probability_fractions() {
        let text = "a\t0.5\nb\t1.5\nc\t0.25\n";
        let model = parse_typing_tsv(text).unwrap();
        let costs: Vec<u16> = model.entries.iter().map(|entry| entry.cost).collect();
        assert_eq!(costs, vec![250, 750, 125]);
        assert_eq!(model.default_cost, 1_750);
        assert_eq!(model.base_cost, 125);
    }

    #[test]
    fn parse_right_aligned_costs_like_mozc() {
        let model = parse_typing_tsv("'\t   2458\nka\t    581\n").expect("parse");
        assert_eq!(model.entries.len(), 2);
    }

    #[test]
    fn parse_integer_costs() {
        let text = "a\t1000\nb\t3000\n";
        let model = parse_typing_tsv(text).unwrap();
        let costs: Vec<u16> = model.entries.iter().map(|entry| entry.cost).collect();
        assert_eq!(costs, vec![1_000, 3_000]);
        assert_eq!(model.default_cost, 4_000);
        assert_eq!(model.base_cost, 1_000);
    }

    #[test]
    fn parse_probabilities() {
        let text = "a\t0.5\nb\t0.25\n";
        let model = parse_typing_tsv(text).unwrap();
        let costs: Vec<u16> = model.entries.iter().map(|entry| entry.cost).collect();
        assert_eq!(costs, vec![347, 693]);
        assert_eq!(model.default_cost, 1_693);
    }

    #[test]
    fn parse_scales_large_integer_costs() {
        let text = "a\t120000\nb\t60000\n";
        let model = parse_typing_tsv(text).unwrap();
        let costs: Vec<u16> = model.entries.iter().map(|entry| entry.cost).collect();
        assert_eq!(costs, vec![60_000, 30_000]);
        assert_eq!(model.default_cost, 60_000);
    }

    #[test]
    fn parse_lowercases_keys_and_keeps_bos_caret() {
        let model = parse_typing_tsv("A\t10\n^\t20\nUNDEFINED\t30\n").unwrap();
        assert_eq!(
            model
                .entries
                .iter()
                .map(|entry| (entry.key[0], entry.len, entry.cost))
                .collect::<Vec<_>>(),
            vec![(b'^', 1, 20), (b'a', 1, 10)]
        );
        let (_, parsed) = decode(&model);
        assert!(parsed.has_bos_caret());
        assert_eq!(parsed.lookup(&encode_typing_model(&model), b"a"), Some(10));
    }

    #[test]
    fn parse_deduplicates_keys_keeping_lowest_cost() {
        let model = parse_typing_tsv("a\t10\na\t5\nb\t7\n").unwrap();
        let costs: Vec<(u8, u16)> = model
            .entries
            .iter()
            .map(|entry| (entry.key[0], entry.cost))
            .collect();
        assert_eq!(costs, vec![(b'a', 5), (b'b', 7)]);
    }

    #[test]
    fn parse_skips_invalid_keys_and_rejects_bad_costs() {
        let model = parse_typing_tsv("too-long\t1\na b\t2\n\t3\nx\t4\n").unwrap();
        assert_eq!(model.entries.len(), 1);
        assert_eq!(model.entries[0].key[0], b'x');

        assert!(matches!(
            parse_typing_tsv("a\tnan\n"),
            Err(DictError::Parse { line: 1, .. })
        ));
        assert!(matches!(
            parse_typing_tsv("a\tnope\n"),
            Err(DictError::Parse { line: 1, .. })
        ));
        assert!(parse_typing_tsv("only-one-column\n").is_ok());
    }

    #[test]
    fn empty_model_uses_defaults() {
        let model = parse_typing_tsv("").unwrap();
        assert!(model.entries.is_empty());
        assert_eq!(model.default_cost, 5_000);
        assert_eq!(model.base_cost, 1_500);

        let (_, parsed) = decode(&model);
        assert_eq!(parsed.entry_count(), 0);
        assert!(!parsed.has_bos_caret());
        assert_eq!(parsed.lookup(&encode_typing_model(&model), b"a"), None);
        assert_eq!(
            parsed.step_cost(&encode_typing_model(&model), 0, 0, b'a'),
            5_000
        );
    }

    #[test]
    fn encode_decode_roundtrip() {
        let model = raw_model(
            &[("a", 10), ("ab", 20), ("abc", 30), ("^", 40), ("^a", 50)],
            5_000,
            1_500,
        );
        let (bytes, parsed) = decode(&model);
        assert_eq!(parsed.entry_count(), model.entries.len());
        assert_eq!(parsed.default_cost(), model.default_cost);
        assert_eq!(parsed.base_cost(), model.base_cost);
        assert!(parsed.has_bos_caret());
        for entry in &model.entries {
            let key = &entry.key[..entry.len as usize];
            assert_eq!(parsed.lookup(&bytes, key), Some(entry.cost), "{key:?}");
        }
        assert_eq!(parsed.lookup(&bytes, b"zz"), None);
    }

    #[test]
    fn step_cost_backs_off_trigram_bigram_unigram() {
        let model = raw_model(
            &[
                ("^bc", 50),
                ("^c", 70),
                ("abc", 100),
                ("bc", 200),
                ("bd", 400),
                ("c", 300),
            ],
            1_000,
            100,
        );
        let (bytes, parsed) = decode(&model);
        assert_eq!(parsed.step_cost(&bytes, b'a', b'b', b'c'), 100);
        assert_eq!(parsed.step_cost(&bytes, b'x', b'b', b'c'), 500);
        assert_eq!(parsed.step_cost(&bytes, b'x', b'y', b'c'), 900);
        assert_eq!(parsed.step_cost(&bytes, b'x', b'y', b'z'), 1_000);
        assert_eq!(parsed.step_cost(&bytes, 0, b'b', b'c'), 50);
        assert_eq!(parsed.step_cost(&bytes, 0, b'b', b'd'), 400);
        assert_eq!(parsed.step_cost(&bytes, 0, b'q', b'c'), 600);
        assert_eq!(parsed.step_cost(&bytes, 0, 0, b'c'), 70);
    }

    #[test]
    fn step_cost_without_bos_caret_and_clamped_backoff() {
        let model = raw_model(&[("bc", 900), ("c", 900)], 1_000, 100);
        let (bytes, parsed) = decode(&model);
        assert!(!parsed.has_bos_caret());
        assert_eq!(parsed.step_cost(&bytes, b'x', b'b', b'c'), 1_000);
        assert_eq!(parsed.step_cost(&bytes, b'x', b'y', b'c'), 1_000);
        assert_eq!(parsed.step_cost(&bytes, 0, b'b', b'c'), 900);
        assert_eq!(parsed.step_cost(&bytes, 0, 0, b'c'), 900);
    }

    #[test]
    fn rejects_corrupt_sections() {
        let model = raw_model(&[("a", 10), ("b", 20)], 5_000, 1_500);
        let good = encode_typing_model(&model);
        assert!(TypingModel::parse(&good, 0..good.len()).is_ok());
        assert!(TypingModel::parse(&good, 0..good.len() - 1).is_err());
        assert!(TypingModel::parse(&good, 0..good.len() + 1).is_err());
        assert!(TypingModel::parse(&good, good.len()..0).is_err());
        assert!(TypingModel::parse(&good, 0..HEADER_SIZE - 1).is_err());

        let mut bad = good.clone();
        bad[0..4].copy_from_slice(&3u32.to_le_bytes());
        assert!(TypingModel::parse(&bad, 0..bad.len()).is_err());

        let mut bad = good.clone();
        bad[HEADER_SIZE] = 0;
        assert!(TypingModel::parse(&bad, 0..bad.len()).is_err());

        let mut bad = good.clone();
        bad[HEADER_SIZE] = 4;
        assert!(TypingModel::parse(&bad, 0..bad.len()).is_err());

        let mut bad = good;
        let second = u32::from_le_bytes([
            bad[HEADER_SIZE + 4],
            bad[HEADER_SIZE + 5],
            bad[HEADER_SIZE + 6],
            bad[HEADER_SIZE + 7],
        ]);
        bad[HEADER_SIZE..HEADER_SIZE + 4].copy_from_slice(&second.to_le_bytes());
        assert!(TypingModel::parse(&bad, 0..bad.len()).is_err());
    }

    fn typo_symbol(index: usize) -> u8 {
        match index {
            0 => 0,
            1..=26 => b'a' + (index as u8 - 1),
            27 => b'-',
            28 => b'\'',
            _ => unreachable!(),
        }
    }

    fn assert_step_table_matches(entries: &[(&str, u16)], default_cost: u16) {
        let model = raw_model(entries, default_cost, 100);
        let (bytes, parsed) = decode(&model);
        let table = parsed.build_ascii_step_table(&bytes);
        assert_eq!(table.len(), TYPO_TABLE_LEN);
        for i2 in 0..TYPO_ALPHA {
            for i1 in 0..TYPO_ALPHA {
                for ic in 0..TYPO_ALPHA {
                    let idx = i2 * (TYPO_ALPHA * TYPO_ALPHA) + i1 * TYPO_ALPHA + ic;
                    let b2 = typo_symbol(i2);
                    let b1 = typo_symbol(i1);
                    let bc = typo_symbol(ic);
                    assert_eq!(
                        table[idx],
                        parsed.step_cost(&bytes, b2, b1, bc),
                        "i2={i2} i1={i1} ic={ic}"
                    );
                }
            }
        }
    }

    #[test]
    fn step_table_matches_step_cost_for_all_symbols() {
        let with_bos = [
            ("a", 10),
            ("b", 20),
            ("c", 30),
            ("-", 40),
            ("'", 50),
            ("z", 400),
            ("ab", 100),
            ("bc", 110),
            ("-c", 120),
            ("'a", 130),
            ("yz", 450),
            ("^a", 200),
            ("^b", 210),
            ("abc", 300),
            ("^ab", 400),
            ("-ab", 500),
            ("'ab", 510),
            ("xyz", 700),
        ];
        let with_bos_model = raw_model(&with_bos, 500, 100);
        let (_, with_bos_parsed) = decode(&with_bos_model);
        assert!(with_bos_parsed.has_bos_caret());
        assert_step_table_matches(&with_bos, 500);

        let without_bos = [
            ("a", 10),
            ("b", 20),
            ("c", 30),
            ("-", 40),
            ("'", 50),
            ("z", 400),
            ("ab", 100),
            ("bc", 110),
            ("-c", 120),
            ("'a", 130),
            ("yz", 450),
            ("abc", 300),
            ("-ab", 500),
            ("'ab", 510),
            ("xyz", 700),
        ];
        let without_bos_model = raw_model(&without_bos, 500, 100);
        let (_, without_bos_parsed) = decode(&without_bos_model);
        assert!(!without_bos_parsed.has_bos_caret());
        assert_step_table_matches(&without_bos, 500);
    }
}
