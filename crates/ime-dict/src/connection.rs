//! Compressed connection matrix (`CONN` section).
//!
//! Exploits four properties of Mozc's connection matrix:
//! 1. Each row is ~88% a single default cost (its mode).
//! 2. Columns with similar sparsity patterns cluster into 64-column blocks so >60% of
//!    64-bit bitmap words are all-zero and skipped via a per-row summary mask.
//! 3. Exception deltas `cost.wrapping_sub(default)` take only 8,047 distinct values in
//!    Mozc OSS, sorted by frequency in `delta_table`.
//! 4. In per-word packed mode (`mode == 0`), each nonzero 64-column word's 16-bit
//!    metadata stores `(tag: 3 bits, payload: 13 bits)`:
//!    - `tag == 0`: every exception in this 64-column word shares one delta code, stored
//!      directly inline in `payload` (zero bytes in `values`, zero value load).
//!    - `tag == 1..=7`: `payload` is the byte offset from `row_val_start[r]` and the word's
//!      exceptions are bit-packed at `bits_lut[tag - 1]` bits each (e.g. 4, 6, 8, 10, 11, 12, 13).
//!
//!    Matrices whose per-row value payload exceeds 8,191 bytes automatically fall back to
//!    fixed-width `mode == 1`.
//!
//! Layout (all integers little-endian):
//! - header (32 bytes):
//!   - `u32 n`: matrix dimension (`n <= 65535`)
//!   - `u32 nz_count`: number of nonzero 64-bit bitmap words
//!   - `u32 val_bytes_len`: length of `values` byte array (including 4-byte trailing zero pad)
//!   - `u32 delta_count`: number of entries in `delta_table`
//!   - `u8 mode`: `0` = per-word variable bit-width, `1` = fixed-width `code_bits`
//!   - `u8 code_bits`: fixed bit width when `mode == 1`, or max bit width (`bits_lut[6]`) when `mode == 0`
//!   - `u8 flags`: bit 0 = `1` iff every cell in the matrix is `>= 0`
//!   - `u8[7] bits_lut`: bit widths for `tag = 1..=7` when `mode == 0`
//!   - `u8[6] reserved`
//! - `u16 col_perm[n]`
//! - `u16 defaults[n]`
//! - `u16 delta_table[delta_count]`
//! - `u64 summary[n * sw]`
//! - `u32 row_nz_start[n + 1]`
//! - `u32 row_val_start[n + 1]`: byte offset into `values` (`mode == 0`) or exception index (`mode == 1`)
//! - `[u8; 10] nz_entries[nz_count]`: `(u64 word, u16 meta_or_rank)`
//! - `u8 values[val_bytes_len]`

use std::collections::HashMap;
use std::ops::Range;

use crate::bits::{read_u16, read_u32, read_u64};
use crate::error::{DictError, Result};
use crate::mozc::ConnectionMatrix;

const HEADER_BYTES: usize = 32;
const VAL_PAD: usize = 4;
const MODE_PER_WORD: u8 = 0;
const MODE_FIXED: u8 = 1;
const FLAG_NON_NEGATIVE: u8 = 1;
const MAX_INLINE_CODE: u32 = 0x1FFF;
const MAX_ROW_BYTE_OFF: usize = 0x1FFF;

const FAST_BITS_LUT: [u8; 7] = [4, 6, 8, 10, 11, 12, 13];
const FAST_BITS_TABLE: [u8; 8] = [0, 4, 6, 8, 10, 11, 12, 13];
const FAST_MASK_TABLE: [u32; 8] = [0, 0xF, 0x3F, 0xFF, 0x3FF, 0x7FF, 0xFFF, 0x1FFF];

fn format_err(msg: impl Into<String>) -> DictError {
    DictError::Format(msg.into())
}

fn most_frequent_cost(row: &[i16]) -> i16 {
    if row.is_empty() {
        return 0;
    }
    let mut sorted = row.to_vec();
    sorted.sort_unstable();
    let mut best_val = sorted[0];
    let mut best_count = 0usize;
    let mut i = 0;
    while i < sorted.len() {
        let val = sorted[i];
        let mut j = i + 1;
        while j < sorted.len() && sorted[j] == val {
            j += 1;
        }
        let count = j - i;
        if count > best_count {
            best_count = count;
            best_val = val;
        }
        i = j;
    }
    best_val
}

fn bits_for_count(count: usize) -> u8 {
    if count <= 1 {
        0
    } else {
        (32 - ((count - 1) as u32).leading_zeros()) as u8
    }
}

fn choose_bits_lut(max_bits: u8) -> [u8; 7] {
    if max_bits <= 13 {
        FAST_BITS_LUT
    } else {
        [4, 6, 8, 10, 12, 14, max_bits.min(16)]
    }
}

fn pack_word_codes(out: &mut Vec<u8>, codes: &[u32], bits: u8) {
    let byte_len = (codes.len() * bits as usize).div_ceil(8);
    let base = out.len();
    out.resize(base + byte_len, 0);
    if bits == 0 {
        return;
    }
    let b = bits as usize;
    for (i, &c) in codes.iter().enumerate() {
        let bit_pos = i * b;
        let byte_pos = base + (bit_pos >> 3);
        let bit_off = (bit_pos & 7) as u32;
        let shifted = u64::from(c) << bit_off;
        let le = shifted.to_le_bytes();
        let write_len = (bit_off + u32::from(bits)).div_ceil(8) as usize;
        for j in 0..write_len {
            if byte_pos + j < out.len() {
                out[byte_pos + j] |= le[j];
            }
        }
    }
}

/// Computes a column permutation `col_perm[old_c] = new_c` using sparsest-first
/// greedy 64-column block clustering to maximize all-zero 64-bit bitmap words.
fn build_column_permutation(
    n: usize,
    row_words: usize,
    col_rows: &[Vec<u64>],
    col_cnt: &[u32],
) -> Vec<u16> {
    let mut pool: Vec<usize> = (0..n).filter(|&c| col_cnt[c] > 0).collect();
    pool.sort_unstable_by_key(|&c| (col_cnt[c], c));
    let zero_cols: Vec<usize> = (0..n).filter(|&c| col_cnt[c] == 0).collect();

    let mut order = Vec::with_capacity(n);
    let mut union = vec![0u64; row_words];
    let mut used = vec![false; pool.len()];
    let mut remaining = pool.len();
    let mut next_seed_pos = 0usize;

    while remaining > 0 {
        while used[next_seed_pos] {
            next_seed_pos += 1;
        }
        used[next_seed_pos] = true;
        remaining -= 1;
        let seed = pool[next_seed_pos];
        order.push(seed);
        union.copy_from_slice(&col_rows[seed]);

        let take = remaining.min(63);
        for _ in 0..take {
            let mut best_pos = usize::MAX;
            let mut best_added = u32::MAX;
            let mut best_overlap = 0u32;
            for (pos, &c) in pool.iter().enumerate() {
                if used[pos] {
                    continue;
                }
                let mut added = 0u32;
                let cr = &col_rows[c];
                for wi in 0..row_words {
                    added += (cr[wi] & !union[wi]).count_ones();
                    if added > best_added {
                        break;
                    }
                }
                let overlap = col_cnt[c].saturating_sub(added);
                if added < best_added || (added == best_added && overlap > best_overlap) {
                    best_added = added;
                    best_overlap = overlap;
                    best_pos = pos;
                    if added == 0 {
                        break;
                    }
                }
            }
            used[best_pos] = true;
            remaining -= 1;
            let c = pool[best_pos];
            order.push(c);
            let cr = &col_rows[c];
            for wi in 0..row_words {
                union[wi] |= cr[wi];
            }
        }
    }
    order.extend(zero_cols);

    let mut col_perm = vec![0u16; n];
    for (new_c, &old_c) in order.iter().enumerate() {
        col_perm[old_c] = new_c as u16;
    }
    col_perm
}

/// Serializes a matrix into the CONN section payload.
pub fn encode(matrix: &ConnectionMatrix) -> Vec<u8> {
    let n = matrix.size;
    assert!(
        n <= u16::MAX as usize,
        "connection matrix size {n} exceeds u16::MAX"
    );
    assert_eq!(
        matrix.costs.len(),
        n * n,
        "connection matrix costs length mismatch"
    );

    let w = n.div_ceil(64);
    let sw = w.div_ceil(64);
    let row_words = n.div_ceil(64);
    let non_negative = matrix.costs.iter().all(|&c| c >= 0);

    let mut defaults: Vec<i16> = Vec::with_capacity(n);
    let mut col_rows: Vec<Vec<u64>> = vec![vec![0u64; row_words]; n];
    let mut col_cnt: Vec<u32> = vec![0u32; n];
    let mut delta_freq: HashMap<u16, u64> = HashMap::new();

    for r in 0..n {
        let row = &matrix.costs[r * n..(r + 1) * n];
        let def = most_frequent_cost(row);
        defaults.push(def);
        let rw = r >> 6;
        let rb = 1u64 << (r & 63);
        for (c, &cost) in row.iter().enumerate() {
            if cost != def {
                col_rows[c][rw] |= rb;
                col_cnt[c] += 1;
                let delta = (cost as u16).wrapping_sub(def as u16);
                *delta_freq.entry(delta).or_default() += 1;
            }
        }
    }

    let mut deltas: Vec<(u16, u64)> = delta_freq.into_iter().collect();
    deltas.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut delta_table: Vec<u16> = deltas.iter().map(|&(d, _)| d).collect();
    let delta_code: HashMap<u16, u32> = delta_table
        .iter()
        .enumerate()
        .map(|(i, &d)| (d, i as u32))
        .collect();
    let max_bits = bits_for_count(delta_table.len());
    let bits_lut = choose_bits_lut(max_bits);

    let col_perm = build_column_permutation(n, row_words, &col_rows, &col_cnt);
    let mut inv_perm = vec![0usize; n];
    for (old_c, &new_c) in col_perm.iter().enumerate() {
        inv_perm[new_c as usize] = old_c;
    }

    // Try per-word variable bit-width mode first.
    let mut summary = vec![0u64; n * sw];
    let mut row_nz_start = Vec::with_capacity(n + 1);
    let mut row_val_start = Vec::with_capacity(n + 1);
    let mut nz_words: Vec<u64> = Vec::new();
    let mut nz_meta: Vec<u16> = Vec::new();
    let mut val_bytes: Vec<u8> = Vec::new();
    let mut word_codes: Vec<u32> = Vec::with_capacity(64);
    let mut per_word_fits = true;

    for r in 0..n {
        let row = &matrix.costs[r * n..(r + 1) * n];
        let def = defaults[r];
        row_nz_start.push(nz_words.len() as u32);
        let row_byte_start = val_bytes.len();
        row_val_start.push(row_byte_start as u32);

        for k in 0..w {
            let col_start = k * 64;
            let col_end = (col_start + 64).min(n);
            let mut word = 0u64;
            word_codes.clear();
            for (b, &old_c) in inv_perm[col_start..col_end].iter().enumerate() {
                if row[old_c] != def {
                    word |= 1u64 << b;
                    let delta = (row[old_c] as u16).wrapping_sub(def as u16);
                    word_codes.push(delta_code[&delta]);
                }
            }
            if word == 0 {
                continue;
            }
            summary[r * sw + (k >> 6)] |= 1u64 << (k & 63);
            nz_words.push(word);

            let first_c = word_codes[0];
            let all_same = first_c <= MAX_INLINE_CODE && word_codes.iter().all(|&c| c == first_c);
            if all_same {
                nz_meta.push(first_c as u16);
            } else {
                let rel_byte_off = val_bytes.len() - row_byte_start;
                if rel_byte_off > MAX_ROW_BYTE_OFF {
                    per_word_fits = false;
                    break;
                }
                let max_c = word_codes.iter().copied().max().unwrap_or(0);
                let need = if max_c == 0 {
                    0u8
                } else {
                    (32 - max_c.leading_zeros()) as u8
                };
                let mut tag = 7usize;
                for (ti, &b) in bits_lut.iter().enumerate() {
                    if b >= need {
                        tag = ti + 1;
                        break;
                    }
                }
                let wb = bits_lut[tag - 1];
                nz_meta.push(((tag as u16) << 13) | (rel_byte_off as u16));
                pack_word_codes(&mut val_bytes, &word_codes, wb);
            }
        }
        if !per_word_fits {
            break;
        }
    }

    let (mode, code_bits) = if per_word_fits {
        if bits_lut == FAST_BITS_LUT && delta_table.len() > 4096 && delta_table.len() < 8192 {
            delta_table.resize(8192, 0);
        }
        row_nz_start.push(nz_words.len() as u32);
        row_val_start.push(val_bytes.len() as u32);
        val_bytes.resize(val_bytes.len() + VAL_PAD, 0);
        (MODE_PER_WORD, bits_lut[6])
    } else {
        // Fallback: fixed-width `max_bits` per exception.
        summary.fill(0);
        row_nz_start.clear();
        row_val_start.clear();
        nz_words.clear();
        nz_meta.clear();
        let mut raw_codes: Vec<u32> = Vec::new();
        for r in 0..n {
            let row = &matrix.costs[r * n..(r + 1) * n];
            let def = defaults[r];
            row_nz_start.push(nz_words.len() as u32);
            let row_v_start = raw_codes.len();
            row_val_start.push(row_v_start as u32);
            for k in 0..w {
                let col_start = k * 64;
                let col_end = (col_start + 64).min(n);
                let mut word = 0u64;
                for (b, &old_c) in inv_perm[col_start..col_end].iter().enumerate() {
                    if row[old_c] != def {
                        word |= 1u64 << b;
                    }
                }
                if word == 0 {
                    continue;
                }
                summary[r * sw + (k >> 6)] |= 1u64 << (k & 63);
                nz_meta.push((raw_codes.len() - row_v_start) as u16);
                nz_words.push(word);
                let mut tmp = word;
                while tmp != 0 {
                    let b = tmp.trailing_zeros() as usize;
                    tmp &= tmp - 1;
                    let old_c = inv_perm[col_start + b];
                    let delta = (row[old_c] as u16).wrapping_sub(def as u16);
                    raw_codes.push(delta_code[&delta]);
                }
            }
        }
        row_nz_start.push(nz_words.len() as u32);
        row_val_start.push(raw_codes.len() as u32);
        val_bytes.clear();
        pack_word_codes(&mut val_bytes, &raw_codes, max_bits);
        val_bytes.resize(val_bytes.len() + VAL_PAD, 0);
        (MODE_FIXED, max_bits)
    };

    let flags = if non_negative { FLAG_NON_NEGATIVE } else { 0 };
    let total_bytes = HEADER_BYTES
        + n * 2
        + n * 2
        + delta_table.len() * 2
        + summary.len() * 8
        + (n + 1) * 4
        + (n + 1) * 4
        + nz_words.len() * 10
        + val_bytes.len();
    let mut out = Vec::with_capacity(total_bytes);
    out.extend_from_slice(&(n as u32).to_le_bytes());
    out.extend_from_slice(&(nz_words.len() as u32).to_le_bytes());
    out.extend_from_slice(&(val_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&(delta_table.len() as u32).to_le_bytes());
    out.extend_from_slice(&[mode, code_bits, flags]);
    out.extend_from_slice(&bits_lut);
    out.extend_from_slice(&[0u8; 6]);
    for &p in &col_perm {
        out.extend_from_slice(&p.to_le_bytes());
    }
    for &d in &defaults {
        out.extend_from_slice(&(d as u16).to_le_bytes());
    }
    for &d in &delta_table {
        out.extend_from_slice(&d.to_le_bytes());
    }
    for &s in &summary {
        out.extend_from_slice(&s.to_le_bytes());
    }
    for &s in &row_nz_start {
        out.extend_from_slice(&s.to_le_bytes());
    }
    for &s in &row_val_start {
        out.extend_from_slice(&s.to_le_bytes());
    }
    for (&word, &meta) in nz_words.iter().zip(&nz_meta) {
        out.extend_from_slice(&word.to_le_bytes());
        out.extend_from_slice(&meta.to_le_bytes());
    }
    out.extend_from_slice(&val_bytes);
    out
}

/// Validated view over an encoded CONN section (offsets into dictionary bytes).
#[derive(Debug, Clone)]
pub struct ConnectionView {
    size: usize,
    summary_words_per_row: usize,
    val_bytes_len: usize,
    delta_count: usize,
    mode: u8,
    code_bits: u32,
    code_mask: u32,
    bits_table: [u8; 8],
    mask_table: [u32; 8],
    is_fast_lut: bool,
    non_negative: bool,
    col_perm_off: usize,
    defaults_off: usize,
    delta_table_off: usize,
    summary_off: usize,
    row_nz_start_off: usize,
    row_val_start_off: usize,
    nz_entries_off: usize,
    values_off: usize,
    end: usize,
}

/// Lightweight row view specialized for per-word packed single-summary matrices (Mozc OSS).
#[derive(Clone, Copy)]
pub struct ConnectionRowFast<'a> {
    default_cost: i32,
    summary0: u64,
    nz_entries: &'a [[u8; 10]],
    delta_table: &'a [[u8; 2]],
    values: &'a [u8],
    row_byte_start: usize,
}

impl<'a> ConnectionRowFast<'a> {
    #[inline(always)]
    pub fn cost_permuted(&self, nc: usize) -> i32 {
        let wk = nc >> 6;
        let bit_mask = 1u64 << wk;
        if (self.summary0 & bit_mask) == 0 {
            return self.default_cost;
        }
        let nz_local = (self.summary0 & (bit_mask - 1)).count_ones() as usize;
        let Some(entry) = self.nz_entries.get(nz_local) else {
            return self.default_cost;
        };
        let word = u64::from_le_bytes([
            entry[0], entry[1], entry[2], entry[3], entry[4], entry[5], entry[6], entry[7],
        ]);
        let col_mask = 1u64 << (nc & 63);
        if (word & col_mask) == 0 {
            return self.default_cost;
        }
        let meta = u16::from_le_bytes([entry[8], entry[9]]) as usize;
        let tag = meta >> 13;
        let payload = meta & 0x1FFF;
        let code = if tag == 0 {
            payload
        } else {
            let before = (word & (col_mask - 1)).count_ones() as usize;
            let bits = FAST_BITS_TABLE[tag] as usize;
            let mask = FAST_MASK_TABLE[tag];
            let bit_pos = before * bits;
            let byte_idx = self.row_byte_start + payload + (bit_pos >> 3);
            let Some(chunk) = self.values.get(byte_idx..byte_idx + 4) else {
                return self.default_cost;
            };
            let w32 = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            ((w32 >> (bit_pos & 7)) & mask) as usize
        };
        let delta = u16::from_le_bytes(self.delta_table[code]);
        (self.default_cost as u16).wrapping_add(delta) as i16 as i32
    }
}

/// Pre-sliced per-row arrays for the fast (single-summary, per-word) layout.
#[derive(Clone, Copy)]
pub struct ConnectionFastSlices<'a> {
    defaults: &'a [[u8; 2]],
    summary: &'a [[u8; 8]],
    row_nz_start: &'a [[u8; 4]],
    row_val_start: &'a [[u8; 4]],
    nz_entries: &'a [[u8; 10]],
    delta_table: &'a [[u8; 2]],
    values: &'a [u8],
}

impl<'a> ConnectionFastSlices<'a> {
    #[inline(always)]
    pub fn cost_permuted(&self, rid: u16, nc: usize) -> i32 {
        let r = rid as usize;
        if r >= self.defaults.len() || nc >= self.defaults.len() {
            return i16::MAX as i32;
        }
        let def = u16::from_le_bytes(self.defaults[r]);
        let s0 = u64::from_le_bytes(self.summary[r]);
        let bit_mask = 1u64 << (nc >> 6);
        if (s0 & bit_mask) == 0 {
            return def as i16 as i32;
        }
        let nz_idx = u32::from_le_bytes(self.row_nz_start[r]) as usize
            + (s0 & (bit_mask - 1)).count_ones() as usize;
        let entry = &self.nz_entries[nz_idx];
        let word = u64::from_le_bytes([
            entry[0], entry[1], entry[2], entry[3], entry[4], entry[5], entry[6], entry[7],
        ]);
        let col_mask = 1u64 << (nc & 63);
        if (word & col_mask) == 0 {
            return def as i16 as i32;
        }
        let meta = u16::from_le_bytes([entry[8], entry[9]]) as usize;
        let tag = meta >> 13;
        let payload = meta & 0x1FFF;
        let code = if tag == 0 {
            payload
        } else {
            let before = (word & (col_mask - 1)).count_ones() as usize;
            let bits = FAST_BITS_TABLE[tag] as usize;
            let mask = FAST_MASK_TABLE[tag];
            let row_byte_start = u32::from_le_bytes(self.row_val_start[r]) as usize;
            let bit_pos = before * bits;
            let rel = row_byte_start + payload + (bit_pos >> 3);
            let Some(chunk) = self.values.get(rel..rel + 4) else {
                return def as i16 as i32;
            };
            let w32 = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            ((w32 >> (bit_pos & 7)) & mask) as usize
        };
        let delta = u16::from_le_bytes(self.delta_table[code]);
        def.wrapping_add(delta) as i16 as i32
    }
}

/// Pre-decoded per-row handle for general matrices.
#[derive(Clone, Copy)]
pub struct ConnectionRow<'a> {
    default_cost: i32,
    summary0: u64,
    summary_rest: &'a [[u8; 8]],
    nz_entries: &'a [[u8; 10]],
    delta_table: &'a [[u8; 2]],
    values: &'a [u8],
    col_perm: &'a [[u8; 2]],
    row_val_start: usize,
    mode: u8,
    code_bits: u32,
    code_mask: u32,
    bits_table: [u8; 8],
    mask_table: [u32; 8],
}

impl<'a> ConnectionRow<'a> {
    #[inline(always)]
    pub fn cost(&self, lid: u16) -> i32 {
        let Some(&p) = self.col_perm.get(lid as usize) else {
            return i16::MAX as i32;
        };
        self.cost_permuted(u16::from_le_bytes(p) as usize)
    }

    #[inline(always)]
    fn decode_word(&self, entry: &[u8; 10], word: u64, col_mask: u64) -> i32 {
        let meta = u16::from_le_bytes([entry[8], entry[9]]) as usize;
        let code = if self.mode == MODE_PER_WORD {
            let tag = meta >> 13;
            let payload = meta & 0x1FFF;
            if tag == 0 {
                payload
            } else {
                let before = (word & (col_mask - 1)).count_ones() as usize;
                let bits = self.bits_table[tag] as usize;
                let mask = self.mask_table[tag];
                let bit_pos = before * bits;
                let byte_idx = self.row_val_start + payload + (bit_pos >> 3);
                if byte_idx + 4 > self.values.len() {
                    return self.default_cost;
                }
                ((read_u32(self.values, byte_idx) >> (bit_pos & 7)) & mask) as usize
            }
        } else {
            let before = (word & (col_mask - 1)).count_ones() as usize;
            let bit_pos = (self.row_val_start + meta + before) * self.code_bits as usize;
            let byte_idx = bit_pos >> 3;
            if byte_idx + 4 > self.values.len() {
                return self.default_cost;
            }
            ((read_u32(self.values, byte_idx) >> (bit_pos & 7)) & self.code_mask) as usize
        };
        let delta = self
            .delta_table
            .get(code)
            .copied()
            .map(u16::from_le_bytes)
            .unwrap_or(0);
        (self.default_cost as u16).wrapping_add(delta) as i16 as i32
    }

    #[inline(always)]
    pub fn cost_permuted(&self, nc: usize) -> i32 {
        let wk = nc >> 6;
        let nz_local = if self.summary_rest.is_empty() {
            let bit_mask = 1u64 << wk;
            if (self.summary0 & bit_mask) == 0 {
                return self.default_cost;
            }
            (self.summary0 & (bit_mask - 1)).count_ones() as usize
        } else {
            let sk = wk >> 6;
            let sb = wk & 63;
            let s_word = if sk == 0 {
                self.summary0
            } else {
                u64::from_le_bytes(self.summary_rest[sk - 1])
            };
            let bit_mask = 1u64 << sb;
            if (s_word & bit_mask) == 0 {
                return self.default_cost;
            }
            let mut cnt = (s_word & (bit_mask - 1)).count_ones() as usize;
            if sk > 0 {
                cnt += self.summary0.count_ones() as usize;
                for &w in &self.summary_rest[..sk - 1] {
                    cnt += u64::from_le_bytes(w).count_ones() as usize;
                }
            }
            cnt
        };

        let Some(entry) = self.nz_entries.get(nz_local) else {
            return self.default_cost;
        };
        let word = u64::from_le_bytes([
            entry[0], entry[1], entry[2], entry[3], entry[4], entry[5], entry[6], entry[7],
        ]);
        let col_mask = 1u64 << (nc & 63);
        if (word & col_mask) == 0 {
            return self.default_cost;
        }
        self.decode_word(entry, word, col_mask)
    }

    #[inline(always)]
    pub fn cost_permuted_fast(&self, nc: usize) -> i32 {
        let wk = nc >> 6;
        let bit_mask = 1u64 << wk;
        if (self.summary0 & bit_mask) == 0 {
            return self.default_cost;
        }
        let nz_local = (self.summary0 & (bit_mask - 1)).count_ones() as usize;
        let Some(entry) = self.nz_entries.get(nz_local) else {
            return self.default_cost;
        };
        let word = u64::from_le_bytes([
            entry[0], entry[1], entry[2], entry[3], entry[4], entry[5], entry[6], entry[7],
        ]);
        let col_mask = 1u64 << (nc & 63);
        if (word & col_mask) == 0 {
            return self.default_cost;
        }
        self.decode_word(entry, word, col_mask)
    }

    #[inline(always)]
    pub fn is_single_summary(&self) -> bool {
        self.summary_rest.is_empty()
    }
}

impl ConnectionView {
    pub fn parse(bytes: &[u8], range: Range<usize>) -> Result<ConnectionView> {
        if range.start > range.end || range.end > bytes.len() {
            return Err(format_err("connection section out of bounds"));
        }
        let sec_len = range.end - range.start;
        if sec_len < HEADER_BYTES {
            return Err(format_err("connection section truncated header"));
        }
        let n = read_u32(bytes, range.start) as usize;
        if n > u16::MAX as usize {
            return Err(format_err(format!(
                "connection matrix size {n} exceeds 65535"
            )));
        }
        let nz_count = read_u32(bytes, range.start + 4) as usize;
        let val_bytes_len = read_u32(bytes, range.start + 8) as usize;
        let delta_count = read_u32(bytes, range.start + 12) as usize;
        let mode = bytes[range.start + 16];
        let code_bits = u32::from(bytes[range.start + 17]);
        let flags = bytes[range.start + 18];
        let non_negative = (flags & FLAG_NON_NEGATIVE) != 0;

        if (mode != MODE_PER_WORD && mode != MODE_FIXED)
            || code_bits > 16
            || val_bytes_len < VAL_PAD
        {
            return Err(format_err("connection invalid header parameters"));
        }

        let mut bits_table = [0u8; 8];
        let mut mask_table = [0u32; 8];
        for i in 0..7 {
            let b = bytes[range.start + 19 + i];
            if b > 16 {
                return Err(format_err("connection invalid bits_lut"));
            }
            bits_table[i + 1] = b;
            mask_table[i + 1] = if b == 0 { 0 } else { (1u32 << b) - 1 };
        }
        let is_fast_lut =
            mode == MODE_PER_WORD && bits_table == FAST_BITS_TABLE && delta_count >= 8192;

        let w = n.div_ceil(64);
        let sw = w.div_ceil(64);

        let col_perm_off = range.start + HEADER_BYTES;
        let defaults_off = col_perm_off
            .checked_add(
                n.checked_mul(2)
                    .ok_or_else(|| format_err("conn overflow"))?,
            )
            .ok_or_else(|| format_err("conn overflow"))?;
        let delta_table_off = defaults_off
            .checked_add(
                n.checked_mul(2)
                    .ok_or_else(|| format_err("conn overflow"))?,
            )
            .ok_or_else(|| format_err("conn overflow"))?;
        let summary_off = delta_table_off
            .checked_add(
                delta_count
                    .checked_mul(2)
                    .ok_or_else(|| format_err("conn overflow"))?,
            )
            .ok_or_else(|| format_err("conn overflow"))?;
        let row_nz_start_off = summary_off
            .checked_add(
                n.checked_mul(sw)
                    .and_then(|v| v.checked_mul(8))
                    .ok_or_else(|| format_err("conn overflow"))?,
            )
            .ok_or_else(|| format_err("conn overflow"))?;
        let row_val_start_off = row_nz_start_off
            .checked_add(
                (n + 1)
                    .checked_mul(4)
                    .ok_or_else(|| format_err("conn overflow"))?,
            )
            .ok_or_else(|| format_err("conn overflow"))?;
        let nz_entries_off = row_val_start_off
            .checked_add(
                (n + 1)
                    .checked_mul(4)
                    .ok_or_else(|| format_err("conn overflow"))?,
            )
            .ok_or_else(|| format_err("conn overflow"))?;
        let values_off = nz_entries_off
            .checked_add(
                nz_count
                    .checked_mul(10)
                    .ok_or_else(|| format_err("conn overflow"))?,
            )
            .ok_or_else(|| format_err("conn overflow"))?;
        let expected_end = values_off
            .checked_add(val_bytes_len)
            .ok_or_else(|| format_err("conn overflow"))?;

        if expected_end != range.end {
            return Err(format_err("connection section size mismatch"));
        }

        for c in 0..n {
            if read_u16(bytes, col_perm_off + c * 2) as usize >= n {
                return Err(format_err("connection col_perm out of range"));
            }
        }
        let mut prev_nz = 0u32;
        let mut prev_val = 0u32;
        for i in 0..=n {
            let nz = read_u32(bytes, row_nz_start_off + i * 4);
            let val = read_u32(bytes, row_val_start_off + i * 4);
            if nz < prev_nz || val < prev_val {
                return Err(format_err("connection row starts not non-decreasing"));
            }
            prev_nz = nz;
            prev_val = val;
        }
        if prev_nz as usize != nz_count {
            return Err(format_err(
                "connection row_nz_start does not end at nz_count",
            ));
        }
        if mode == MODE_PER_WORD && prev_val as usize > val_bytes_len - VAL_PAD {
            return Err(format_err("connection row_val_start exceeds values"));
        }

        let code_mask = if code_bits == 0 {
            0
        } else {
            (1u32 << code_bits) - 1
        };

        Ok(ConnectionView {
            size: n,
            summary_words_per_row: sw,
            val_bytes_len,
            delta_count,
            mode,
            code_bits,
            code_mask,
            bits_table,
            mask_table,
            is_fast_lut,
            non_negative,
            col_perm_off,
            defaults_off,
            delta_table_off,
            summary_off,
            row_nz_start_off,
            row_val_start_off,
            nz_entries_off,
            values_off,
            end: range.end,
        })
    }

    #[inline]
    pub fn size(&self) -> usize {
        self.size
    }

    /// True if every entry in the connection matrix is `>= 0`.
    #[inline]
    pub fn is_non_negative(&self) -> bool {
        self.non_negative
    }

    #[inline(always)]
    pub fn permute_col(&self, bytes: &[u8], lid: u16) -> usize {
        let l = lid as usize;
        if l >= self.size || bytes.len() < self.end {
            return usize::MAX;
        }
        read_u16(bytes, self.col_perm_off + l * 2) as usize
    }

    #[inline]
    pub fn is_fast(&self) -> bool {
        self.summary_words_per_row == 1 && self.is_fast_lut
    }

    /// Pre-slices the per-row array sections, avoiding repeated offset calculations
    /// in [`Self::cost_fast_permuted`].
    #[inline]
    pub fn fast_slices<'a>(&self, bytes: &'a [u8]) -> Option<ConnectionFastSlices<'a>> {
        if !self.is_fast() || bytes.len() < self.end {
            return None;
        }
        let n = self.size;
        let defaults = bytes[self.defaults_off..self.defaults_off + n * 2]
            .as_chunks::<2>()
            .0;
        let summary = bytes[self.summary_off..self.summary_off + n * 8]
            .as_chunks::<8>()
            .0;
        let row_nz_start = bytes[self.row_nz_start_off..self.row_nz_start_off + (n + 1) * 4]
            .as_chunks::<4>()
            .0;
        let row_val_start = bytes[self.row_val_start_off..self.row_val_start_off + (n + 1) * 4]
            .as_chunks::<4>()
            .0;
        let nz_entries = bytes[self.nz_entries_off..self.values_off]
            .as_chunks::<10>()
            .0;
        let delta_table = bytes[self.delta_table_off..self.delta_table_off + self.delta_count * 2]
            .as_chunks::<2>()
            .0;
        let values = &bytes[self.values_off..self.end];
        Some(ConnectionFastSlices {
            defaults,
            summary,
            row_nz_start,
            row_val_start,
            nz_entries,
            delta_table,
            values,
        })
    }

    #[inline(always)]
    pub fn row_fast<'a>(&'a self, bytes: &'a [u8], rid: u16) -> Option<ConnectionRowFast<'a>> {
        let r = rid as usize;
        if r >= self.size || bytes.len() < self.end {
            return None;
        }
        let default_cost = read_u16(bytes, self.defaults_off + r * 2) as i16 as i32;
        let summary0 = read_u64(bytes, self.summary_off + r * 8);
        let nz_s = read_u32(bytes, self.row_nz_start_off + r * 4) as usize;
        let nz_e = read_u32(bytes, self.row_nz_start_off + (r + 1) * 4) as usize;
        let row_byte_start = read_u32(bytes, self.row_val_start_off + r * 4) as usize;
        let nz_entries = bytes[self.nz_entries_off + nz_s * 10..self.nz_entries_off + nz_e * 10]
            .as_chunks::<10>()
            .0;
        let delta_table = bytes[self.delta_table_off..self.delta_table_off + self.delta_count * 2]
            .as_chunks::<2>()
            .0;
        let values = &bytes[self.values_off..self.end];
        Some(ConnectionRowFast {
            default_cost,
            summary0,
            nz_entries,
            delta_table,
            values,
            row_byte_start,
        })
    }

    #[inline(always)]
    pub fn cost_fast_permuted(&self, bytes: &[u8], rid: u16, nc: usize) -> i32 {
        let r = rid as usize;
        if r >= self.size || nc >= self.size {
            return i16::MAX as i32;
        }
        let def = read_u16(bytes, self.defaults_off + r * 2);
        let s0 = read_u64(bytes, self.summary_off + r * 8);
        let bit_mask = 1u64 << (nc >> 6);
        if (s0 & bit_mask) == 0 {
            return def as i16 as i32;
        }
        let nz_idx = read_u32(bytes, self.row_nz_start_off + r * 4) as usize
            + (s0 & (bit_mask - 1)).count_ones() as usize;
        let off = self.nz_entries_off + nz_idx * 10;
        let word = read_u64(bytes, off);
        let col_mask = 1u64 << (nc & 63);
        if (word & col_mask) == 0 {
            return def as i16 as i32;
        }
        let meta = read_u16(bytes, off + 8) as usize;
        let tag = meta >> 13;
        let payload = meta & 0x1FFF;
        let code = if tag == 0 {
            payload
        } else {
            let before = (word & (col_mask - 1)).count_ones() as usize;
            let bits = FAST_BITS_TABLE[tag] as usize;
            let mask = FAST_MASK_TABLE[tag];
            let row_byte_start = read_u32(bytes, self.row_val_start_off + r * 4) as usize;
            let bit_pos = before * bits;
            let rel = row_byte_start + payload + (bit_pos >> 3);
            if rel + 4 > self.val_bytes_len {
                return def as i16 as i32;
            }
            ((read_u32(bytes, self.values_off + rel) >> (bit_pos & 7)) & mask) as usize
        };
        let delta = read_u16(bytes, self.delta_table_off + code * 2);
        def.wrapping_add(delta) as i16 as i32
    }

    /// Minimum connection cost over every column of row `rid`, including the row's
    /// default cost. Returns `i16::MAX as i32` for an out-of-range row.
    #[inline]
    pub fn row_min_cost(&self, bytes: &[u8], rid: u16) -> i32 {
        let r = rid as usize;
        if r >= self.size || bytes.len() < self.end {
            return i16::MAX as i32;
        }
        let def_u16 = read_u16(bytes, self.defaults_off + r * 2);
        let mut min_cost = def_u16 as i16 as i32;
        let nz_s = read_u32(bytes, self.row_nz_start_off + r * 4) as usize;
        let nz_e = read_u32(bytes, self.row_nz_start_off + (r + 1) * 4) as usize;
        let row_val_start = read_u32(bytes, self.row_val_start_off + r * 4) as usize;
        for idx in nz_s..nz_e {
            let off = self.nz_entries_off + idx * 10;
            let word = read_u64(bytes, off);
            let meta = read_u16(bytes, off + 8) as usize;
            let count = word.count_ones() as usize;
            if self.mode == MODE_PER_WORD {
                let tag = meta >> 13;
                let payload = meta & 0x1FFF;
                if tag == 0 {
                    let delta = self.delta_for_code(bytes, payload);
                    let cost = def_u16.wrapping_add(delta) as i16 as i32;
                    if cost < min_cost {
                        min_cost = cost;
                    }
                } else {
                    let bits = self.bits_table[tag] as usize;
                    let mask = self.mask_table[tag];
                    for j in 0..count {
                        let bit_pos = j * bits;
                        let byte_idx = row_val_start + payload + (bit_pos >> 3);
                        if byte_idx + 4 > self.val_bytes_len {
                            break;
                        }
                        let code = ((read_u32(bytes, self.values_off + byte_idx) >> (bit_pos & 7))
                            & mask) as usize;
                        let delta = self.delta_for_code(bytes, code);
                        let cost = def_u16.wrapping_add(delta) as i16 as i32;
                        if cost < min_cost {
                            min_cost = cost;
                        }
                    }
                }
            } else {
                let bits = self.code_bits as usize;
                for j in 0..count {
                    let bit_pos = (row_val_start + meta + j) * bits;
                    let byte_idx = bit_pos >> 3;
                    if byte_idx + 4 > self.val_bytes_len {
                        break;
                    }
                    let code = ((read_u32(bytes, self.values_off + byte_idx) >> (bit_pos & 7))
                        & self.code_mask) as usize;
                    let delta = self.delta_for_code(bytes, code);
                    let cost = def_u16.wrapping_add(delta) as i16 as i32;
                    if cost < min_cost {
                        min_cost = cost;
                    }
                }
            }
        }
        min_cost
    }

    #[inline]
    fn delta_for_code(&self, bytes: &[u8], code: usize) -> u16 {
        if code < self.delta_count {
            read_u16(bytes, self.delta_table_off + code * 2)
        } else {
            0
        }
    }

    #[inline]
    pub fn row<'a>(&'a self, bytes: &'a [u8], rid: u16) -> Option<ConnectionRow<'a>> {
        let r = rid as usize;
        if r >= self.size || bytes.len() < self.end {
            return None;
        }
        let default_cost = read_u16(bytes, self.defaults_off + r * 2) as i16 as i32;
        let sw = self.summary_words_per_row;
        let sum_start = self.summary_off + r * sw * 8;
        let (summary0, summary_rest) = if sw > 0 {
            let s0 = read_u64(bytes, sum_start);
            let rest = bytes[sum_start + 8..sum_start + sw * 8].as_chunks::<8>().0;
            (s0, rest)
        } else {
            (0, &[][..])
        };
        let nz_s = read_u32(bytes, self.row_nz_start_off + r * 4) as usize;
        let nz_e = read_u32(bytes, self.row_nz_start_off + (r + 1) * 4) as usize;
        let row_val_start = read_u32(bytes, self.row_val_start_off + r * 4) as usize;
        let nz_entries = bytes[self.nz_entries_off + nz_s * 10..self.nz_entries_off + nz_e * 10]
            .as_chunks::<10>()
            .0;
        let delta_table = bytes[self.delta_table_off..self.delta_table_off + self.delta_count * 2]
            .as_chunks::<2>()
            .0;
        let col_perm = bytes[self.col_perm_off..self.col_perm_off + self.size * 2]
            .as_chunks::<2>()
            .0;
        let values = &bytes[self.values_off..self.end];
        Some(ConnectionRow {
            default_cost,
            summary0,
            summary_rest,
            nz_entries,
            delta_table,
            values,
            col_perm,
            row_val_start,
            mode: self.mode,
            code_bits: self.code_bits,
            code_mask: self.code_mask,
            bits_table: self.bits_table,
            mask_table: self.mask_table,
        })
    }

    #[inline(always)]
    pub fn cost_with_permuted_col(&self, bytes: &[u8], rid: u16, nc: usize) -> i32 {
        let Some(row) = self.row(bytes, rid) else {
            return i16::MAX as i32;
        };
        if nc >= self.size {
            return i16::MAX as i32;
        }
        row.cost_permuted(nc)
    }

    /// Same contract as before: `i16::MAX as i32` when `rid` or `lid >= size`.
    #[inline]
    pub fn cost(&self, bytes: &[u8], rid: u16, lid: u16) -> i32 {
        let nc = self.permute_col(bytes, lid);
        self.cost_with_permuted_col(bytes, rid, nc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_small_matrix() {
        #[rustfmt::skip]
        let costs = vec![
            0,         0,         0,         i16::MIN, 0,
            -1,        -1,        i16::MAX,  -1,       42,
            100,       200,       300,       400,      500,
            i16::MAX,  i16::MAX,  0,         i16::MAX, -1,
            0,         -1,        0,         -1,       10,
        ];
        let matrix = ConnectionMatrix { size: 5, costs };
        let encoded = encode(&matrix);
        let view = ConnectionView::parse(&encoded, 0..encoded.len()).unwrap();
        assert_eq!(view.size(), 5);
        assert!(!view.is_non_negative());

        for r in 0..5u16 {
            let row = view.row(&encoded, r).unwrap();
            for l in 0..5u16 {
                let want = matrix.cost(r, l) as i32;
                assert_eq!(view.cost(&encoded, r, l), want, "mismatch at ({r}, {l})");
                assert_eq!(row.cost(l), want, "row mismatch at ({r}, {l})");
            }
        }
        assert_eq!(view.cost(&encoded, 5, 0), i16::MAX as i32);
        assert_eq!(view.cost(&encoded, 0, 5), i16::MAX as i32);
        assert_eq!(view.cost(&encoded, u16::MAX, u16::MAX), i16::MAX as i32);
    }

    #[test]
    fn roundtrip_130x130_lcg() {
        let n = 130usize;
        let mut costs = Vec::with_capacity(n * n);
        let mut state: u64 = 0x1234_5678_9abc_def0;
        let mut next_u64 = || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            state
        };

        for r in 0..n {
            let row_default = ((r as i32 * 37) - 500) as i16;
            for _ in 0..n {
                let x = next_u64() >> 32;
                if (x % 100) < 15 {
                    let val = ((next_u64() >> 48) as i16).wrapping_add(1);
                    costs.push(val);
                } else {
                    costs.push(row_default);
                }
            }
        }

        let matrix = ConnectionMatrix { size: n, costs };
        let encoded = encode(&matrix);
        let raw_size = 4 + n * n * 2;
        assert!(
            encoded.len() < raw_size / 2,
            "encoded {} bytes should be < half of raw {} bytes",
            encoded.len(),
            raw_size
        );

        let view = ConnectionView::parse(&encoded, 0..encoded.len()).unwrap();
        assert_eq!(view.size(), n);
        for r in 0..n as u16 {
            for l in 0..n as u16 {
                assert_eq!(
                    view.cost(&encoded, r, l),
                    matrix.cost(r, l) as i32,
                    "mismatch at ({r}, {l})"
                );
            }
        }
        assert_eq!(view.cost(&encoded, n as u16, 0), i16::MAX as i32);
        assert_eq!(view.cost(&encoded, 0, n as u16), i16::MAX as i32);
    }

    #[test]
    fn roundtrip_per_word_mixed_widths_and_const() {
        let n = 100usize;
        let mut costs = vec![1000i16; n * n];
        for r in 0..n {
            for c in 0..n {
                let k = (r * 31 + c * 17) % 1000;
                if r % 3 == 0 && c < 10 {
                    costs[r * n + c] = 1005;
                } else if k < 180 {
                    costs[r * n + c] = 1000 + ((k % 10) as i16) + 1;
                } else if k < 240 {
                    costs[r * n + c] = 2000 + ((r * 7 + c * 13) % 400) as i16;
                }
            }
        }
        let matrix = ConnectionMatrix { size: n, costs };
        let encoded = encode(&matrix);
        let view = ConnectionView::parse(&encoded, 0..encoded.len()).unwrap();
        assert!(view.is_non_negative());
        assert_eq!(view.mode, MODE_PER_WORD);
        for r in 0..n as u16 {
            let row = view.row(&encoded, r).unwrap();
            for l in 0..n as u16 {
                let want = matrix.cost(r, l) as i32;
                let nc = view.permute_col(&encoded, l);
                assert_eq!(view.cost(&encoded, r, l), want);
                assert_eq!(row.cost_permuted(nc), want);
            }
        }
    }

    #[test]
    fn parse_rejects_truncated_and_bad_headers() {
        let matrix = ConnectionMatrix {
            size: 4,
            costs: vec![1, 2, 1, 1, 0, 0, 0, 0, -5, -5, 3, -5, 7, 7, 7, 8],
        };
        let encoded = encode(&matrix);

        assert!(matches!(
            ConnectionView::parse(&encoded, 0..4),
            Err(DictError::Format(_))
        ));
        assert!(matches!(
            ConnectionView::parse(&encoded, 0..encoded.len() - 1),
            Err(DictError::Format(_))
        ));
        let view = ConnectionView::parse(&encoded, 0..encoded.len()).unwrap();
        assert_eq!(
            view.cost(&encoded[..encoded.len() - 1], 0, 0),
            i16::MAX as i32
        );
    }

    #[test]
    fn parse_rejects_size_over_65535() {
        let mut buf = vec![0u8; HEADER_BYTES];
        buf[0..4].copy_from_slice(&65536u32.to_le_bytes());
        assert!(matches!(
            ConnectionView::parse(&buf, 0..buf.len()),
            Err(DictError::Format(_))
        ));
    }

    #[test]
    fn row_min_cost_matches_full_scan_per_word() {
        #[rustfmt::skip]
        let costs = vec![
            0,         0,         0,         i16::MIN, 0,
            -1,        -1,        i16::MAX,  -1,       42,
            100,       200,       300,       400,      500,
            i16::MAX,  i16::MAX,  0,         i16::MAX, -1,
            0,         -1,        0,         -1,       10,
        ];
        let matrix = ConnectionMatrix { size: 5, costs };
        let encoded = encode(&matrix);
        let view = ConnectionView::parse(&encoded, 0..encoded.len()).unwrap();
        assert_eq!(view.mode, MODE_PER_WORD);
        check_row_min_matches_full_scan(&view, &encoded, 5);
        assert_eq!(view.row_min_cost(&encoded, 5), i16::MAX as i32);
        assert_eq!(
            view.row_min_cost(&encoded[..encoded.len() - 1], 0),
            i16::MAX as i32
        );

        // A larger matrix with many packed (tag > 0) words and negative costs.
        let n = 130usize;
        let mut costs = Vec::with_capacity(n * n);
        let mut state: u64 = 0x1234_5678_9abc_def0;
        let mut next_u64 = || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            state
        };
        for r in 0..n {
            let row_default = ((r as i32 * 37) - 500) as i16;
            for _ in 0..n {
                let x = next_u64() >> 32;
                if (x % 100) < 15 {
                    let val = ((next_u64() >> 48) as i16).wrapping_add(1);
                    costs.push(val);
                } else {
                    costs.push(row_default);
                }
            }
        }
        let matrix = ConnectionMatrix { size: n, costs };
        let encoded = encode(&matrix);
        let view = ConnectionView::parse(&encoded, 0..encoded.len()).unwrap();
        assert_eq!(view.mode, MODE_PER_WORD);
        check_row_min_matches_full_scan(&view, &encoded, n);
    }

    fn check_row_min_matches_full_scan(view: &ConnectionView, bytes: &[u8], n: usize) {
        for r in 0..n as u16 {
            let expected = (0..n as u16).map(|l| view.cost(bytes, r, l)).min().unwrap();
            assert_eq!(view.row_min_cost(bytes, r), expected, "row {r}");
        }
    }

    /// Builds a small valid `MODE_FIXED` section. Every row has one nonzero word
    /// covering columns `0..n-1` (in permuted order); the last column keeps the
    /// row default.
    fn build_fixed_section(
        defaults: &[i16],
        delta_table: &[u16],
        rows: &[Vec<u32>],
        code_bits: u8,
    ) -> Vec<u8> {
        let n = defaults.len();
        assert_eq!(rows.len(), n);
        let w = n.div_ceil(64);
        assert_eq!(w, 1, "test helper only supports n <= 64");
        let sw = 1usize;
        let word = (1u64 << (n - 1)) - 1;
        let codes_len = word.count_ones() as usize;
        let mut all_codes = Vec::with_capacity(n * codes_len);
        for codes in rows {
            assert_eq!(codes.len(), codes_len);
            all_codes.extend_from_slice(codes);
        }
        let mut values = Vec::new();
        pack_word_codes(&mut values, &all_codes, code_bits);
        values.resize(values.len() + VAL_PAD, 0);

        let nz_count = n;
        let mut out = Vec::new();
        out.extend_from_slice(&(n as u32).to_le_bytes());
        out.extend_from_slice(&(nz_count as u32).to_le_bytes());
        out.extend_from_slice(&(values.len() as u32).to_le_bytes());
        out.extend_from_slice(&(delta_table.len() as u32).to_le_bytes());
        out.extend_from_slice(&[MODE_FIXED, code_bits, 0]);
        out.extend_from_slice(&[0u8; 7]);
        out.extend_from_slice(&[0u8; 6]);
        for c in 0..n {
            out.extend_from_slice(&(c as u16).to_le_bytes());
        }
        for &d in defaults {
            out.extend_from_slice(&(d as u16).to_le_bytes());
        }
        for &d in delta_table {
            out.extend_from_slice(&d.to_le_bytes());
        }
        for _ in 0..(n * sw) {
            out.extend_from_slice(&1u64.to_le_bytes());
        }
        for r in 0..=n {
            out.extend_from_slice(&(r as u32).to_le_bytes());
        }
        for r in 0..=n {
            out.extend_from_slice(&((r * codes_len) as u32).to_le_bytes());
        }
        for _ in 0..n {
            out.extend_from_slice(&word.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
        }
        out.extend_from_slice(&values);
        out
    }

    #[test]
    fn row_min_cost_matches_full_scan_fixed() {
        let defaults = [-50i16, 30, 0, -1, 100, 7];
        let delta_table = [0u16, 10, 0xFFFD, 200];
        let rows = vec![
            vec![0u32, 1, 2, 3, 0],
            vec![1, 1, 1, 1, 1],
            vec![2, 2, 2, 2, 2],
            vec![3, 3, 3, 3, 3],
            vec![0, 3, 1, 2, 0],
            vec![2, 0, 3, 1, 2],
        ];
        let encoded = build_fixed_section(&defaults, &delta_table, &rows, 4);
        let view = ConnectionView::parse(&encoded, 0..encoded.len()).unwrap();
        assert_eq!(view.mode, MODE_FIXED);
        assert!(!view.is_non_negative());

        for (r, codes) in rows.iter().enumerate() {
            for c in 0..defaults.len() {
                let want = if c < codes.len() {
                    defaults[r].wrapping_add(delta_table[codes[c] as usize] as i16) as i32
                } else {
                    defaults[r] as i32
                };
                assert_eq!(
                    view.cost(&encoded, r as u16, c as u16),
                    want,
                    "cost at ({r}, {c})"
                );
            }
        }
        check_row_min_matches_full_scan(&view, &encoded, defaults.len());
        assert_eq!(view.row_min_cost(&encoded, 6), i16::MAX as i32);
    }

    #[test]
    fn fast_slices_cost_permuted_matches_cost() {
        // Half-default rows with 50 distinct positive exceptions per row produce
        // >4096 distinct deltas, so `encode` keeps per-word packing and resizes the
        // delta table to 8192 (the `is_fast` layout).
        let n = 100usize;
        let mut costs = vec![0i16; n * n];
        for r in 0..n {
            for c in 0..50 {
                costs[r * n + c] = (r * 50 + c + 1) as i16;
            }
        }
        let matrix = ConnectionMatrix { size: n, costs };
        let encoded = encode(&matrix);
        let view = ConnectionView::parse(&encoded, 0..encoded.len()).unwrap();
        assert_eq!(view.mode, MODE_PER_WORD);
        assert!(view.is_fast());
        let slices = view.fast_slices(&encoded).expect("fast slices");
        for r in 0..n as u16 {
            for l in 0..n as u16 {
                let nc = view.permute_col(&encoded, l);
                assert_eq!(
                    slices.cost_permuted(r, nc),
                    view.cost(&encoded, r, l),
                    "mismatch at ({r}, {l})"
                );
            }
        }
        assert_eq!(slices.cost_permuted(n as u16, 0), i16::MAX as i32);
        assert_eq!(slices.cost_permuted(0, n), i16::MAX as i32);
        assert!(view.fast_slices(&encoded[..encoded.len() - 1]).is_none());
    }
}
