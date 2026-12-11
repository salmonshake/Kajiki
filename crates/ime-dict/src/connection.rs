//! Compressed connection matrix (`CONN` section).
//!
//! Layout (all integers little-endian):
//! - `u32 n`: matrix dimension (`n <= 65535`)
//! - `u32 total`: total number of exception values
//! - `u64 bitmaps[n * w]`: `w = n.div_ceil(64)`; row `r`, word `k` at `r * w + k`,
//!   bit `b` of word `k` = column `k * 64 + b`
//! - `u16 ranks[n * w]`: number of set bits in row `r` before word `k` (`0` for `k == 0`)
//! - `u32 row_start[n + 1]`: index into `values` of row `r`'s first exception; `row_start[n] == total`
//! - `u16 defaults[n]`: most frequent cost of row `r` (ties: smallest value), as `i16` bits
//! - `u16 values[total]`: exception costs (`i16` bits), row by row, columns ascending

use std::ops::Range;

use crate::error::{DictError, Result};
use crate::mozc::ConnectionMatrix;

const HEADER_BYTES: usize = 8;

#[inline]
fn read_u16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

#[inline]
fn read_u32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

#[inline]
fn read_u64(b: &[u8], at: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(a)
}

fn format_err(msg: impl Into<String>) -> DictError {
    DictError::Format(msg.into())
}

fn most_frequent_cost(row: &[i16]) -> i16 {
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
    let mut bitmaps = Vec::with_capacity(n * w);
    let mut ranks = Vec::with_capacity(n * w);
    let mut row_start = Vec::with_capacity(n + 1);
    let mut defaults = Vec::with_capacity(n);
    let mut values: Vec<u16> = Vec::new();

    for r in 0..n {
        let row = &matrix.costs[r * n..(r + 1) * n];
        let default_cost = most_frequent_cost(row);
        defaults.push(default_cost as u16);
        row_start.push(values.len() as u32);

        let mut row_exceptions: u16 = 0;
        for k in 0..w {
            ranks.push(row_exceptions);
            let col_start = k * 64;
            let col_end = (col_start + 64).min(n);
            let mut word = 0u64;
            for (b, &cost) in row[col_start..col_end].iter().enumerate() {
                if cost != default_cost {
                    word |= 1u64 << b;
                    values.push(cost as u16);
                    row_exceptions += 1;
                }
            }
            bitmaps.push(word);
        }
    }
    let total = values.len();
    row_start.push(total as u32);

    let total_bytes = HEADER_BYTES
        + bitmaps.len() * 8
        + ranks.len() * 2
        + row_start.len() * 4
        + defaults.len() * 2
        + values.len() * 2;
    let mut out = Vec::with_capacity(total_bytes);
    out.extend_from_slice(&(n as u32).to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    for word in bitmaps {
        out.extend_from_slice(&word.to_le_bytes());
    }
    for rank in ranks {
        out.extend_from_slice(&rank.to_le_bytes());
    }
    for start in row_start {
        out.extend_from_slice(&start.to_le_bytes());
    }
    for def in defaults {
        out.extend_from_slice(&def.to_le_bytes());
    }
    for val in values {
        out.extend_from_slice(&val.to_le_bytes());
    }
    out
}

/// Validated view over an encoded section (offsets into the dictionary bytes).
#[derive(Debug, Clone)]
pub struct ConnectionView {
    size: usize,
    words_per_row: usize,
    bitmaps_off: usize,
    ranks_off: usize,
    row_start_off: usize,
    defaults_off: usize,
    values_off: usize,
    /// End of the section: every offset computed by `cost` lies below this.
    end: usize,
}

impl ConnectionView {
    /// Checks the header and that every array fits exactly in `range` of `bytes`;
    /// `row_start` must be non-decreasing and end at `total`.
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
            return Err(format_err(format!("connection matrix size {n} exceeds 65535")));
        }
        let total = read_u32(bytes, range.start + 4) as usize;
        let w = n.div_ceil(64);

        let nw = n
            .checked_mul(w)
            .ok_or_else(|| format_err("connection section size overflow"))?;
        let bitmaps_bytes = nw
            .checked_mul(8)
            .ok_or_else(|| format_err("connection section size overflow"))?;
        let ranks_bytes = nw
            .checked_mul(2)
            .ok_or_else(|| format_err("connection section size overflow"))?;
        let row_start_bytes = (n + 1)
            .checked_mul(4)
            .ok_or_else(|| format_err("connection section size overflow"))?;
        let defaults_bytes = n
            .checked_mul(2)
            .ok_or_else(|| format_err("connection section size overflow"))?;
        let values_bytes = total
            .checked_mul(2)
            .ok_or_else(|| format_err("connection section size overflow"))?;

        let expected_len = HEADER_BYTES
            .checked_add(bitmaps_bytes)
            .and_then(|v| v.checked_add(ranks_bytes))
            .and_then(|v| v.checked_add(row_start_bytes))
            .and_then(|v| v.checked_add(defaults_bytes))
            .and_then(|v| v.checked_add(values_bytes))
            .ok_or_else(|| format_err("connection section size overflow"))?;

        if sec_len != expected_len {
            return Err(format_err("connection section size mismatch"));
        }

        let bitmaps_off = range.start + HEADER_BYTES;
        let ranks_off = bitmaps_off + bitmaps_bytes;
        let row_start_off = ranks_off + ranks_bytes;
        let defaults_off = row_start_off + row_start_bytes;
        let values_off = defaults_off + defaults_bytes;

        let mut prev = 0u32;
        for i in 0..=n {
            let cur = read_u32(bytes, row_start_off + i * 4);
            if cur < prev {
                return Err(format_err("connection row_start is not non-decreasing"));
            }
            prev = cur;
        }
        if prev as usize != total {
            return Err(format_err(
                "connection row_start does not end at total",
            ));
        }
        // Every row's bits must match its slice of `values`, and every rank must count
        // the bits before its word; `cost` relies on this to read without bounds checks.
        for r in 0..n {
            let start = read_u32(bytes, row_start_off + r * 4);
            let next = read_u32(bytes, row_start_off + (r + 1) * 4);
            let mut seen = 0u32;
            for k in 0..w {
                let word_idx = r * w + k;
                if u32::from(read_u16(bytes, ranks_off + word_idx * 2)) != seen {
                    return Err(format_err("connection rank does not match the bitmap"));
                }
                let word = read_u64(bytes, bitmaps_off + word_idx * 8);
                if k == w - 1 && !n.is_multiple_of(64) && word >> (n % 64) != 0 {
                    return Err(format_err("connection bitmap has bits past the row end"));
                }
                seen += word.count_ones();
            }
            if seen != next - start {
                return Err(format_err("connection bitmap does not match row_start"));
            }
        }

        Ok(ConnectionView {
            size: n,
            words_per_row: w,
            bitmaps_off,
            ranks_off,
            row_start_off,
            defaults_off,
            values_off,
            end: range.end,
        })
    }

    pub fn size(&self) -> usize {
        self.size
    }

    /// Decodes an entire row `rid` into `out[..self.size]` (safe, no `unsafe`).
    /// Out-of-range `rid` or truncated `bytes` fills `out[..self.size]` with `i16::MAX`.
    pub fn decode_row(&self, bytes: &[u8], rid: u16, out: &mut [i16]) {
        let n = self.size.min(out.len());
        let r = rid as usize;
        if r >= self.size || bytes.len() < self.end {
            out[..n].fill(i16::MAX);
            return;
        }
        let default_cost = read_u16(bytes, self.defaults_off + r * 2) as i16;
        out[..n].fill(default_cost);
        let mut val_idx = read_u32(bytes, self.row_start_off + r * 4) as usize;
        let w = self.words_per_row;
        let bm_base = self.bitmaps_off + r * w * 8;
        for k in 0..w {
            let mut word = read_u64(bytes, bm_base + k * 8);
            let col_base = k * 64;
            while word != 0 {
                let bit = word.trailing_zeros() as usize;
                let col = col_base + bit;
                if col < n {
                    out[col] = read_u16(bytes, self.values_off + val_idx * 2) as i16;
                }
                val_idx += 1;
                word &= word - 1;
            }
        }
    }

    /// Same contract as before: `i16::MAX as i32` when `rid` or `lid >= size`.
    /// `bytes` must be the buffer the view was parsed from (a shorter one yields
    /// `i16::MAX`).
    #[inline]
    pub fn cost(&self, bytes: &[u8], rid: u16, lid: u16) -> i32 {
        let r = rid as usize;
        let l = lid as usize;
        if r >= self.size || l >= self.size || bytes.len() < self.end {
            return i16::MAX as i32;
        }
        let word_idx = r * self.words_per_row + (l >> 6);
        let bit = l & 63;
        let p = bytes.as_ptr();
        // SAFETY: `parse` checked that all arrays lie within `..self.end` and
        // `bytes.len() >= self.end`. With r, l < size the bitmap, default, rank and
        // row_start reads are inside their arrays. For a set bit, `parse` also checked
        // that ranks count the earlier bits of the row and that the row's bit count
        // equals row_start[r + 1] - row_start[r], so the value index is below
        // row_start[r + 1] <= total. All reads are unaligned little-endian loads.
        unsafe {
            let word = u64::from_le(std::ptr::read_unaligned(
                p.add(self.bitmaps_off + word_idx * 8).cast::<u64>(),
            ));
            if word & (1u64 << bit) == 0 {
                let d = u16::from_le(std::ptr::read_unaligned(
                    p.add(self.defaults_off + r * 2).cast::<u16>(),
                ));
                return d as i16 as i32;
            }
            let row_start = u32::from_le(std::ptr::read_unaligned(
                p.add(self.row_start_off + r * 4).cast::<u32>(),
            )) as usize;
            let rank = u16::from_le(std::ptr::read_unaligned(
                p.add(self.ranks_off + word_idx * 2).cast::<u16>(),
            )) as usize;
            let before = (word & ((1u64 << bit) - 1)).count_ones() as usize;
            let v = u16::from_le(std::ptr::read_unaligned(
                p.add(self.values_off + (row_start + rank + before) * 2).cast::<u16>(),
            ));
            v as i16 as i32
        }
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

        for r in 0..5u16 {
            for l in 0..5u16 {
                assert_eq!(
                    view.cost(&encoded, r, l),
                    matrix.cost(r, l) as i32,
                    "mismatch at ({r}, {l})"
                );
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
    fn parse_rejects_truncated_and_bad_row_start() {
        let matrix = ConnectionMatrix {
            size: 4,
            costs: vec![1, 2, 1, 1, 0, 0, 0, 0, -5, -5, 3, -5, 7, 7, 7, 8],
        };
        let encoded = encode(&matrix);

        // Truncated header and truncated body.
        assert!(matches!(
            ConnectionView::parse(&encoded, 0..4),
            Err(DictError::Format(_))
        ));
        assert!(matches!(
            ConnectionView::parse(&encoded, 0..encoded.len() - 1),
            Err(DictError::Format(_))
        ));

        // Modify row_start[n] so it does not end at total.
        let n = 4usize;
        let w = n.div_ceil(64);
        let row_start_last_off = HEADER_BYTES + n * w * 8 + n * w * 2 + n * 4;
        let mut bad = encoded.clone();
        let orig_total = read_u32(&bad, row_start_last_off);
        bad[row_start_last_off..row_start_last_off + 4]
            .copy_from_slice(&(orig_total + 1).to_le_bytes());
        assert!(matches!(
            ConnectionView::parse(&bad, 0..bad.len()),
            Err(DictError::Format(_))
        ));
    }

    #[test]
    fn parse_rejects_inconsistent_bitmaps_and_ranks() {
        // 70 columns: two words per row, so ranks are non-trivial.
        let n = 70usize;
        let costs: Vec<i16> = (0..n * n).map(|i| if i % 7 == 0 { 9 } else { 1 }).collect();
        let encoded = encode(&ConnectionMatrix { size: n, costs });
        assert!(ConnectionView::parse(&encoded, 0..encoded.len()).is_ok());
        let w = n.div_ceil(64);

        // An extra bit in row 0, word 0: the row's bit count no longer matches row_start.
        let mut bad = encoded.clone();
        let word0 = read_u64(&bad, HEADER_BYTES);
        let extra = (!word0).trailing_zeros() as u64;
        bad[HEADER_BYTES..HEADER_BYTES + 8].copy_from_slice(&(word0 | (1 << extra)).to_le_bytes());
        assert!(matches!(ConnectionView::parse(&bad, 0..bad.len()), Err(DictError::Format(_))));

        // A bit past the last column of row 0.
        let mut bad = encoded.clone();
        let at = HEADER_BYTES + 8; // row 0, word 1 (columns 64..69)
        let word1 = read_u64(&bad, at);
        bad[at..at + 8].copy_from_slice(&(word1 | (1 << 63)).to_le_bytes());
        assert!(matches!(ConnectionView::parse(&bad, 0..bad.len()), Err(DictError::Format(_))));

        // A wrong rank for row 0, word 1.
        let mut bad = encoded.clone();
        let rank_at = HEADER_BYTES + n * w * 8 + 2;
        let rank = read_u16(&bad, rank_at);
        bad[rank_at..rank_at + 2].copy_from_slice(&(rank + 1).to_le_bytes());
        assert!(matches!(ConnectionView::parse(&bad, 0..bad.len()), Err(DictError::Format(_))));

        // A buffer shorter than the parsed section gives i16::MAX instead of reading out of it.
        let view = ConnectionView::parse(&encoded, 0..encoded.len()).unwrap();
        assert_eq!(view.cost(&encoded[..encoded.len() - 2], 0, 0), i16::MAX as i32);
    }

    #[test]
    fn parse_rejects_size_over_65535() {
        let mut buf = vec![0u8; 12];
        buf[0..4].copy_from_slice(&65536u32.to_le_bytes());
        assert!(matches!(
            ConnectionView::parse(&buf, 0..buf.len()),
            Err(DictError::Format(_))
        ));
    }
}
