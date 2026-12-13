//! Reusable compact bit-level primitives: bit reader/writer, rank/select bitvectors,
//! Elias-Fano monotone sequence index, and canonical Huffman coding (zero `unsafe`).

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use crate::error::{DictError, Result};

fn format_err(msg: impl Into<String>) -> DictError {
    DictError::Format(msg.into())
}

#[inline(always)]
pub(crate) fn read_u16(b: &[u8], at: usize) -> u16 {
    let s = &b[at..at + 2];
    u16::from_le_bytes([s[0], s[1]])
}

#[inline(always)]
pub(crate) fn read_u32(b: &[u8], at: usize) -> u32 {
    let s = &b[at..at + 4];
    u32::from_le_bytes([s[0], s[1], s[2], s[3]])
}

#[inline(always)]
pub(crate) fn read_u64(b: &[u8], at: usize) -> u64 {
    let s = &b[at..at + 8];
    u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]])
}

/// LSB-first bitstream writer. Always appends 8 zero padding bytes on `finish()` so
/// readers can load unaligned `u64` words safely without bounds checks on every bit.
#[derive(Default)]
pub(crate) struct BitWriter {
    bytes: Vec<u8>,
    bit_len: usize,
}

impl BitWriter {
    pub fn with_capacity_bytes(cap: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(cap),
            bit_len: 0,
        }
    }

    #[inline]
    pub fn bit_len(&self) -> usize {
        self.bit_len
    }

    /// Appends the lowest `n` bits (`0..=56`) of `val`.
    #[inline]
    pub fn push_bits(&mut self, val: u64, n: u32) {
        if n == 0 {
            return;
        }
        debug_assert!(n <= 56);
        let mask = (1u64 << n) - 1;
        let v = val & mask;
        let byte_pos = self.bit_len >> 3;
        let bit_off = (self.bit_len & 7) as u32;
        let needed = (self.bit_len + n as usize).div_ceil(8);
        if self.bytes.len() < needed {
            self.bytes.resize(needed, 0);
        }
        let shifted = v << bit_off;
        let le = shifted.to_le_bytes();
        let write_bytes = (bit_off + n).div_ceil(8) as usize;
        for (i, &lb) in le[..write_bytes].iter().enumerate() {
            self.bytes[byte_pos + i] |= lb;
        }
        self.bit_len += n as usize;
    }

    /// Finishes the stream, appending 8 trailing zero bytes for safe `u64` peeking.
    pub fn finish(mut self) -> (Vec<u8>, usize) {
        self.bytes.resize(self.bytes.len() + 8, 0);
        (self.bytes, self.bit_len)
    }
}

/// Fast LSB-first bitstream reader with an internal 64-bit register buffer.
/// Expects `data` to be padded with at least 8 trailing zero bytes.
#[derive(Clone, Copy)]
pub(crate) struct BitReader<'a> {
    data: &'a [u8],
    /// Next bit position to refill from (`pos = next_bit - avail`).
    next_bit: usize,
    buf: u64,
    avail: u32,
}

impl<'a> BitReader<'a> {
    #[inline(always)]
    pub fn new(data: &'a [u8], bit_pos: usize) -> Self {
        let mut r = Self {
            data,
            next_bit: bit_pos,
            buf: 0,
            avail: 0,
        };
        r.refill();
        r
    }

    #[inline(always)]
    pub fn pos(&self) -> usize {
        self.next_bit - self.avail as usize
    }

    /// Refills `self.buf` so at least 57 bits are available (when not at EOF).
    #[inline(always)]
    pub fn refill(&mut self) {
        let cur_pos = self.next_bit - self.avail as usize;
        let byte_pos = cur_pos >> 3;
        let bit_off = (cur_pos & 7) as u32;
        let w = if let Some(chunk) = self.data.get(byte_pos..byte_pos + 8) {
            u64::from_le_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
            ]) >> bit_off
        } else {
            self.load_slow(byte_pos, bit_off)
        };
        let loaded = 64 - bit_off;
        self.buf = w;
        self.avail = loaded;
        self.next_bit = cur_pos + loaded as usize;
    }

    /// Ensures at least `need` (`<= 56`) bits are buffered in `self.buf`.
    #[inline(always)]
    pub fn ensure(&mut self, need: u32) {
        if self.avail < need {
            self.refill();
        }
    }

    #[cold]
    fn load_slow(&self, byte_pos: usize, bit_off: u32) -> u64 {
        let mut a = [0u8; 8];
        if byte_pos < self.data.len() {
            let avail = (self.data.len() - byte_pos).min(8);
            a[..avail].copy_from_slice(&self.data[byte_pos..byte_pos + avail]);
        }
        u64::from_le_bytes(a) >> bit_off
    }

    /// Peeks at least 24 valid bits starting at current position.
    #[inline(always)]
    pub fn peek(&mut self) -> u64 {
        if self.avail < 24 {
            self.refill();
        }
        self.buf
    }

    /// Peeks currently buffered bits (caller guarantees enough bits via `ensure`).
    #[inline(always)]
    pub fn peek_buffered(&self) -> u64 {
        self.buf
    }

    #[inline(always)]
    pub fn consume(&mut self, n: u32) {
        self.buf >>= n;
        self.avail -= n;
    }

    #[inline(always)]
    pub fn read_bits(&mut self, n: u32) -> u64 {
        if n == 0 {
            return 0;
        }
        if self.avail < n {
            self.refill();
        }
        let v = self.buf & ((1u64 << n) - 1);
        self.buf >>= n;
        self.avail -= n;
        v
    }

    /// Reads `n` bits (`0..=32`) assuming `self.avail >= n`.
    #[inline(always)]
    pub fn read_bits_buffered(&mut self, n: u32) -> u64 {
        if n == 0 {
            return 0;
        }
        let v = self.buf & ((1u64 << n) - 1);
        self.buf >>= n;
        self.avail -= n;
        v
    }
}

/// Returns the bit position (`0..64`) of the `k`-th (0-indexed) set bit in `word`.
#[inline(always)]
pub(crate) fn select_in_u64(mut word: u64, mut k: u32) -> u32 {
    // Broadword / byte-popcount skip (fast & portable, zero unsafe).
    let low32 = (word as u32).count_ones();
    let mut base = 0u32;
    if k >= low32 {
        k -= low32;
        word >>= 32;
        base += 32;
    }
    let low16 = (word as u16).count_ones();
    if k >= low16 {
        k -= low16;
        word >>= 16;
        base += 16;
    }
    let low8 = (word as u8).count_ones();
    if k >= low8 {
        k -= low8;
        word >>= 8;
        base += 8;
    }
    while k > 0 {
        word &= word - 1;
        k -= 1;
    }
    base + word.trailing_zeros()
}

/// Serialized compact bitvector with O(1) `rank1` and fast `select1` / `select0`.
///
/// Binary layout:
/// - `u32 bit_len`
/// - `u32 ones_count`
/// - `u8 flags`: bit 0 = has_rank, bit 1 = has_select1, bit 2 = has_select0
/// - `u8 select_shift`: log2 of select sample stride (`6` = 64, `7` = 128, `8` = 256)
/// - `u8[2] reserved`
/// - `u64 words[w]` where `w = bit_len.div_ceil(64)`
/// - if `has_rank`: `u32 rank_blocks[w.div_ceil(4) + 1]`
/// - if `has_select1`: `u32 select1_samples[(ones - 1) / stride + 1]`
/// - if `has_select0`: `u32 select0_samples[(zeros - 1) / stride + 1]`
pub(crate) fn encode_bitvec_stride(
    words: &[u64],
    bit_len: usize,
    with_rank: bool,
    with_select1: bool,
    with_select0: bool,
    select_shift: u8,
) -> Vec<u8> {
    let w = bit_len.div_ceil(64);
    assert_eq!(words.len(), w);
    let stride = 1usize << select_shift;
    let mut ones = 0u32;
    let mut rank_blocks = Vec::new();
    if with_rank {
        rank_blocks.reserve(w.div_ceil(4) + 1);
    }
    let mut select1_samples = Vec::new();
    let mut select0_samples = Vec::new();
    let mut zeros = 0u32;

    for (wi, &word) in words.iter().enumerate() {
        if with_rank && wi % 4 == 0 {
            rank_blocks.push(ones);
        }
        let valid_bits = (bit_len - wi * 64).min(64);
        let mask = if valid_bits == 64 {
            u64::MAX
        } else {
            (1u64 << valid_bits) - 1
        };
        let masked = word & mask;
        let c1 = masked.count_ones();
        let c0 = valid_bits as u32 - c1;

        if with_select1 {
            let mut next_target = (select1_samples.len() * stride) as u32;
            while next_target < ones + c1 {
                let pos = wi * 64 + select_in_u64(masked, next_target - ones) as usize;
                select1_samples.push(pos as u32);
                next_target = (select1_samples.len() * stride) as u32;
            }
        }
        if with_select0 {
            let inv = (!masked) & mask;
            let mut next_target = (select0_samples.len() * stride) as u32;
            while next_target < zeros + c0 {
                let pos = wi * 64 + select_in_u64(inv, next_target - zeros) as usize;
                select0_samples.push(pos as u32);
                next_target = (select0_samples.len() * stride) as u32;
            }
        }
        ones += c1;
        zeros += c0;
    }
    if with_rank {
        rank_blocks.push(ones);
    }

    let flags = u8::from(with_rank) | (u8::from(with_select1) << 1) | (u8::from(with_select0) << 2);
    let cap =
        12 + w * 8 + rank_blocks.len() * 4 + select1_samples.len() * 4 + select0_samples.len() * 4;
    let mut out = Vec::with_capacity(cap);
    out.extend_from_slice(&(bit_len as u32).to_le_bytes());
    out.extend_from_slice(&ones.to_le_bytes());
    out.extend_from_slice(&[flags, select_shift, 0, 0]);
    for &word in words {
        out.extend_from_slice(&word.to_le_bytes());
    }
    for &r in &rank_blocks {
        out.extend_from_slice(&r.to_le_bytes());
    }
    for &s in &select1_samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    for &s in &select0_samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// Read-only view over a serialized compact bitvector (offsets into a backing byte slice).
#[derive(Clone, Copy, Default)]
pub(crate) struct BitVecMeta {
    pub bit_len: usize,
    pub ones: usize,
    select_shift: u32,
    pub words_off: usize,
    pub rank_off: usize,
    pub sel1_off: usize,
    pub sel0_off: usize,
}

impl BitVecMeta {
    /// Parses a bitvector starting at `start` within `bytes[..end]`. Returns `(meta, next_off)`.
    pub fn parse(bytes: &[u8], start: usize, end: usize) -> Result<(Self, usize)> {
        if start + 12 > end || end > bytes.len() {
            return Err(format_err("bitvector truncated header"));
        }
        let bit_len = read_u32(bytes, start) as usize;
        let ones = read_u32(bytes, start + 4) as usize;
        let flags = bytes[start + 8];
        let select_shift = u32::from(bytes[start + 9]);
        if select_shift > 16 {
            return Err(format_err("bitvector invalid select_shift"));
        }
        let stride = 1usize << select_shift;
        let has_rank = (flags & 1) != 0;
        let has_sel1 = (flags & 2) != 0;
        let has_sel0 = (flags & 4) != 0;
        if ones > bit_len {
            return Err(format_err("bitvector ones > bit_len"));
        }
        let zeros = bit_len - ones;
        let w = bit_len.div_ceil(64);
        let words_off = start + 12;
        let rank_off = words_off
            .checked_add(
                w.checked_mul(8)
                    .ok_or_else(|| format_err("bitvec overflow"))?,
            )
            .ok_or_else(|| format_err("bitvec overflow"))?;
        let rank_len = if has_rank { w.div_ceil(4) + 1 } else { 0 };
        let sel1_off = rank_off
            .checked_add(rank_len * 4)
            .ok_or_else(|| format_err("bitvec overflow"))?;
        let sel1_len = if has_sel1 && ones > 0 {
            (ones - 1) / stride + 1
        } else {
            0
        };
        let sel0_off = sel1_off
            .checked_add(sel1_len * 4)
            .ok_or_else(|| format_err("bitvec overflow"))?;
        let sel0_len = if has_sel0 && zeros > 0 {
            (zeros - 1) / stride + 1
        } else {
            0
        };
        let next = sel0_off
            .checked_add(sel0_len * 4)
            .ok_or_else(|| format_err("bitvec overflow"))?;
        if next > end {
            return Err(format_err("bitvector truncated body"));
        }
        Ok((
            Self {
                bit_len,
                ones,
                select_shift,
                words_off,
                rank_off,
                sel1_off,
                sel0_off,
            },
            next,
        ))
    }

    #[inline(always)]
    pub fn word(&self, bytes: &[u8], wi: usize) -> u64 {
        read_u64(bytes, self.words_off + wi * 8)
    }

    #[inline(always)]
    pub fn get(&self, bytes: &[u8], pos: usize) -> bool {
        if pos >= self.bit_len {
            return false;
        }
        (self.word(bytes, pos >> 6) & (1u64 << (pos & 63))) != 0
    }

    /// Number of 1-bits strictly before `pos` (`0..pos`).
    #[inline(always)]
    pub fn rank1(&self, bytes: &[u8], pos: usize) -> usize {
        let pos = pos.min(self.bit_len);
        let block = pos >> 8;
        let mut r = read_u32(bytes, self.rank_off + block * 4) as usize;
        let start_w = block * 4;
        let target_w = pos >> 6;
        for wi in start_w..target_w {
            r += self.word(bytes, wi).count_ones() as usize;
        }
        let rem = pos & 63;
        if rem != 0 {
            let w = self.word(bytes, target_w);
            r += (w & ((1u64 << rem) - 1)).count_ones() as usize;
        }
        r
    }

    /// Position of the `k`-th (0-indexed) 1-bit.
    #[inline]
    pub fn select1(&self, bytes: &[u8], k: usize) -> usize {
        debug_assert!(k < self.ones);
        let sample_idx = k >> self.select_shift;
        let mut rem = k - (sample_idx << self.select_shift);
        let start_pos = read_u32(bytes, self.sel1_off + sample_idx * 4) as usize;
        if rem == 0 {
            return start_pos;
        }
        let mut wi = start_pos >> 6;
        let bit_off = start_pos & 63;
        let mut word = self.word(bytes, wi) & !((1u64 << bit_off) | ((1u64 << bit_off) - 1));
        loop {
            let c = word.count_ones() as usize;
            if rem <= c {
                return wi * 64 + select_in_u64(word, (rem - 1) as u32) as usize;
            }
            rem -= c;
            wi += 1;
            word = self.word(bytes, wi);
        }
    }

    /// Position of the `k`-th (0-indexed) 0-bit.
    #[inline]
    pub fn select0(&self, bytes: &[u8], k: usize) -> usize {
        debug_assert!(k < self.bit_len - self.ones);
        let sample_idx = k >> self.select_shift;
        let mut rem = k - (sample_idx << self.select_shift);
        let start_pos = read_u32(bytes, self.sel0_off + sample_idx * 4) as usize;
        if rem == 0 {
            return start_pos;
        }
        let mut wi = start_pos >> 6;
        let bit_off = start_pos & 63;
        let mut word = (!self.word(bytes, wi)) & !((1u64 << bit_off) | ((1u64 << bit_off) - 1));
        loop {
            let c = word.count_ones() as usize;
            if rem <= c {
                return wi * 64 + select_in_u64(word, (rem - 1) as u32) as usize;
            }
            rem -= c;
            wi += 1;
            word = !self.word(bytes, wi);
        }
    }
}

/// Elias-Fano monotone non-decreasing `u32` sequence with linear base subtraction
/// (`val[i] = min_gap * i + ef[i]`).
pub(crate) fn encode_elias_fano_stride(values: &[u32], select_shift: u8) -> Vec<u8> {
    let count = values.len();
    let min_gap = if count >= 2 {
        values
            .windows(2)
            .map(|w| w[1].saturating_sub(w[0]))
            .min()
            .unwrap_or(0)
    } else {
        0
    };
    let adjusted: Vec<u32> = values
        .iter()
        .enumerate()
        .map(|(i, &v)| v - min_gap * i as u32)
        .collect();
    let max_val = adjusted.last().copied().unwrap_or(0) as u64;
    let low_bits = if count == 0 || max_val == 0 {
        0u32
    } else {
        let avg = (max_val / count as u64).max(1);
        (63 - avg.leading_zeros()).min(31)
    };
    let mut lower = BitWriter::with_capacity_bytes((count * low_bits as usize).div_ceil(8) + 8);
    let low_mask = if low_bits == 0 {
        0
    } else {
        (1u64 << low_bits) - 1
    };
    let upper_bits_len = count + ((max_val >> low_bits) as usize) + 1;
    let mut upper_words = vec![0u64; upper_bits_len.div_ceil(64)];

    for (i, &v) in adjusted.iter().enumerate() {
        if low_bits > 0 {
            lower.push_bits(u64::from(v) & low_mask, low_bits);
        }
        let pos = i + ((v as usize) >> low_bits);
        upper_words[pos >> 6] |= 1u64 << (pos & 63);
    }
    let (lower_bytes, _) = lower.finish();
    let upper_bytes = encode_bitvec_stride(
        &upper_words,
        upper_bits_len,
        false,
        true,
        false,
        select_shift,
    );

    let mut out = Vec::with_capacity(16 + lower_bytes.len() + upper_bytes.len());
    out.extend_from_slice(&(count as u32).to_le_bytes());
    out.extend_from_slice(&min_gap.to_le_bytes());
    out.extend_from_slice(&[low_bits as u8, 0, 0, 0]);
    out.extend_from_slice(&(lower_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&lower_bytes);
    out.extend_from_slice(&upper_bytes);
    out
}

#[derive(Clone, Copy, Default)]
pub(crate) struct EliasFanoMeta {
    pub count: usize,
    min_gap: u32,
    low_bits: u32,
    lower_off: usize,
    upper: BitVecMeta,
}

impl EliasFanoMeta {
    pub fn parse(bytes: &[u8], start: usize, end: usize) -> Result<(Self, usize)> {
        if start + 16 > end || end > bytes.len() {
            return Err(format_err("elias-fano truncated header"));
        }
        let count = read_u32(bytes, start) as usize;
        let min_gap = read_u32(bytes, start + 4);
        let low_bits = u32::from(bytes[start + 8]);
        if low_bits > 31 {
            return Err(format_err("elias-fano bad low_bits"));
        }
        let lower_len = read_u32(bytes, start + 12) as usize;
        let lower_off = start + 16;
        let lower_end = lower_off
            .checked_add(lower_len)
            .filter(|&e| e <= end)
            .ok_or_else(|| format_err("elias-fano truncated lower"))?;
        if lower_len < (count * low_bits as usize).div_ceil(8) + 8 {
            return Err(format_err("elias-fano lower too short"));
        }
        let (upper, next) = BitVecMeta::parse(bytes, lower_end, end)?;
        if upper.ones < count {
            return Err(format_err("elias-fano upper ones < count"));
        }
        Ok((
            Self {
                count,
                min_gap,
                low_bits,
                lower_off,
                upper,
            },
            next,
        ))
    }

    #[inline(always)]
    fn lower_val(&self, bytes: &[u8], i: usize) -> u32 {
        if self.low_bits == 0 {
            return 0;
        }
        let bit_pos = i * self.low_bits as usize;
        let byte_pos = self.lower_off + (bit_pos >> 3);
        let bit_off = (bit_pos & 7) as u32;
        let w = read_u64(bytes, byte_pos) >> bit_off;
        (w & ((1u64 << self.low_bits) - 1)) as u32
    }

    /// Returns `value[i]` in O(1).
    #[inline]
    pub fn get(&self, bytes: &[u8], i: usize) -> u32 {
        debug_assert!(i < self.count);
        let pos = self.upper.select1(bytes, i);
        let hi = (pos - i) as u32;
        ((hi << self.low_bits) | self.lower_val(bytes, i)) + self.min_gap * i as u32
    }

    /// Returns `(value[i], value[i + 1])` in one pass over `upper` (fast for group start/end!).
    #[inline]
    pub fn get_pair(&self, bytes: &[u8], i: usize) -> (u32, u32) {
        debug_assert!(i + 1 < self.count);
        let pos0 = self.upper.select1(bytes, i);
        // Find next 1-bit right after `pos0` (almost always in the same or next u64 word!).
        let mut wi = pos0 >> 6;
        let bit_off = pos0 & 63;
        let mut word = self.upper.word(bytes, wi) & !((1u64 << bit_off) | ((1u64 << bit_off) - 1));
        while word == 0 {
            wi += 1;
            word = self.upper.word(bytes, wi);
        }
        let pos1 = wi * 64 + word.trailing_zeros() as usize;
        let hi0 = (pos0 - i) as u32;
        let hi1 = (pos1 - (i + 1)) as u32;
        let v0 = ((hi0 << self.low_bits) | self.lower_val(bytes, i)) + self.min_gap * i as u32;
        let v1 =
            ((hi1 << self.low_bits) | self.lower_val(bytes, i + 1)) + self.min_gap * (i + 1) as u32;
        (v0, v1)
    }
}

/// Maximum Huffman code length supported (limited so codes are fast & compact).
pub(crate) const MAX_HUFF_BITS: usize = 15;
/// Primary lookup table width in bits (2048 entries = 8 KiB per decoder, L1-friendly!).
const HUFF_LUT_BITS: usize = 11;
const HUFF_LUT_SIZE: usize = 1 << HUFF_LUT_BITS;

/// Computes length-limited canonical Huffman code lengths (`1..=max_bits`, `0` for unused)
/// for symbols `0..freqs.len()`.
pub(crate) fn build_huffman_lengths(freqs: &[u64], max_bits: usize) -> Vec<u8> {
    let n = freqs.len();
    let mut active: Vec<(u64, usize)> = freqs
        .iter()
        .enumerate()
        .filter_map(|(s, &f)| (f > 0).then_some((f, s)))
        .collect();
    let mut lens = vec![0u8; n];
    if active.is_empty() {
        return lens;
    }
    if active.len() == 1 {
        lens[active[0].1] = 1;
        return lens;
    }
    // Standard Huffman tree using a min-heap, then length-limiting via Kraft adjustment.
    let mut heap: BinaryHeap<Reverse<(u64, usize)>> = BinaryHeap::with_capacity(active.len());
    // Nodes 0..n are leaves; >= n are internal nodes with children (left, right).
    let mut children: Vec<(usize, usize)> = Vec::with_capacity(active.len());
    for &(f, s) in &active {
        heap.push(Reverse((f, s)));
    }
    while heap.len() > 1 {
        let Reverse((f1, n1)) = heap.pop().unwrap();
        let Reverse((f2, n2)) = heap.pop().unwrap();
        let id = n + children.len();
        children.push((n1, n2));
        heap.push(Reverse((f1 + f2, id)));
    }
    let root = heap.pop().unwrap().0.1;
    let mut stack = vec![(root, 0usize)];
    let mut max_seen = 0usize;
    while let Some((node, depth)) = stack.pop() {
        if node < n {
            lens[node] = depth.min(255) as u8;
            if depth > max_seen {
                max_seen = depth;
            }
        } else {
            let (l, r) = children[node - n];
            stack.push((l, depth + 1));
            stack.push((r, depth + 1));
        }
    }

    if max_seen <= max_bits {
        return lens;
    }

    // Clamp to `max_bits` and restore Kraft inequality == 1 << max_bits.
    // Sort active symbols by (original length asc, freq desc, sym asc).
    active.sort_unstable_by(|a, b| {
        lens[a.1]
            .cmp(&lens[b.1])
            .then(b.0.cmp(&a.0))
            .then(a.1.cmp(&b.1))
    });
    let mut clamped: Vec<usize> = active
        .iter()
        .map(|&(_, s)| (lens[s] as usize).min(max_bits))
        .collect();
    let target = 1u64 << max_bits;
    let mut kraft: u64 = clamped.iter().map(|&l| 1u64 << (max_bits - l)).sum();
    // Over-subscribed (kraft > target): lengthen shortest-eligible symbols (from the right / least frequent).
    while kraft > target {
        for l in clamped.iter_mut().rev() {
            if *l < max_bits {
                let delta = 1u64 << (max_bits - *l - 1);
                *l += 1;
                kraft -= delta;
                if kraft <= target {
                    break;
                }
            }
        }
    }
    // Under-subscribed (kraft < target): shorten symbols from the left (most frequent) when it fits.
    while kraft < target {
        let mut changed = false;
        for l in clamped.iter_mut() {
            if *l > 1 {
                let delta = 1u64 << (max_bits - *l);
                if kraft + delta <= target {
                    *l -= 1;
                    kraft += delta;
                    changed = true;
                    if kraft == target {
                        break;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    for (&(_, s), &l) in active.iter().zip(&clamped) {
        lens[s] = l as u8;
    }
    lens
}

/// Reverses the bottom `bits` bits of `code` so canonical MSB-first codes can be read
/// directly from an LSB-first `BitReader` in one table lookup!
#[inline]
fn reverse_bits(mut code: u32, bits: u8) -> u32 {
    let mut out = 0u32;
    for _ in 0..bits {
        out = (out << 1) | (code & 1);
        code >>= 1;
    }
    out
}

/// Canonical Huffman encoder table: `(reversed_code, bit_len)` per symbol.
pub(crate) struct HuffEncoder {
    pub codes: Vec<(u32, u8)>,
    pub lengths: Vec<u8>,
}

impl HuffEncoder {
    pub fn from_lengths(lengths: Vec<u8>) -> Self {
        let mut bl_count = [0u32; MAX_HUFF_BITS + 1];
        for &l in &lengths {
            if l > 0 {
                bl_count[l as usize] += 1;
            }
        }
        let mut next_code = [0u32; MAX_HUFF_BITS + 1];
        let mut code = 0u32;
        for bits in 1..=MAX_HUFF_BITS {
            code = (code + bl_count[bits - 1]) << 1;
            next_code[bits] = code;
        }
        let mut codes = vec![(0u32, 0u8); lengths.len()];
        for (sym, &l) in lengths.iter().enumerate() {
            if l > 0 {
                let c = next_code[l as usize];
                next_code[l as usize] += 1;
                codes[sym] = (reverse_bits(c, l), l);
            }
        }
        Self { codes, lengths }
    }

    pub fn from_freqs(freqs: &[u64]) -> Self {
        Self::from_lengths(build_huffman_lengths(freqs, MAX_HUFF_BITS))
    }

    #[inline(always)]
    pub fn write(&self, w: &mut BitWriter, sym: usize) {
        let (code, len) = self.codes[sym];
        debug_assert!(len > 0);
        w.push_bits(u64::from(code), u32::from(len));
    }

    /// Serializes compactly as: `u16 num_syms` | `u8[num_syms]` lengths (actually 4 bits/sym!).
    pub fn encode_table(&self) -> Vec<u8> {
        let n = self.lengths.len();
        let mut out = Vec::with_capacity(2 + n.div_ceil(2));
        out.extend_from_slice(&(n as u16).to_le_bytes());
        for pair in self.lengths.chunks(2) {
            let lo = pair[0] & 0x0F;
            let hi = pair.get(1).copied().unwrap_or(0) & 0x0F;
            out.push(lo | (hi << 4));
        }
        out
    }
}

/// Fast table-driven canonical Huffman decoder (single 10-bit primary lookup, plus
/// rare-code fallback for lengths 11..=15).
#[derive(Clone)]
pub(crate) struct HuffDecoder {
    /// Entry: `(sym as u32) << 8 | (len as u32)`. `len == 0` means code is > `HUFF_LUT_BITS`.
    lut: Box<[u32; HUFF_LUT_SIZE]>,
    /// Canonical MSB-first fallback for lengths 11..=15.
    /// `max_code[l]` = one past the max canonical code of length `l`.
    max_code: [u32; MAX_HUFF_BITS + 1],
    /// Offset into `long_syms` for length `l`.
    base_offset: [u32; MAX_HUFF_BITS + 1],
    first_code: [u32; MAX_HUFF_BITS + 1],
    long_syms: Vec<u16>,
}

impl Default for HuffDecoder {
    fn default() -> Self {
        Self {
            lut: Box::new([0u32; HUFF_LUT_SIZE]),
            max_code: [0; MAX_HUFF_BITS + 1],
            base_offset: [0; MAX_HUFF_BITS + 1],
            first_code: [0; MAX_HUFF_BITS + 1],
            long_syms: Vec::new(),
        }
    }
}

impl HuffDecoder {
    pub fn parse(bytes: &[u8], start: usize, end: usize) -> Result<(Self, usize)> {
        if start + 2 > end || end > bytes.len() {
            return Err(format_err("huffman table truncated"));
        }
        let n = read_u16(bytes, start) as usize;
        let packed_len = n.div_ceil(2);
        let next = start + 2 + packed_len;
        if next > end {
            return Err(format_err("huffman table truncated"));
        }
        let mut lengths = Vec::with_capacity(n);
        for i in 0..n {
            let b = bytes[start + 2 + (i >> 1)];
            let l = if i & 1 == 0 { b & 0x0F } else { b >> 4 };
            lengths.push(l);
        }
        Ok((Self::from_lengths(&lengths)?, next))
    }

    pub fn from_lengths(lengths: &[u8]) -> Result<Self> {
        let mut bl_count = [0u32; MAX_HUFF_BITS + 1];
        for &l in lengths {
            if (l as usize) > MAX_HUFF_BITS {
                return Err(format_err("huffman code length > 15"));
            }
            if l > 0 {
                bl_count[l as usize] += 1;
            }
        }
        let mut first_code = [0u32; MAX_HUFF_BITS + 1];
        let mut max_code = [0u32; MAX_HUFF_BITS + 1];
        let mut code = 0u32;
        for bits in 1..=MAX_HUFF_BITS {
            code = (code + bl_count[bits - 1]) << 1;
            first_code[bits] = code;
            max_code[bits] = code + bl_count[bits];
        }
        let mut next_code = first_code;
        let mut lut = Box::new([0u32; HUFF_LUT_SIZE]);
        let mut long_by_len: [Vec<u16>; MAX_HUFF_BITS + 1] = std::array::from_fn(|_| Vec::new());

        for (sym, &l) in lengths.iter().enumerate() {
            if l == 0 {
                continue;
            }
            let lu = l as usize;
            let c = next_code[lu];
            next_code[lu] += 1;
            if lu <= HUFF_LUT_BITS {
                let rev = reverse_bits(c, l) as usize;
                let step = 1usize << lu;
                let entry = ((sym as u32) << 8) | u32::from(l);
                let mut idx = rev;
                while idx < HUFF_LUT_SIZE {
                    lut[idx] = entry;
                    idx += step;
                }
            } else {
                long_by_len[lu].push(sym as u16);
            }
        }
        let mut base_offset = [0u32; MAX_HUFF_BITS + 1];
        let mut long_syms = Vec::new();
        for bits in (HUFF_LUT_BITS + 1)..=MAX_HUFF_BITS {
            base_offset[bits] = long_syms.len() as u32;
            long_syms.extend_from_slice(&long_by_len[bits]);
        }
        Ok(Self {
            lut,
            max_code,
            base_offset,
            first_code,
            long_syms,
        })
    }

    #[inline(always)]
    pub fn decode(&self, reader: &mut BitReader<'_>) -> u16 {
        let peek = reader.peek();
        let entry = self.lut[(peek as usize) & (HUFF_LUT_SIZE - 1)];
        let len = entry & 0xFF;
        if len != 0 {
            reader.consume(len);
            return (entry >> 8) as u16;
        }
        self.decode_long(reader, peek)
    }

    /// Decodes assuming caller already guaranteed >= 15 buffered bits via `reader.ensure(...)`.
    #[inline(always)]
    pub fn decode_buffered(&self, reader: &mut BitReader<'_>) -> u16 {
        let peek = reader.peek_buffered();
        let entry = self.lut[(peek as usize) & (HUFF_LUT_SIZE - 1)];
        let len = entry & 0xFF;
        if len != 0 {
            reader.consume(len);
            return (entry >> 8) as u16;
        }
        self.decode_long(reader, peek)
    }

    #[cold]
    fn decode_long(&self, reader: &mut BitReader<'_>, peek: u64) -> u16 {
        // Reverse the bottom MAX_HUFF_BITS bits into MSB-first order.
        let rev15 =
            ((peek as u32) & ((1u32 << MAX_HUFF_BITS) - 1)).reverse_bits() >> (32 - MAX_HUFF_BITS);
        for bits in (HUFF_LUT_BITS + 1)..=MAX_HUFF_BITS {
            let c = rev15 >> (MAX_HUFF_BITS - bits);
            if c < self.max_code[bits] {
                reader.consume(bits as u32);
                let idx = self.base_offset[bits] + (c - self.first_code[bits]);
                return self.long_syms.get(idx as usize).copied().unwrap_or(0);
            }
        }
        reader.consume(1);
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bit_writer_reader_roundtrip() {
        let mut w = BitWriter::default();
        let items = [
            (0u64, 1u32),
            (1, 1),
            (0x15, 5),
            (0x1ABCD, 17),
            (0xDEAD_BEEF, 32),
            (3, 2),
        ];
        for &(v, n) in &items {
            w.push_bits(v, n);
        }
        let (bytes, bit_len) = w.finish();
        assert_eq!(bit_len, 1 + 1 + 5 + 17 + 32 + 2);
        let mut r = BitReader::new(&bytes, 0);
        for &(v, n) in &items {
            assert_eq!(r.read_bits(n), v);
        }
        assert_eq!(r.pos(), bit_len);
    }

    #[test]
    fn bitvec_rank_select_roundtrip() {
        let bit_len = 1300usize;
        let mut words = vec![0u64; bit_len.div_ceil(64)];
        let mut ones_pos = Vec::new();
        let mut zeros_pos = Vec::new();
        for i in 0..bit_len {
            if (i * 7 + 3) % 11 < 4 {
                words[i >> 6] |= 1u64 << (i & 63);
                ones_pos.push(i);
            } else {
                zeros_pos.push(i);
            }
        }
        let buf = encode_bitvec_stride(&words, bit_len, true, true, true, 6);
        let (bv, end) = BitVecMeta::parse(&buf, 0, buf.len()).unwrap();
        assert_eq!(end, buf.len());
        assert_eq!(bv.ones, ones_pos.len());
        let mut r1 = 0;
        for i in 0..=bit_len {
            assert_eq!(bv.rank1(&buf, i), r1);
            if i < bit_len && bv.get(&buf, i) {
                r1 += 1;
            }
        }
        for (k, &p) in ones_pos.iter().enumerate() {
            assert_eq!(bv.select1(&buf, k), p);
        }
        for (k, &p) in zeros_pos.iter().enumerate() {
            assert_eq!(bv.select0(&buf, k), p);
        }
    }

    #[test]
    fn elias_fano_roundtrip() {
        let mut vals = vec![0u32];
        let mut cur = 0u32;
        for i in 0..2000u32 {
            cur += 17 + (i * 31) % 83;
            vals.push(cur);
        }
        let buf = encode_elias_fano_stride(&vals, 6);
        let (ef, end) = EliasFanoMeta::parse(&buf, 0, buf.len()).unwrap();
        assert_eq!(end, buf.len());
        for i in 0..vals.len() - 1 {
            assert_eq!(ef.get_pair(&buf, i), (vals[i], vals[i + 1]));
        }
    }

    #[test]
    fn huffman_roundtrip_skewed_and_long() {
        // Fibonacci-like frequencies force deep trees > 15 bits without length limiting.
        let mut freqs = vec![0u64; 30];
        let mut a = 1u64;
        let mut b = 1u64;
        for f in freqs.iter_mut() {
            *f = a;
            let c = a + b;
            a = b;
            b = c;
        }
        let enc = HuffEncoder::from_freqs(&freqs);
        assert!(
            enc.lengths
                .iter()
                .all(|&l| l >= 1 && (l as usize) <= MAX_HUFF_BITS)
        );
        let tbl = enc.encode_table();
        let (dec, end) = HuffDecoder::parse(&tbl, 0, tbl.len()).unwrap();
        assert_eq!(end, tbl.len());

        let mut w = BitWriter::default();
        for s in 0..freqs.len() {
            enc.write(&mut w, s);
        }
        let (stream, _) = w.finish();
        let mut r = BitReader::new(&stream, 0);
        for s in 0..freqs.len() {
            assert_eq!(dec.decode(&mut r) as usize, s);
        }
    }
}
