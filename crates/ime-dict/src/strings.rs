//! Compressed surface string pool (`STRS` section).
//!
//! Splits non-empty stored surface middle-strings into two pools sharing one
//! canonical Huffman character alphabet & decoder:
//! - `MULTI`: strings used >= 2 times, split into `hot` (top frequent, sorted lex)
//!   and `cold` (remaining, sorted lex), front-coded in blocks of 32 (`win = 1`).
//! - `ONCE`: strings used exactly once, stored in `ENTR` (`key_id`) order,
//!   front-coded in blocks of 32 with a 4-string lookback window (`win = 4`).

use std::collections::HashMap;

use crate::bits::{
    BitReader, BitWriter, EliasFanoMeta, HuffDecoder, HuffEncoder, encode_elias_fano_stride,
    read_u32,
};
use crate::error::{DictError, Result};

fn format_err(msg: impl Into<String>) -> DictError {
    DictError::Format(msg.into())
}

const MULTI_BLOCK_SIZE: usize = 8;
const ONCE_BLOCK_SIZE: usize = 16;
const ONCE_WINDOW: usize = 4;
const HEADER_BYTES: usize = 20;

const FIRST_LEN_MAX: usize = 31;
const MULTI_LCP_MAX: usize = 15;
const MULTI_REM_MAX: usize = 16;
const MULTI_HDR_ESC: usize = MULTI_LCP_MAX * MULTI_REM_MAX; // 240
const MULTI_HDR_SYMS: usize = MULTI_HDR_ESC + 1;

const ONCE_LCP0_MAX: usize = 16;
const ONCE_LCP_MAX: usize = 15;
const ONCE_REM_MAX: usize = 16;
const ONCE_HDR_ESC: usize = ONCE_LCP0_MAX + ONCE_LCP_MAX * ONCE_REM_MAX; // 256
const ONCE_HDR_SYMS: usize = ONCE_HDR_ESC + 1;

struct EncItem {
    lcp: usize,
    ref_back: usize, // 1..=ONCE_WINDOW (only used when lcp > 0 in ONCE)
    rem: Vec<u16>,
}

fn common_prefix_chars(a: &[char], b: &[char]) -> usize {
    a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count()
}

fn write_ext_len(w: &mut BitWriter, v: usize) {
    if v < 255 {
        w.push_bits(v as u64, 8);
    } else {
        w.push_bits(255, 8);
        w.push_bits((v.min(u16::MAX as usize)) as u64, 16);
    }
}

fn read_ext_len(r: &mut BitReader<'_>) -> usize {
    let b = r.read_bits(8) as usize;
    if b < 255 { b } else { r.read_bits(16) as usize }
}

/// Encodes `multi` and `once` string slices into the `STRS` section payload.
pub(crate) fn encode(multi: &[&str], once: &[&str]) -> Result<Vec<u8>> {
    // 1. Pre-split strings into char vecs and compute front-coding items for MULTI and ONCE.
    let multi_chars: Vec<Vec<char>> = multi.iter().map(|s| s.chars().collect()).collect();
    let once_chars: Vec<Vec<char>> = once.iter().map(|s| s.chars().collect()).collect();

    let mut char_freq: HashMap<char, u64> = HashMap::new();
    let mut multi_items_raw: Vec<(usize, usize, usize)> = Vec::with_capacity(multi_chars.len());
    for (i, cs) in multi_chars.iter().enumerate() {
        let lcp = if i % MULTI_BLOCK_SIZE == 0 {
            0
        } else {
            common_prefix_chars(&multi_chars[i - 1], cs)
        };
        for &c in &cs[lcp..] {
            *char_freq.entry(c).or_default() += 1;
        }
        multi_items_raw.push((lcp, 1, cs.len() - lcp));
    }

    let mut once_items_raw: Vec<(usize, usize, usize)> = Vec::with_capacity(once_chars.len());
    for (i, cs) in once_chars.iter().enumerate() {
        let pos_in_blk = i % ONCE_BLOCK_SIZE;
        let (lcp, ref_back) = if pos_in_blk == 0 {
            (0, 1)
        } else {
            let mut best_lcp = 0usize;
            let mut best_ref = 1usize;
            let max_d = pos_in_blk.min(ONCE_WINDOW);
            for d in 1..=max_d {
                let k = common_prefix_chars(&once_chars[i - d], cs);
                if k > best_lcp {
                    best_lcp = k;
                    best_ref = d;
                }
            }
            (best_lcp, best_ref)
        };
        for &c in &cs[lcp..] {
            *char_freq.entry(c).or_default() += 1;
        }
        once_items_raw.push((lcp, ref_back, cs.len() - lcp));
    }

    let mut char_list: Vec<(char, u64)> = char_freq.into_iter().collect();
    char_list.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    if char_list.len() > 32768 {
        return Err(format_err("too many distinct chars in string pool"));
    }
    let char_table: Vec<char> = char_list.iter().map(|&(c, _)| c).collect();
    let char_freqs: Vec<u64> = char_list.iter().map(|&(_, f)| f).collect();
    let char_to_id: HashMap<char, u16> = char_table
        .iter()
        .enumerate()
        .map(|(i, &c)| (c, i as u16))
        .collect();
    let char_huff = HuffEncoder::from_freqs(&char_freqs);

    // 2. Build header Huffman tables for first-in-block lengths, MULTI deltas, ONCE deltas.
    let mut first_len_freqs = vec![0u64; FIRST_LEN_MAX + 1];
    let mut multi_hdr_freqs = vec![0u64; MULTI_HDR_SYMS];
    let mut once_hdr_freqs = vec![0u64; ONCE_HDR_SYMS];

    let mut multi_items: Vec<EncItem> = Vec::with_capacity(multi_chars.len());
    for (i, (cs, &(lcp, _, rem_len))) in multi_chars.iter().zip(&multi_items_raw).enumerate() {
        if i % MULTI_BLOCK_SIZE == 0 {
            first_len_freqs[rem_len.min(FIRST_LEN_MAX)] += 1;
        } else if lcp < MULTI_LCP_MAX && rem_len < MULTI_REM_MAX {
            multi_hdr_freqs[lcp * MULTI_REM_MAX + rem_len] += 1;
        } else {
            multi_hdr_freqs[MULTI_HDR_ESC] += 1;
        }
        let rem = cs[lcp..].iter().map(|c| char_to_id[c]).collect();
        multi_items.push(EncItem {
            lcp,
            ref_back: 1,
            rem,
        });
    }

    let mut once_items: Vec<EncItem> = Vec::with_capacity(once_chars.len());
    for (i, (cs, &(lcp, ref_back, rem_len))) in once_chars.iter().zip(&once_items_raw).enumerate() {
        if i % ONCE_BLOCK_SIZE == 0 {
            first_len_freqs[rem_len.min(FIRST_LEN_MAX)] += 1;
        } else if lcp == 0 && rem_len < ONCE_LCP0_MAX {
            once_hdr_freqs[rem_len] += 1;
        } else if (1..=ONCE_LCP_MAX).contains(&lcp) && rem_len < ONCE_REM_MAX {
            once_hdr_freqs[ONCE_LCP0_MAX + (lcp - 1) * ONCE_REM_MAX + rem_len] += 1;
        } else {
            once_hdr_freqs[ONCE_HDR_ESC] += 1;
        }
        let rem = cs[lcp..].iter().map(|c| char_to_id[c]).collect();
        once_items.push(EncItem { lcp, ref_back, rem });
    }

    let first_len_huff = HuffEncoder::from_freqs(&first_len_freqs);
    let multi_hdr_huff = HuffEncoder::from_freqs(&multi_hdr_freqs);
    let once_hdr_huff = HuffEncoder::from_freqs(&once_hdr_freqs);

    // 3. Encode MULTI blocks into one bitstream.
    let mut multi_block_bits: Vec<u32> =
        Vec::with_capacity(multi_items.len().div_ceil(MULTI_BLOCK_SIZE));
    let mut multi_w = BitWriter::with_capacity_bytes(multi_items.len() * 3);
    for (i, item) in multi_items.iter().enumerate() {
        if i % MULTI_BLOCK_SIZE == 0 {
            multi_block_bits.push(multi_w.bit_len() as u32);
            let rl = item.rem.len();
            if rl < FIRST_LEN_MAX {
                first_len_huff.write(&mut multi_w, rl);
            } else {
                first_len_huff.write(&mut multi_w, FIRST_LEN_MAX);
                write_ext_len(&mut multi_w, rl);
            }
        } else if item.lcp < MULTI_LCP_MAX && item.rem.len() < MULTI_REM_MAX {
            multi_hdr_huff.write(&mut multi_w, item.lcp * MULTI_REM_MAX + item.rem.len());
        } else {
            multi_hdr_huff.write(&mut multi_w, MULTI_HDR_ESC);
            write_ext_len(&mut multi_w, item.lcp);
            write_ext_len(&mut multi_w, item.rem.len());
        }
        for &cid in &item.rem {
            char_huff.write(&mut multi_w, cid as usize);
        }
    }
    let (multi_stream, _) = multi_w.finish();

    // 4. Encode ONCE blocks into one bitstream.
    let mut once_block_bits: Vec<u32> =
        Vec::with_capacity(once_items.len().div_ceil(ONCE_BLOCK_SIZE));
    let mut once_w = BitWriter::with_capacity_bytes(once_items.len() * 4);
    for (i, item) in once_items.iter().enumerate() {
        let pos_in_blk = i % ONCE_BLOCK_SIZE;
        if pos_in_blk == 0 {
            once_block_bits.push(once_w.bit_len() as u32);
            let rl = item.rem.len();
            if rl < FIRST_LEN_MAX {
                first_len_huff.write(&mut once_w, rl);
            } else {
                first_len_huff.write(&mut once_w, FIRST_LEN_MAX);
                write_ext_len(&mut once_w, rl);
            }
        } else {
            let rl = item.rem.len();
            if item.lcp == 0 && rl < ONCE_LCP0_MAX {
                once_hdr_huff.write(&mut once_w, rl);
            } else if (1..=ONCE_LCP_MAX).contains(&item.lcp) && rl < ONCE_REM_MAX {
                once_hdr_huff.write(
                    &mut once_w,
                    ONCE_LCP0_MAX + (item.lcp - 1) * ONCE_REM_MAX + rl,
                );
                if pos_in_blk == 2 {
                    once_w.push_bits((item.ref_back - 1) as u64, 1);
                } else if pos_in_blk >= 3 {
                    once_w.push_bits((item.ref_back - 1) as u64, 2);
                }
            } else {
                once_hdr_huff.write(&mut once_w, ONCE_HDR_ESC);
                if pos_in_blk == 2 {
                    once_w.push_bits((item.ref_back - 1) as u64, 1);
                } else if pos_in_blk >= 3 {
                    once_w.push_bits((item.ref_back - 1) as u64, 2);
                }
                write_ext_len(&mut once_w, item.lcp);
                write_ext_len(&mut once_w, rl);
            }
        }
        for &cid in &item.rem {
            char_huff.write(&mut once_w, cid as usize);
        }
    }
    let (once_stream, _) = once_w.finish();

    // 5. Serialize STRS section:
    // Header (20 bytes):
    //   u32 multi_count | u32 once_count | u32 char_count | u32 multi_stream_len | u32 once_stream_len
    // Body:
    //   u32 char_table[char_count]
    //   HuffTable char_huff
    //   HuffTable first_len_huff
    //   HuffTable multi_hdr_huff
    //   HuffTable once_hdr_huff
    //   u32 multi_block_bits[multi_count.div_ceil(32)]
    //   u8  multi_stream[multi_stream_len]
    //   u32 once_block_bits[once_count.div_ceil(32)]
    //   u8  once_stream[once_stream_len]
    let char_ht = char_huff.encode_table();
    let fl_ht = first_len_huff.encode_table();
    let mh_ht = multi_hdr_huff.encode_table();
    let oh_ht = once_hdr_huff.encode_table();
    let multi_blk_ef = encode_elias_fano_stride(&multi_block_bits, 6);
    let once_blk_ef = encode_elias_fano_stride(&once_block_bits, 8);

    let total = HEADER_BYTES
        + char_table.len() * 4
        + char_ht.len()
        + fl_ht.len()
        + mh_ht.len()
        + oh_ht.len()
        + multi_blk_ef.len()
        + multi_stream.len()
        + once_blk_ef.len()
        + once_stream.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&(multi.len() as u32).to_le_bytes());
    out.extend_from_slice(&(once.len() as u32).to_le_bytes());
    out.extend_from_slice(&(char_table.len() as u32).to_le_bytes());
    out.extend_from_slice(&(multi_stream.len() as u32).to_le_bytes());
    out.extend_from_slice(&(once_stream.len() as u32).to_le_bytes());
    for &c in &char_table {
        out.extend_from_slice(&(c as u32).to_le_bytes());
    }
    out.extend_from_slice(&char_ht);
    out.extend_from_slice(&fl_ht);
    out.extend_from_slice(&mh_ht);
    out.extend_from_slice(&oh_ht);
    out.extend_from_slice(&multi_blk_ef);
    out.extend_from_slice(&multi_stream);
    out.extend_from_slice(&once_blk_ef);
    out.extend_from_slice(&once_stream);
    Ok(out)
}

/// Validated read-only decoder for the compressed `STRS` section.
pub(crate) struct StringPool {
    pub multi_count: usize,
    pub once_count: usize,
    char_table_off: usize,
    char_count: usize,
    char_huff: HuffDecoder,
    first_len_huff: HuffDecoder,
    multi_hdr_huff: HuffDecoder,
    once_hdr_huff: HuffDecoder,
    multi_blocks: EliasFanoMeta,
    multi_stream_off: usize,
    multi_stream_end: usize,
    once_blocks: EliasFanoMeta,
    once_stream_off: usize,
    once_stream_end: usize,
}

impl StringPool {
    pub fn parse(bytes: &[u8], start: usize, end: usize) -> Result<Self> {
        if start + HEADER_BYTES > end || end > bytes.len() {
            return Err(format_err("string section truncated header"));
        }
        let multi_count = read_u32(bytes, start) as usize;
        let once_count = read_u32(bytes, start + 4) as usize;
        let char_count = read_u32(bytes, start + 8) as usize;
        let multi_stream_len = read_u32(bytes, start + 12) as usize;
        let once_stream_len = read_u32(bytes, start + 16) as usize;

        let mut at = start + HEADER_BYTES;
        let char_table_off = at;
        let char_table_end = at
            .checked_add(
                char_count
                    .checked_mul(4)
                    .ok_or_else(|| format_err("strs overflow"))?,
            )
            .filter(|&e| e <= end)
            .ok_or_else(|| format_err("string char table truncated"))?;
        for c in bytes[char_table_off..char_table_end].as_chunks::<4>().0 {
            if char::from_u32(u32::from_le_bytes(*c)).is_none() {
                return Err(format_err("invalid char in string code table"));
            }
        }
        at = char_table_end;

        let (char_huff, next) = HuffDecoder::parse(bytes, at, end)?;
        at = next;
        let (first_len_huff, next) = HuffDecoder::parse(bytes, at, end)?;
        at = next;
        let (multi_hdr_huff, next) = HuffDecoder::parse(bytes, at, end)?;
        at = next;
        let (once_hdr_huff, next) = HuffDecoder::parse(bytes, at, end)?;
        at = next;

        let (multi_blocks, next) = EliasFanoMeta::parse(bytes, at, end)?;
        if multi_blocks.count != multi_count.div_ceil(MULTI_BLOCK_SIZE) {
            return Err(format_err("multi block count mismatch"));
        }
        let multi_stream_off = next;
        let multi_stream_end = multi_stream_off
            .checked_add(multi_stream_len)
            .filter(|&e| e <= end)
            .ok_or_else(|| format_err("multi stream truncated"))?;
        at = multi_stream_end;

        let (once_blocks, next) = EliasFanoMeta::parse(bytes, at, end)?;
        if once_blocks.count != once_count.div_ceil(ONCE_BLOCK_SIZE) {
            return Err(format_err("once block count mismatch"));
        }
        let once_stream_off = next;
        let once_stream_end = once_stream_off
            .checked_add(once_stream_len)
            .filter(|&e| e <= end)
            .ok_or_else(|| format_err("once stream truncated"))?;

        if once_stream_end != end {
            return Err(format_err("string section trailing bytes"));
        }

        Ok(StringPool {
            multi_count,
            once_count,
            char_table_off,
            char_count,
            char_huff,
            first_len_huff,
            multi_hdr_huff,
            once_hdr_huff,
            multi_blocks,
            multi_stream_off,
            multi_stream_end,
            once_blocks,
            once_stream_off,
            once_stream_end,
        })
    }

    #[inline(always)]
    fn char_at(&self, bytes: &[u8], cid: usize) -> char {
        if cid >= self.char_count {
            return '\u{FFFD}';
        }
        let cp = read_u32(bytes, self.char_table_off + cid * 4);
        char::from_u32(cp).unwrap_or('\u{FFFD}')
    }

    /// Zero-allocation fast path when all strings in the decoded prefix fit in a small stack buffer.
    fn decode_once_stack(&self, bytes: &[u8], once_id: usize, mut emit: impl FnMut(&[u16])) {
        let blk = once_id / ONCE_BLOCK_SIZE;
        let target = once_id % ONCE_BLOCK_SIZE;
        let bit_off = self.once_blocks.get(bytes, blk) as usize;
        let stream = &bytes[self.once_stream_off..self.once_stream_end];
        let mut r = BitReader::new(stream, bit_off);

        // Flat ring of 4 x 16 char IDs on the stack (zero heap allocation in >99% of cases).
        const SLOT_CAP: usize = 16;
        let mut stack_ring = [0u16; ONCE_WINDOW * SLOT_CAP];
        let mut lens = [0usize; ONCE_WINDOW];
        let mut fallback: Option<[Vec<u16>; ONCE_WINDOW]> = None;

        for pos in 0..=target {
            r.ensure(17);
            let (lcp, ref_back, rem_len) = if pos == 0 {
                let sym = self.first_len_huff.decode_buffered(&mut r) as usize;
                let rl = if sym < FIRST_LEN_MAX {
                    sym
                } else {
                    read_ext_len(&mut r)
                };
                (0, 1, rl)
            } else {
                let sym = self.once_hdr_huff.decode_buffered(&mut r) as usize;
                if sym < ONCE_LCP0_MAX {
                    (0, 1, sym)
                } else if sym < ONCE_HDR_ESC {
                    let adj = sym - ONCE_LCP0_MAX;
                    let lcp = (adj >> 4) + 1;
                    let rl = adj & 0xF;
                    let rb = if pos == 1 {
                        1
                    } else if pos == 2 {
                        r.read_bits_buffered(1) as usize + 1
                    } else {
                        r.read_bits_buffered(2) as usize + 1
                    };
                    (lcp, rb, rl)
                } else {
                    let rb = if pos == 1 {
                        1
                    } else if pos == 2 {
                        r.read_bits_buffered(1) as usize + 1
                    } else {
                        r.read_bits_buffered(2) as usize + 1
                    };
                    let lcp = read_ext_len(&mut r);
                    let rl = read_ext_len(&mut r);
                    (lcp, rb, rl)
                }
            };
            let cur_slot = pos & (ONCE_WINDOW - 1);
            let need_len = lcp + rem_len;
            if fallback.is_none() && need_len > SLOT_CAP {
                let mut fb: [Vec<u16>; ONCE_WINDOW] = Default::default();
                for s in 0..ONCE_WINDOW {
                    fb[s].extend_from_slice(&stack_ring[s * SLOT_CAP..s * SLOT_CAP + lens[s]]);
                }
                fallback = Some(fb);
            }
            if let Some(ring) = &mut fallback {
                if lcp > 0 {
                    let prev_slot = (pos - ref_back) & (ONCE_WINDOW - 1);
                    if prev_slot == cur_slot {
                        ring[cur_slot].truncate(lcp);
                    } else {
                        let mut cur = std::mem::take(&mut ring[cur_slot]);
                        cur.clear();
                        let src = &ring[prev_slot];
                        cur.extend_from_slice(&src[..lcp.min(src.len())]);
                        ring[cur_slot] = cur;
                    }
                } else {
                    ring[cur_slot].clear();
                }
                for _ in 0..rem_len {
                    r.ensure(15);
                    ring[cur_slot].push(self.char_huff.decode_buffered(&mut r));
                }
                if pos == target {
                    emit(&ring[cur_slot]);
                    return;
                }
            } else {
                let dst_off = cur_slot * SLOT_CAP;
                let mut cur_len = if lcp > 0 {
                    let prev_slot = (pos - ref_back) & (ONCE_WINDOW - 1);
                    let take = lcp.min(lens[prev_slot]);
                    if prev_slot != cur_slot {
                        let src_off = prev_slot * SLOT_CAP;
                        stack_ring.copy_within(src_off..src_off + take, dst_off);
                    }
                    take
                } else {
                    0
                };
                for _ in 0..rem_len {
                    r.ensure(15);
                    stack_ring[dst_off + cur_len] = self.char_huff.decode_buffered(&mut r);
                    cur_len += 1;
                }
                lens[cur_slot] = cur_len;
                if pos == target {
                    emit(&stack_ring[dst_off..dst_off + cur_len]);
                    return;
                }
            }
        }
    }

    fn decode_multi_stack(&self, bytes: &[u8], id: usize, mut emit: impl FnMut(&[u16])) {
        let blk = id / MULTI_BLOCK_SIZE;
        let target = id % MULTI_BLOCK_SIZE;
        let bit_off = self.multi_blocks.get(bytes, blk) as usize;
        let stream = &bytes[self.multi_stream_off..self.multi_stream_end];
        let mut r = BitReader::new(stream, bit_off);

        let mut stack_buf = [0u16; 16];
        let mut cur_len = 0usize;
        let mut heap_buf: Option<Vec<u16>> = None;

        for pos in 0..=target {
            r.ensure(15);
            let (lcp, rem_len) = if pos == 0 {
                let sym = self.first_len_huff.decode_buffered(&mut r) as usize;
                let rl = if sym < FIRST_LEN_MAX {
                    sym
                } else {
                    read_ext_len(&mut r)
                };
                (0, rl)
            } else {
                let sym = self.multi_hdr_huff.decode_buffered(&mut r) as usize;
                if sym < MULTI_HDR_ESC {
                    (sym >> 4, sym & 0xF)
                } else {
                    (read_ext_len(&mut r), read_ext_len(&mut r))
                }
            };
            if heap_buf.is_none() && lcp + rem_len > stack_buf.len() {
                let mut v = Vec::with_capacity(lcp + rem_len);
                v.extend_from_slice(&stack_buf[..cur_len]);
                heap_buf = Some(v);
            }
            if let Some(v) = &mut heap_buf {
                v.truncate(lcp);
                for _ in 0..rem_len {
                    r.ensure(15);
                    v.push(self.char_huff.decode_buffered(&mut r));
                }
            } else {
                cur_len = lcp;
                for _ in 0..rem_len {
                    r.ensure(15);
                    stack_buf[cur_len] = self.char_huff.decode_buffered(&mut r);
                    cur_len += 1;
                }
            }
        }
        if let Some(v) = &heap_buf {
            emit(v);
        } else {
            emit(&stack_buf[..cur_len]);
        }
    }

    #[inline]
    fn with_decoded(&self, bytes: &[u8], id: usize, emit: impl FnMut(&[u16])) {
        if id < self.multi_count {
            self.decode_multi_stack(bytes, id, emit);
        } else {
            let once_id = id - self.multi_count;
            if once_id < self.once_count {
                self.decode_once_stack(bytes, once_id, emit);
            }
        }
    }

    /// Appends string `id` (`0..multi_count + once_count`) to `out`.
    #[inline]
    pub fn push_into(&self, bytes: &[u8], id: usize, out: &mut String) {
        self.with_decoded(bytes, id, |cids| {
            for &cid in cids {
                out.push(self.char_at(bytes, cid as usize));
            }
        });
    }

    #[inline]
    pub fn eq_str(&self, bytes: &[u8], id: usize, target: &str) -> bool {
        let mut matched = false;
        self.with_decoded(bytes, id, |cids| {
            matched = cids
                .iter()
                .map(|&cid| self.char_at(bytes, cid as usize))
                .eq(target.chars());
        });
        matched
    }

    #[inline]
    pub fn has_ascii_digit(&self, bytes: &[u8], id: usize) -> bool {
        let mut found = false;
        self.with_decoded(bytes, id, |cids| {
            found = cids
                .iter()
                .any(|&cid| self.char_at(bytes, cid as usize).is_ascii_digit());
        });
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string_pool_roundtrip_multi_and_once() {
        let multi: Vec<String> = (0..100).map(|i| format!("東京大学第{i}学部")).collect();
        let once: Vec<String> = (0..100)
            .map(|i| {
                if i % 7 == 0 {
                    "漢".repeat(120)
                } else if i % 3 == 0 {
                    format!("日本語辞書テスト{i}")
                } else {
                    format!("変換候補確認{i}番")
                }
            })
            .collect();
        let m_refs: Vec<&str> = multi.iter().map(String::as_str).collect();
        let o_refs: Vec<&str> = once.iter().map(String::as_str).collect();
        let sec = encode(&m_refs, &o_refs).unwrap();
        let pool = StringPool::parse(&sec, 0, sec.len()).unwrap();
        assert_eq!(pool.multi_count, multi.len());
        assert_eq!(pool.once_count, once.len());
        for (i, want) in multi.iter().enumerate() {
            let mut got = String::new();
            pool.push_into(&sec, i, &mut got);
            assert_eq!(&got, want, "multi {i}");
            assert!(pool.eq_str(&sec, i, want));
            assert_eq!(
                pool.has_ascii_digit(&sec, i),
                want.bytes().any(|b| b.is_ascii_digit())
            );
        }
        for (i, want) in once.iter().enumerate() {
            let id = multi.len() + i;
            let mut got = String::new();
            pool.push_into(&sec, id, &mut got);
            assert_eq!(&got, want, "once {i}");
            assert!(pool.eq_str(&sec, id, want));
            assert_eq!(
                pool.has_ascii_digit(&sec, id),
                want.bytes().any(|b| b.is_ascii_digit())
            );
        }
    }
}
