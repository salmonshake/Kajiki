//! Binary dictionary format (`kajiki.dic`, v5).
//!
//! Layout (all integers little-endian):
//! - header: magic (8) | version u32 | section_count u32
//! - section table: section_count x { tag [u8; 4] | offset u64 | len u64 }
//! - sections, each aligned to 8 bytes:
//!   - `KEYS`: 2-level MARISA Patricia LOUDS trie on order-preserving 1B/2B readings -> `key_id`
//!   - `POSP`: count u32 | count x (lid u16 | rid u16), sorted by entry frequency descending
//!   - `ENTR`: Huffman-coded bitstream of entry groups ordered by `key_id`, indexed by
//!     Elias-Fano bit offsets and a unary `once_id` bitvector.
//!     [`Dictionary`] hands out a 32-bit tail:
//!     - bits 0..20: `str_id` (`0` = empty, `1..=multi_count` = MULTI, `multi_count+1..` = ONCE)
//!     - bits 20..23: `pfx` (0..=7 reading prefix chars)
//!     - bits 23..27: `sfx` (0..=15 reading suffix chars)
//!     - bit 27: `pk` (1 = katakana prefix, 0 = hiragana prefix)
//!     - bit 28: `sk` (1 = katakana suffix, 0 = hiragana suffix)
//!     - bits 29..31: `kind` (`0` = stored, `1` = reading, `2` = katakana)
//!     - bit 31: `last` (1 = last entry in group)
//!   - `STRS`: split MULTI (2-tier sorted) + ONCE (key_id-ordered, win=4) front-coded B=32
//!     blocks sharing a canonical Huffman char decoder (see `strings.rs`)
//!   - `CONN`: column-clustered 2-level bitmap + bit-packed exception matrix (see `connection.rs`)
//!   - `POSC`: count u32 | u8[count] (PosClass)
//!   - `POSN`: front-coded B=16 POS name table
//!   - `SYMB`: optional symbol/emoji/emoticon table (see `symbols.rs`)
//!   - `SEGB`, `COLL`, `BDRY`: optional segmenter, collocation, and boundary penalty sections
//!   - `SUMS`: optional whole-file checksum (always the last section)

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Arc, OnceLock};

use fst::Set;
use rayon::slice::ParallelSliceMut;

use crate::bits::{
    BitReader, BitVecMeta, BitWriter, EliasFanoMeta, HuffDecoder, HuffEncoder,
    encode_bitvec_stride, encode_elias_fano_stride, read_u16, read_u32, read_u64,
};
use crate::boundary::PenaltyTable;
use crate::connection::{self, ConnectionView};
use crate::error::{DictError, Result};
use crate::keys::{self, Kana2Cache, KeysTrie};
use crate::mozc::{ConnectionMatrix, RawEntry};
use crate::pos::PosClass;
use crate::segmenter::BoundaryTable;
use crate::strings::{self, StringPool};

pub const MAGIC: [u8; 8] = *b"RMZCDIC\0";
pub const VERSION: u32 = 5;

const TAG_KEYS: [u8; 4] = *b"KEYS";
const TAG_POSP: [u8; 4] = *b"POSP";
const TAG_ENTR: [u8; 4] = *b"ENTR";
const TAG_STRS: [u8; 4] = *b"STRS";
const TAG_CONN: [u8; 4] = *b"CONN";
const TAG_POSC: [u8; 4] = *b"POSC";
const TAG_POSN: [u8; 4] = *b"POSN";
/// Optional: bunsetsu boundary bits (size u32 | R u32 | C u32 | row_class[size] u16 | col_class[size] u16 | bits).
const TAG_SEGB: [u8; 4] = *b"SEGB";
/// Optional: collocations (fst::Set of strings).
const TAG_COLL: [u8; 4] = *b"COLL";
/// Optional: boundary.def prefix/suffix penalties (count u32 | prefix u16[count] | suffix u16[count]).
const TAG_BDRY: [u8; 4] = *b"BDRY";
const TAG_LEXB: [u8; 4] = *b"LEXB";
/// Optional: symbols / emoji / emoticons (see [`crate::symbols`]).
const TAG_SYMB: [u8; 4] = *b"SYMB";
/// Optional: typing model costs (see [`crate::typing`]).
const TAG_TYPO: [u8; 4] = *b"TYPO";
/// Optional: Mozc zero-query table (see [`crate::zero_query`]).
const TAG_ZQRY: [u8; 4] = *b"ZQRY";
/// Optional: whole-file checksum (`file_checksum`, u64 LE) over the file with this
/// section's 8 bytes read as zero. Always the last section.
const TAG_SUMS: [u8; 4] = *b"SUMS";
const HEADER_SIZE: usize = 16;
const SECTION_ENTRY_SIZE: usize = 20;

const KIND_STORED: u32 = 0;
const KIND_READING: u32 = 1;
const KIND_KATAKANA: u32 = 2;
const LAST_IN_GROUP_BIT: u32 = 1 << 31;

const STR_ID_BITS: u32 = 20;
const STR_ID_MASK: u32 = (1 << STR_ID_BITS) - 1;
const PFX_SHIFT: u32 = 20;
const SFX_SHIFT: u32 = 23;
const PK_SHIFT: u32 = 27;
const SK_SHIFT: u32 = 28;
const MAX_PFX: usize = 7;
const MAX_SFX: usize = 15;

const SUB_READING: u16 = 0;
const SUB_KATAKANA: u16 = 1;
const SUB_EMPTY: u16 = 2;
const SUB_ONCE: u16 = 3;
const SUB_SAME_STR: u16 = 4;
const SUB_HOT0_MULTI: u16 = 5;
const SUB_HOT1_MULTI: u16 = 6;
const SUB_COLD_MULTI: u16 = 7;

const HOT0_MULTI_CAP: usize = 1024;
const HOT1_MULTI_CAP: usize = 8192;
const PAIR_DIRECT_SYMS: usize = 1023;
const PAIR_ESC_SYM: usize = 1023;
const PAIR_BASE_CAP: usize = 512;
const COST_FIRST_SHIFT: u32 = 5;
const COST_FIRST_MAX_HI: usize = 1024;
const COST_DELTA_SYMS: usize = 28;
const ENTR_HEADER: usize = 48;
const POSN_BLOCK: usize = 16;

/// A dictionary entry as returned by lookups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token<'a> {
    pub index: u32,
    pub lid: u16,
    pub rid: u16,
    pub cost: i16,
    pub surface: Cow<'a, str>,
}

/// Entry metadata decoded without allocating its surface string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryMeta {
    pub index: u32,
    pub lid: u16,
    pub rid: u16,
    pub cost: i16,
    pub tail: u32,
}

impl EntryMeta {
    /// Returns true if the surface is stored in the string pool (not equal to the
    /// reading or its katakana form).
    #[inline]
    pub fn is_stored(self) -> bool {
        ((self.tail >> 29) & 0x3) == KIND_STORED
    }

    /// Returns true if the surface equals the reading verbatim.
    #[inline]
    pub fn is_reading(self) -> bool {
        ((self.tail >> 29) & 0x3) == KIND_READING
    }
}

/// One reading that is a prefix of the searched input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrefixMatch {
    /// Length of the matched prefix in bytes of the input.
    pub len: usize,
    pub first: u32,
    pub count: u32,
}

/// Backing bytes of a dictionary.
pub enum Storage {
    Owned(Vec<u8>),
    Mapped(memmap2::Mmap),
}

impl AsRef<[u8]> for Storage {
    fn as_ref(&self) -> &[u8] {
        match self {
            Storage::Owned(v) => v,
            Storage::Mapped(m) => m,
        }
    }
}

/// A byte range of a shared storage, used as the backing data of `COLL`.
#[derive(Clone)]
pub struct SectionBytes {
    data: Arc<Storage>,
    range: Range<usize>,
}

impl AsRef<[u8]> for SectionBytes {
    fn as_ref(&self) -> &[u8] {
        &self.data.as_ref().as_ref()[self.range.clone()]
    }
}

fn format_err(msg: impl Into<String>) -> DictError {
    DictError::Format(msg.into())
}

/// 64-bit checksum of `bytes` with `hole` (8 bytes at an 8-aligned offset)
/// read as zeros. Not cryptographic: it catches corruption, not tampering.
fn file_checksum(bytes: &[u8], hole: usize) -> u64 {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut h: u64 = 0x5245_4D4F_5A43_5355 ^ (bytes.len() as u64);
    let (chunks, tail_bytes) = bytes.as_chunks::<8>();
    for (i, chunk) in chunks.iter().enumerate() {
        let o = i * 8;
        let w = if o == hole {
            0
        } else {
            u64::from_le_bytes(*chunk)
        };
        h = (h ^ w).wrapping_mul(K).rotate_left(29);
    }
    if !tail_bytes.is_empty() {
        let mut chunk = [0u8; 8];
        chunk[..tail_bytes.len()].copy_from_slice(tail_bytes);
        let w = u64::from_le_bytes(chunk);
        h = (h ^ w).wrapping_mul(K).rotate_left(29);
    }
    h ^= h >> 32;
    h = h.wrapping_mul(0xD6E8_FEB8_6659_FD93);
    h ^= h >> 32;
    h
}

#[inline]
fn hiragana_char_to_katakana(c: char) -> char {
    match c {
        '\u{3041}'..='\u{3096}' => char::from_u32(c as u32 + 0x60).unwrap_or(c),
        'ゝ' => 'ヽ',
        'ゞ' => 'ヾ',
        _ => c,
    }
}

fn hiragana_to_katakana_into(s: &str, out: &mut String) {
    out.reserve(s.len());
    for c in s.chars() {
        out.push(hiragana_char_to_katakana(c));
    }
}

fn hiragana_to_katakana(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    hiragana_to_katakana_into(s, &mut out);
    out
}

#[inline]
fn bits_for(max: u64) -> u32 {
    64 - max.leading_zeros()
}

#[inline]
fn zigzag_encode(v: i32) -> u32 {
    ((v << 1) ^ (v >> 31)) as u32
}

#[inline(always)]
fn zigzag_decode(z: u32) -> i32 {
    ((z >> 1) as i32) ^ -((z & 1) as i32)
}

#[inline]
fn pack_flag(subkind: u16, pfx: u16, sfx: u16, pk: bool, sk: bool, same_pair: bool) -> u16 {
    (subkind & 0x7)
        | ((pfx & 0x7) << 3)
        | ((sfx & 0xF) << 6)
        | (u16::from(pk) << 10)
        | (u16::from(sk) << 11)
        | (u16::from(same_pair) << 12)
}

/// Decoded `ENTR` tables kept on [`Dictionary`] for zero-allocation group decoding.
struct EntrySection {
    entry_count: usize,
    key_count: usize,
    multi_count: u32,
    hot0_count: u32,
    hot1_end: u32,
    pair_bits: u32,
    hot0_bits: u32,
    hot1_bits: u32,
    cold_bits: u32,
    cost_first_esc: u16,
    flag_first_table: Vec<u16>,
    flag_rest_table: Vec<u16>,
    pair_base_cost: Vec<i16>,
    flag_first_huff: HuffDecoder,
    flag_rest_huff: HuffDecoder,
    pair_huff: HuffDecoder,
    cost_first_huff: HuffDecoder,
    cost_delta_huff: HuffDecoder,
    group_offsets: EliasFanoMeta,
    once_bv: BitVecMeta,
    stream: Range<usize>,
}

impl EntrySection {
    fn parse(bytes: &[u8], start: usize, end: usize) -> Result<Self> {
        if start + ENTR_HEADER > end || end > bytes.len() {
            return Err(format_err("entry section size"));
        }
        let entry_count = read_u32(bytes, start) as usize;
        let key_count = read_u32(bytes, start + 4) as usize;
        let multi_count = read_u32(bytes, start + 8);
        let hot0_count = read_u32(bytes, start + 12);
        let hot1_end = read_u32(bytes, start + 16);
        let stream_len = read_u32(bytes, start + 20) as usize;
        let flag_first_len = read_u16(bytes, start + 24) as usize;
        let pair_base_len = read_u16(bytes, start + 26) as usize;
        let cost_first_esc = read_u16(bytes, start + 28);
        let pair_bits = u32::from(bytes[start + 30]);
        let hot0_bits = u32::from(bytes[start + 31]);
        let hot1_bits = u32::from(bytes[start + 32]);
        let cold_bits = u32::from(bytes[start + 33]);
        let flag_rest_len = read_u16(bytes, start + 34) as usize;
        if hot0_count > hot1_end
            || hot1_end > multi_count
            || pair_bits > 16
            || hot0_bits > 20
            || hot1_bits > 20
            || cold_bits > 20
            || pair_base_len == 0
            || stream_len < 8
        {
            return Err(format_err("entry section invalid header"));
        }

        let mut at = start + ENTR_HEADER;
        let ff_end = at
            .checked_add(flag_first_len * 2)
            .filter(|&e| e <= end)
            .ok_or_else(|| format_err("entry flag_first table truncated"))?;
        let mut flag_first_table = Vec::with_capacity(flag_first_len);
        for i in 0..flag_first_len {
            flag_first_table.push(read_u16(bytes, at + i * 2));
        }
        at = ff_end;

        let fr_end = at
            .checked_add(flag_rest_len * 2)
            .filter(|&e| e <= end)
            .ok_or_else(|| format_err("entry flag_rest table truncated"))?;
        let mut flag_rest_table = Vec::with_capacity(flag_rest_len);
        for i in 0..flag_rest_len {
            flag_rest_table.push(read_u16(bytes, at + i * 2));
        }
        at = fr_end;

        let pb_end = at
            .checked_add(pair_base_len * 2)
            .filter(|&e| e <= end)
            .ok_or_else(|| format_err("entry pair_base truncated"))?;
        let mut pair_base_cost = Vec::with_capacity(pair_base_len);
        for i in 0..pair_base_len {
            pair_base_cost.push(read_u16(bytes, at + i * 2) as i16);
        }
        at = pb_end;

        let (flag_first_huff, next) = HuffDecoder::parse(bytes, at, end)?;
        at = next;
        let (flag_rest_huff, next) = HuffDecoder::parse(bytes, at, end)?;
        at = next;
        let (pair_huff, next) = HuffDecoder::parse(bytes, at, end)?;
        at = next;
        let (cost_first_huff, next) = HuffDecoder::parse(bytes, at, end)?;
        at = next;
        let (cost_delta_huff, next) = HuffDecoder::parse(bytes, at, end)?;
        at = next;
        let (group_offsets, next) = EliasFanoMeta::parse(bytes, at, end)?;
        at = next;
        if group_offsets.count != key_count + 1 {
            return Err(format_err("entry group_offsets count mismatch"));
        }
        let (once_bv, next) = BitVecMeta::parse(bytes, at, end)?;
        at = next;

        let stream_end = at
            .checked_add(stream_len)
            .ok_or_else(|| format_err("entry stream overflow"))?;
        if stream_end != end {
            return Err(format_err("entry section size"));
        }

        Ok(EntrySection {
            entry_count,
            key_count,
            multi_count,
            hot0_count,
            hot1_end,
            pair_bits,
            hot0_bits,
            hot1_bits,
            cold_bits,
            cost_first_esc,
            flag_first_table,
            flag_rest_table,
            pair_base_cost,
            flag_first_huff,
            flag_rest_huff,
            pair_huff,
            cost_first_huff,
            cost_delta_huff,
            group_offsets,
            once_bv,
            stream: at..stream_end,
        })
    }
}

/// Handle for decoding entry groups from the compressed `ENTR` bitstream.
#[derive(Clone, Copy)]
pub struct EntryTable<'a> {
    bytes: &'a [u8],
    sec: &'a EntrySection,
}

impl<'a> EntryTable<'a> {
    #[inline]
    pub fn len(&self) -> usize {
        self.sec.entry_count
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.sec.entry_count == 0
    }

    /// Internal-iteration decoder for group `key_id` (keeps bit-buffer & delta state in
    /// registers). Stops early when `f` returns `false`.
    #[inline]
    pub fn for_each_in_group_while(self, key_id: usize, mut f: impl FnMut(u16, i16, u32) -> bool) {
        let sec = self.sec;
        if key_id >= sec.key_count {
            return;
        }
        let bytes = self.bytes;
        let (start_bit, end_bit) = sec.group_offsets.get_pair(bytes, key_id);
        let end_bit = end_bit as usize;
        if start_bit as usize >= end_bit {
            return;
        }
        let stream = &bytes[sec.stream.clone()];
        let mut r = BitReader::new(stream, start_bit as usize);
        let mut is_first = true;
        let mut prev_pair = 0u16;
        let mut prev_cost = 0i32;
        let mut prev_str_id = 0u32;
        let mut cur_once = u32::MAX;

        while r.pos() < end_bit {
            r.ensure(30);
            let (fl, pair, cost_i32) = if is_first {
                is_first = false;
                let f_sym = sec.flag_first_huff.decode_buffered(&mut r) as usize;
                let fl = sec.flag_first_table[f_sym];
                let ps = sec.pair_huff.decode_buffered(&mut r) as usize;
                let pair = if ps < PAIR_DIRECT_SYMS {
                    ps as u16
                } else {
                    r.ensure(16);
                    r.read_bits_buffered(sec.pair_bits) as u16
                };
                prev_pair = pair;
                r.ensure(20);
                let hi = sec.cost_first_huff.decode_buffered(&mut r);
                let cost_i32 = if hi < sec.cost_first_esc {
                    let lo = r.read_bits_buffered(COST_FIRST_SHIFT) as u32;
                    let zz = (u32::from(hi) << COST_FIRST_SHIFT) | lo;
                    let base_idx = (pair as usize).min(sec.pair_base_cost.len() - 1);
                    let base = i32::from(sec.pair_base_cost[base_idx]);
                    base + zigzag_decode(zz)
                } else {
                    r.ensure(16);
                    r.read_bits_buffered(16) as i16 as i32
                };
                (fl, pair, cost_i32)
            } else {
                let f_sym = sec.flag_rest_huff.decode_buffered(&mut r) as usize;
                let fl = sec.flag_rest_table[f_sym];
                let pair = if (fl & (1 << 12)) == 0 {
                    let ps = sec.pair_huff.decode_buffered(&mut r) as usize;
                    let p = if ps < PAIR_DIRECT_SYMS {
                        ps as u16
                    } else {
                        r.ensure(16);
                        r.read_bits_buffered(sec.pair_bits) as u16
                    };
                    prev_pair = p;
                    p
                } else {
                    prev_pair
                };
                r.ensure(30);
                let cs = sec.cost_delta_huff.decode_buffered(&mut r);
                let d = if cs < 16 {
                    i32::from(cs)
                } else {
                    let extra_bits = u32::from(cs) - 12;
                    (1i32 << extra_bits) | r.read_bits_buffered(extra_bits) as i32
                };
                (fl, pair, prev_cost + d)
            };
            let subkind = fl & 0x7;
            prev_cost = cost_i32;

            let mut tail = match subkind {
                SUB_READING => KIND_READING << 29,
                SUB_KATAKANA => KIND_KATAKANA << 29,
                _ => {
                    let str_id = match subkind {
                        SUB_EMPTY => 0u32,
                        SUB_ONCE => {
                            if cur_once == u32::MAX {
                                cur_once = if key_id == 0 {
                                    0
                                } else {
                                    (sec.once_bv.select0(bytes, key_id - 1) + 1 - key_id) as u32
                                };
                            }
                            let id = 1 + sec.multi_count + cur_once;
                            cur_once += 1;
                            prev_str_id = id;
                            id
                        }
                        SUB_SAME_STR => prev_str_id,
                        SUB_HOT0_MULTI => {
                            r.ensure(sec.hot0_bits);
                            let id = 1 + r.read_bits_buffered(sec.hot0_bits) as u32;
                            prev_str_id = id;
                            id
                        }
                        SUB_HOT1_MULTI => {
                            r.ensure(sec.hot1_bits);
                            let id =
                                1 + sec.hot0_count + r.read_bits_buffered(sec.hot1_bits) as u32;
                            prev_str_id = id;
                            id
                        }
                        _ => {
                            r.ensure(sec.cold_bits);
                            let id = 1 + sec.hot1_end + r.read_bits_buffered(sec.cold_bits) as u32;
                            prev_str_id = id;
                            id
                        }
                    };
                    let pfx = u32::from((fl >> 3) & 0x7);
                    let sfx = u32::from((fl >> 6) & 0xF);
                    let pk = u32::from((fl >> 10) & 0x1);
                    let sk = u32::from((fl >> 11) & 0x1);
                    (str_id & STR_ID_MASK)
                        | (pfx << PFX_SHIFT)
                        | (sfx << SFX_SHIFT)
                        | (pk << PK_SHIFT)
                        | (sk << SK_SHIFT)
                }
            };
            if r.pos() >= end_bit {
                tail |= LAST_IN_GROUP_BIT;
            }
            if !f(pair, cost_i32 as i16, tail) {
                break;
            }
        }
    }

    /// Internal-iteration decoder for group `key_id` (keeps bit-buffer & delta state in registers).
    #[inline]
    pub fn for_each_in_group(self, key_id: usize, mut f: impl FnMut(u16, i16, u32)) {
        self.for_each_in_group_while(key_id, |pair, cost, tail| {
            f(pair, cost, tail);
            true
        });
    }

    /// Decodes all `(pair_idx, cost, tail)` records in the reading group `key_id`.
    #[inline]
    pub fn group(self, key_id: usize) -> impl Iterator<Item = (u16, i16, u32)> + 'a {
        let sec = self.sec;
        let bytes = self.bytes;
        let (start_bit, end_bit) = if key_id < sec.key_count {
            let (s, e) = sec.group_offsets.get_pair(bytes, key_id);
            (s as usize, e as usize)
        } else {
            (0, 0)
        };
        let stream = &bytes[sec.stream.clone()];
        let mut r = BitReader::new(stream, start_bit);
        let mut is_first = true;
        let mut prev_pair = 0u16;
        let mut prev_cost = 0i32;
        let mut prev_str_id = 0u32;
        let mut cur_once: Option<u32> = None;

        std::iter::from_fn(move || {
            if r.pos() >= end_bit {
                return None;
            }
            let (f, pair, cost_i32) = if is_first {
                is_first = false;
                let f_sym = sec.flag_first_huff.decode(&mut r) as usize;
                let f = sec.flag_first_table.get(f_sym).copied().unwrap_or(0);
                let ps = sec.pair_huff.decode(&mut r) as usize;
                let pair = if ps < PAIR_DIRECT_SYMS {
                    ps as u16
                } else {
                    r.read_bits(sec.pair_bits) as u16
                };
                prev_pair = pair;
                let hi = sec.cost_first_huff.decode(&mut r);
                let cost_i32 = if hi < sec.cost_first_esc {
                    let lo = r.read_bits(COST_FIRST_SHIFT) as u32;
                    let zz = (u32::from(hi) << COST_FIRST_SHIFT) | lo;
                    let base_idx = (pair as usize).min(sec.pair_base_cost.len() - 1);
                    let base = i32::from(sec.pair_base_cost[base_idx]);
                    base + zigzag_decode(zz)
                } else {
                    r.read_bits(16) as i16 as i32
                };
                (f, pair, cost_i32)
            } else {
                let f_sym = sec.flag_rest_huff.decode(&mut r) as usize;
                let f = sec.flag_rest_table.get(f_sym).copied().unwrap_or(0);
                let pair = if (f & (1 << 12)) == 0 {
                    let ps = sec.pair_huff.decode(&mut r) as usize;
                    let p = if ps < PAIR_DIRECT_SYMS {
                        ps as u16
                    } else {
                        r.read_bits(sec.pair_bits) as u16
                    };
                    prev_pair = p;
                    p
                } else {
                    prev_pair
                };
                let cs = sec.cost_delta_huff.decode(&mut r);
                let d = if cs < 16 {
                    i32::from(cs)
                } else {
                    let extra_bits = u32::from(cs) - 12;
                    (1i32 << extra_bits) | r.read_bits(extra_bits) as i32
                };
                (f, pair, prev_cost + d)
            };
            let subkind = f & 0x7;
            prev_cost = cost_i32;

            let mut tail = match subkind {
                SUB_READING => KIND_READING << 29,
                SUB_KATAKANA => KIND_KATAKANA << 29,
                _ => {
                    let str_id = match subkind {
                        SUB_EMPTY => 0u32,
                        SUB_ONCE => {
                            let next_once = match cur_once {
                                Some(v) => v,
                                None => {
                                    if key_id == 0 {
                                        0
                                    } else {
                                        (sec.once_bv.select0(bytes, key_id - 1) + 1 - key_id) as u32
                                    }
                                }
                            };
                            cur_once = Some(next_once + 1);
                            let id = 1 + sec.multi_count + next_once;
                            prev_str_id = id;
                            id
                        }
                        SUB_SAME_STR => prev_str_id,
                        SUB_HOT0_MULTI => {
                            let id = 1 + r.read_bits(sec.hot0_bits) as u32;
                            prev_str_id = id;
                            id
                        }
                        SUB_HOT1_MULTI => {
                            let id = 1 + sec.hot0_count + r.read_bits(sec.hot1_bits) as u32;
                            prev_str_id = id;
                            id
                        }
                        _ => {
                            let id = 1 + sec.hot1_end + r.read_bits(sec.cold_bits) as u32;
                            prev_str_id = id;
                            id
                        }
                    };
                    let pfx = u32::from((f >> 3) & 0x7);
                    let sfx = u32::from((f >> 6) & 0xF);
                    let pk = u32::from((f >> 10) & 0x1);
                    let sk = u32::from((f >> 11) & 0x1);
                    (str_id & STR_ID_MASK)
                        | (pfx << PFX_SHIFT)
                        | (sfx << SFX_SHIFT)
                        | (pk << PK_SHIFT)
                        | (sk << SK_SHIFT)
                }
            };
            if r.pos() >= end_bit {
                tail |= LAST_IN_GROUP_BIT;
            }
            Some((pair, cost_i32 as i16, tail))
        })
    }
}

/// Splits a surface relative to `reading` into `(kind, middle_slice, pfx, sfx, pk, sk)`.
fn split_surface<'a>(reading: &str, surface: &'a str) -> (u32, &'a str, u8, u8, bool, bool) {
    if surface == reading {
        return (KIND_READING, "", 0, 0, false, false);
    }
    let rk = hiragana_to_katakana(reading);
    if surface == rk {
        return (KIND_KATAKANA, "", 0, 0, false, false);
    }
    let surf_chars: Vec<(usize, char)> = surface.char_indices().collect();
    let r_chars: Vec<char> = reading.chars().collect();
    let rk_chars: Vec<char> = rk.chars().collect();
    let sl = surf_chars.len();
    let rl = r_chars.len();

    let mut best_score = (0usize, 0i32, 0i32);
    let mut best = (0usize, 0usize, false, false);

    for pk in [false, true] {
        let rp = if pk { &rk_chars } else { &r_chars };
        for sk in [false, true] {
            let rs = if sk { &rk_chars } else { &r_chars };
            for pfx_first in [false, true] {
                let (p, s) = if pfx_first {
                    let lp = MAX_PFX.min(sl).min(rl);
                    let mut p = 0;
                    while p < lp && surf_chars[p].1 == rp[p] {
                        p += 1;
                    }
                    let ls = MAX_SFX.min(sl - p).min(rl - p);
                    let mut s = 0;
                    while s < ls && surf_chars[sl - 1 - s].1 == rs[rl - 1 - s] {
                        s += 1;
                    }
                    (p, s)
                } else {
                    let ls = MAX_SFX.min(sl).min(rl);
                    let mut s = 0;
                    while s < ls && surf_chars[sl - 1 - s].1 == rs[rl - 1 - s] {
                        s += 1;
                    }
                    let lp = MAX_PFX.min(sl - s).min(rl - s);
                    let mut p = 0;
                    while p < lp && surf_chars[p].1 == rp[p] {
                        p += 1;
                    }
                    (p, s)
                };
                let score = (p + s, -(i32::from(pk) + i32::from(sk)), -(p as i32));
                if score > best_score {
                    best_score = score;
                    best = (p, s, pk, sk);
                }
            }
        }
    }

    let (p, s, pk, sk) = best;
    let start_byte = if p < sl {
        surf_chars[p].0
    } else {
        surface.len()
    };
    let end_byte = if s == 0 {
        surface.len()
    } else if sl >= s {
        surf_chars[sl - s].0
    } else {
        start_byte
    };
    let head = if start_byte <= end_byte {
        &surface[start_byte..end_byte]
    } else {
        ""
    };
    (KIND_STORED, head, p as u8, s as u8, pk, sk)
}

#[inline]
fn reading_prefix_slice(reading: &str, pfx: usize) -> &str {
    if pfx == 0 {
        return "";
    }
    match reading.char_indices().nth(pfx) {
        Some((i, _)) => &reading[..i],
        None => reading,
    }
}

#[inline]
fn reading_suffix_slice(reading: &str, sfx: usize) -> &str {
    if sfx == 0 {
        return "";
    }
    match reading.char_indices().rev().nth(sfx - 1) {
        Some((i, _)) => &reading[i..],
        None => reading,
    }
}

/// Front-coded `POSN` section (blocks of 16 names).
fn encode_posn(names: &[String]) -> Vec<u8> {
    let count = names.len();
    let num_blocks = count.div_ceil(POSN_BLOCK);
    let mut block_offs: Vec<u32> = Vec::with_capacity(num_blocks + 1);
    let mut body: Vec<u8> = Vec::new();
    for (i, name) in names.iter().enumerate() {
        let nb = name.as_bytes();
        let lcp = if i % POSN_BLOCK == 0 {
            block_offs.push(body.len() as u32);
            0
        } else {
            let pb = names[i - 1].as_bytes();
            let mut k = pb.iter().zip(nb).take_while(|(a, b)| a == b).count();
            // Ensure `k` is a UTF-8 char boundary.
            while k > 0 && !name.is_char_boundary(k) {
                k -= 1;
            }
            k.min(255)
        };
        let rem = &nb[lcp..];
        let rem_len = rem.len();
        body.push(lcp as u8);
        if rem_len < 255 {
            body.push(rem_len as u8);
        } else {
            body.push(255);
            body.extend_from_slice(&(rem_len as u16).to_le_bytes());
        }
        body.extend_from_slice(rem);
    }
    block_offs.push(body.len() as u32);

    let mut out = Vec::with_capacity(4 + block_offs.len() * 4 + body.len());
    out.extend_from_slice(&(count as u32).to_le_bytes());
    for &o in &block_offs {
        out.extend_from_slice(&o.to_le_bytes());
    }
    out.extend_from_slice(&body);
    out
}

struct Segb {
    size: usize,
    col_classes: usize,
    row_class: Range<usize>,
    col_class: Range<usize>,
    bits: Range<usize>,
}

fn encode_segb(table: &BoundaryTable) -> Vec<u8> {
    let size = table.size;
    let words = size.div_ceil(64);
    let mut row_map: HashMap<Vec<u64>, u16> = HashMap::new();
    let mut row_reps: Vec<u16> = Vec::new();
    let mut row_class: Vec<u16> = Vec::with_capacity(size);
    let mut buf = vec![0u64; words];

    for r in 0..size {
        buf.fill(0);
        for l in 0..size {
            if table.get(r as u16, l as u16) {
                buf[l / 64] |= 1u64 << (l % 64);
            }
        }
        let rc = match row_map.get(&buf) {
            Some(&c) => c,
            None => {
                let c = row_reps.len() as u16;
                row_reps.push(r as u16);
                row_map.insert(buf.clone(), c);
                c
            }
        };
        row_class.push(rc);
    }

    let mut col_map: HashMap<Vec<u64>, u16> = HashMap::new();
    let mut col_reps: Vec<u16> = Vec::new();
    let mut col_class: Vec<u16> = Vec::with_capacity(size);
    for l in 0..size {
        buf.fill(0);
        for r in 0..size {
            if table.get(r as u16, l as u16) {
                buf[r / 64] |= 1u64 << (r % 64);
            }
        }
        let cc = match col_map.get(&buf) {
            Some(&c) => c,
            None => {
                let c = col_reps.len() as u16;
                col_reps.push(l as u16);
                col_map.insert(buf.clone(), c);
                c
            }
        };
        col_class.push(cc);
    }

    let r_classes = row_reps.len();
    let c_classes = col_reps.len();
    let bit_bytes = (r_classes * c_classes).div_ceil(8);
    let mut segb = Vec::with_capacity(12 + size * 4 + bit_bytes);
    segb.extend_from_slice(&(size as u32).to_le_bytes());
    segb.extend_from_slice(&(r_classes as u32).to_le_bytes());
    segb.extend_from_slice(&(c_classes as u32).to_le_bytes());
    for rc in row_class {
        segb.extend_from_slice(&rc.to_le_bytes());
    }
    for cc in col_class {
        segb.extend_from_slice(&cc.to_le_bytes());
    }
    let bits_start = segb.len();
    segb.resize(bits_start + bit_bytes, 0);
    for (rc, &rep_r) in row_reps.iter().enumerate() {
        for (cc, &rep_l) in col_reps.iter().enumerate() {
            if table.get(rep_r, rep_l) {
                let bit = rc * c_classes + cc;
                segb[bits_start + bit / 8] |= 1 << (bit % 8);
            }
        }
    }
    segb
}

#[inline]
fn coll_char_hash(c: char) -> usize {
    ((c as u32).wrapping_mul(0x9E37_79B9) >> 22) as usize
}

fn build_collocation_first_char_filter(set: &Set<SectionBytes>) -> [u64; 16] {
    let mut bits = [0u64; 16];
    let fst = set.as_fst();
    let root = fst.root();
    for t0 in root.transitions() {
        let b0 = t0.inp;
        if b0 < 0x80 {
            let h = coll_char_hash(b0 as char);
            bits[h >> 6] |= 1u64 << (h & 63);
        } else if (b0 & 0xE0) == 0xC0 {
            let n1 = fst.node(t0.addr);
            for t1 in n1.transitions() {
                if let Ok(s) = std::str::from_utf8(&[b0, t1.inp])
                    && let Some(c) = s.chars().next()
                {
                    let h = coll_char_hash(c);
                    bits[h >> 6] |= 1u64 << (h & 63);
                }
            }
        } else if (b0 & 0xF0) == 0xE0 {
            let n1 = fst.node(t0.addr);
            for t1 in n1.transitions() {
                let n2 = fst.node(t1.addr);
                for t2 in n2.transitions() {
                    if let Ok(s) = std::str::from_utf8(&[b0, t1.inp, t2.inp])
                        && let Some(c) = s.chars().next()
                    {
                        let h = coll_char_hash(c);
                        bits[h >> 6] |= 1u64 << (h & 63);
                    }
                }
            }
        } else if (b0 & 0xF8) == 0xF0 {
            let n1 = fst.node(t0.addr);
            for t1 in n1.transitions() {
                let n2 = fst.node(t1.addr);
                for t2 in n2.transitions() {
                    let n3 = fst.node(t2.addr);
                    for t3 in n3.transitions() {
                        if let Ok(s) = std::str::from_utf8(&[b0, t1.inp, t2.inp, t3.inp])
                            && let Some(c) = s.chars().next()
                        {
                            let h = coll_char_hash(c);
                            bits[h >> 6] |= 1u64 << (h & 63);
                        }
                    }
                }
            }
        }
    }
    bits
}

/// Read-only dictionary over an owned buffer or a memory map.
pub struct Dictionary {
    data: Arc<Storage>,
    keys: KeysTrie,
    posp: Range<usize>,
    entr: EntrySection,
    strs: StringPool,
    conn: ConnectionView,
    posc: Range<usize>,
    posn_count: usize,
    posn_block_offs: Range<usize>,
    posn_body: Range<usize>,
    posn_cache: OnceLock<(Vec<u32>, String)>,
    /// Class-compressed segmenter rules, when present.
    segb: Option<Segb>,
    collocations: Option<Set<SectionBytes>>,
    /// 1024-bit Bloom filter over the first `char` of every collocation in `COLL`.
    coll_first_chars: [u64; 16],
    /// (count, payload range) when the dictionary carries boundary.def penalties.
    bdry: Option<(usize, Range<usize>)>,
    /// Compact open-addressed lexical stem-bigram table, when present.
    lexb: Option<crate::lex::LexBigramTable>,
    /// Symbol / emoji / emoticon table, when present.
    symb: Option<crate::symbols::SymbolTable>,
    /// Typing model costs, when present.
    typo: Option<crate::typing::TypingModel>,
    /// Mozc zero-query table, when present.
    zqry: Option<crate::zero_query::ZeroQueryTable>,
}

impl Dictionary {
    /// Memory-maps a dictionary file.
    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Self> {
        let file = std::fs::File::open(path)?;
        // SAFETY: the map is read-only. The dictionary file is written once by the
        // compiler and is not modified while an IME process has it open.
        let map = unsafe { memmap2::Mmap::map(&file)? };
        Self::from_storage(Storage::Mapped(map))
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        Self::from_storage(Storage::Owned(bytes))
    }

    pub fn from_storage(storage: Storage) -> Result<Self> {
        let data = Arc::new(storage);
        let b: &[u8] = data.as_ref().as_ref();
        if b.len() < HEADER_SIZE || b[..8] != MAGIC {
            return Err(format_err("bad magic"));
        }
        let version = read_u32(b, 8);
        if version < VERSION {
            return Err(format_err(format!(
                "unsupported dictionary version {version}; please rebuild the dictionary with ime-dictc"
            )));
        }
        if version != VERSION {
            return Err(format_err(format!("unsupported version {version}")));
        }
        let count = read_u32(b, 12) as usize;
        let table_end = HEADER_SIZE + count * SECTION_ENTRY_SIZE;
        if b.len() < table_end {
            return Err(format_err("truncated section table"));
        }
        let mut sections: HashMap<[u8; 4], Range<usize>> = HashMap::new();
        for i in 0..count {
            let at = HEADER_SIZE + i * SECTION_ENTRY_SIZE;
            let mut tag = [0u8; 4];
            tag.copy_from_slice(&b[at..at + 4]);
            let off = read_u64(b, at + 4) as usize;
            let len = read_u64(b, at + 12) as usize;
            let end = off
                .checked_add(len)
                .filter(|&e| e <= b.len())
                .ok_or_else(|| format_err("section out of bounds"))?;
            sections.insert(tag, off..end);
        }
        if let Some(r) = sections.get(&TAG_SUMS) {
            if r.len() != 8 || r.start % 8 != 0 {
                return Err(format_err("checksum section size"));
            }
            let stored = read_u64(b, r.start);
            if file_checksum(b, r.start) != stored {
                return Err(format_err(
                    "dictionary checksum mismatch (file is corrupted)",
                ));
            }
        }
        let get = |tag: [u8; 4]| -> Result<Range<usize>> {
            sections.get(&tag).cloned().ok_or_else(|| {
                format_err(format!("missing section {}", String::from_utf8_lossy(&tag)))
            })
        };
        let keys_sec = get(TAG_KEYS)?;
        let posp_sec = get(TAG_POSP)?;
        let entr_sec = get(TAG_ENTR)?;
        let strs_sec = get(TAG_STRS)?;
        let conn_sec = get(TAG_CONN)?;
        let posc_sec = get(TAG_POSC)?;
        let posn_sec = get(TAG_POSN)?;

        let keys = KeysTrie::parse(b, keys_sec.start, keys_sec.end)?;

        if posp_sec.len() < 4 {
            return Err(format_err("pos pair section size"));
        }
        let posp_count = read_u32(b, posp_sec.start) as usize;
        let posp_expected = posp_count.checked_mul(4).and_then(|n| n.checked_add(4));
        if posp_expected != Some(posp_sec.len()) {
            return Err(format_err("pos pair section size"));
        }

        let entr = EntrySection::parse(b, entr_sec.start, entr_sec.end)?;
        if entr.key_count != keys.len() {
            return Err(format_err("entry key_count does not match keys section"));
        }
        let strs = StringPool::parse(b, strs_sec.start, strs_sec.end)?;
        let conn = ConnectionView::parse(b, conn_sec)?;
        let conn_size = conn.size();

        if posc_sec.len() < 4 {
            return Err(format_err("pos class section size"));
        }
        let posc_count = read_u32(b, posc_sec.start) as usize;
        if posc_sec.len() != 4 + posc_count {
            return Err(format_err("pos class section size"));
        }

        if posn_sec.len() < 4 {
            return Err(format_err("pos name section size"));
        }
        let posn_count = read_u32(b, posn_sec.start) as usize;
        let posn_blocks = posn_count.div_ceil(POSN_BLOCK);
        let posn_offs_end = posn_sec.start + 4 + (posn_blocks + 1) * 4;
        if posn_offs_end > posn_sec.end || posn_count != posc_count {
            return Err(format_err("pos name section size"));
        }

        let segb = match sections.get(&TAG_SEGB) {
            None => None,
            Some(r) => {
                if r.len() < 12 {
                    return Err(format_err("segmenter section size"));
                }
                let size = read_u32(b, r.start) as usize;
                let row_classes = read_u32(b, r.start + 4) as usize;
                let col_classes = read_u32(b, r.start + 8) as usize;
                if size != conn_size || (size > 0 && (row_classes == 0 || col_classes == 0)) {
                    return Err(format_err("segmenter section size"));
                }
                let class_bytes = size
                    .checked_mul(4)
                    .ok_or_else(|| format_err("segmenter section size"))?;
                let rc_cells = row_classes
                    .checked_mul(col_classes)
                    .ok_or_else(|| format_err("segmenter section size"))?;
                let expected = 12usize
                    .checked_add(class_bytes)
                    .and_then(|n| n.checked_add(rc_cells.div_ceil(8)))
                    .ok_or_else(|| format_err("segmenter section size"))?;
                if r.len() != expected {
                    return Err(format_err("segmenter section size"));
                }
                let row_class = r.start + 12..r.start + 12 + size * 2;
                let col_class = row_class.end..row_class.end + size * 2;
                let bits = col_class.end..r.end;
                for i in 0..size {
                    if read_u16(b, row_class.start + i * 2) as usize >= row_classes {
                        return Err(format_err("segmenter row class out of range"));
                    }
                    if read_u16(b, col_class.start + i * 2) as usize >= col_classes {
                        return Err(format_err("segmenter col class out of range"));
                    }
                }
                Some(Segb {
                    size,
                    col_classes,
                    row_class,
                    col_class,
                    bits,
                })
            }
        };

        let collocations = match sections.get(&TAG_COLL) {
            None => None,
            Some(r) => Some(Set::new(SectionBytes {
                data: Arc::clone(&data),
                range: r.clone(),
            })?),
        };

        let bdry = match sections.get(&TAG_BDRY) {
            None => None,
            Some(r) => {
                if r.len() < 4 {
                    return Err(format_err("boundary section size"));
                }
                let count = read_u32(b, r.start) as usize;
                let expected = count.checked_mul(4).and_then(|n| n.checked_add(4));
                if count != conn_size || expected != Some(r.len()) {
                    return Err(format_err("boundary section size"));
                }
                Some((count, r.start + 4..r.end))
            }
        };

        let coll_first_chars = collocations
            .as_ref()
            .map_or([0u64; 16], build_collocation_first_char_filter);

        let lexb = match sections.get(&TAG_LEXB) {
            None => None,
            Some(r) => Some(crate::lex::LexBigramTable::parse(b, r.clone())?),
        };

        let symb = match sections.get(&TAG_SYMB) {
            None => None,
            Some(r) => Some(crate::symbols::SymbolTable::parse(b, r.clone())?),
        };

        let typo = match sections.get(&TAG_TYPO) {
            None => None,
            Some(r) => Some(crate::typing::TypingModel::parse(b, r.clone())?),
        };

        let zqry = match sections.get(&TAG_ZQRY) {
            None => None,
            Some(r) => Some(crate::zero_query::ZeroQueryTable::parse(b, r.clone())?),
        };

        Ok(Dictionary {
            keys,
            posp: posp_sec.start + 4..posp_sec.end,
            entr,
            strs,
            conn,
            posc: posc_sec.start + 4..posc_sec.end,
            posn_count,
            posn_block_offs: posn_sec.start + 4..posn_offs_end,
            posn_body: posn_offs_end..posn_sec.end,
            posn_cache: OnceLock::new(),
            segb,
            collocations,
            coll_first_chars,
            bdry,
            lexb,
            symb,
            typo,
            zqry,
            data,
        })
    }

    #[inline]
    fn bytes(&self) -> &[u8] {
        self.data.as_ref().as_ref()
    }

    /// The packed entry records.
    #[inline]
    pub fn entry_table(&self) -> EntryTable<'_> {
        EntryTable {
            bytes: self.bytes(),
            sec: &self.entr,
        }
    }

    #[inline]
    pub fn raw_bytes(&self) -> &[u8] {
        self.bytes()
    }

    #[inline]
    pub fn has_lex_bigrams(&self) -> bool {
        self.lexb.is_some()
    }

    #[inline]
    pub fn lex_bigram_count(&self) -> usize {
        self.lexb.as_ref().map_or(0, |t| t.count())
    }

    #[inline]
    pub fn lex_bigram_cost(&self, tag1: u8, stem1: &str, tag2: u8, stem2: &str) -> i32 {
        match &self.lexb {
            Some(table) => {
                let hash = crate::lex::lex_pair_hash(tag1, stem1, tag2, stem2);
                table.get(self.bytes(), hash)
            }
            None => 0,
        }
    }

    /// Looks up a bigram cost by a precomputed [`crate::lex::lex_pair_hash`] value.
    #[inline]
    pub fn lex_bigram_cost_by_hash(&self, hash: u64) -> i32 {
        match &self.lexb {
            Some(table) => table.get(self.bytes(), hash),
            None => 0,
        }
    }

    /// Whether the dictionary carries a `TYPO` section.
    #[inline]
    pub fn has_typing_model(&self) -> bool {
        self.typo.is_some()
    }

    /// Number of typing-model keys (0 when absent).
    #[inline]
    pub fn typing_model_count(&self) -> usize {
        self.typo.as_ref().map_or(0, |model| model.entry_count())
    }

    /// Typing-model 25th percentile cost (0 when absent).
    #[inline]
    pub fn typing_base_cost(&self) -> u16 {
        self.typo.as_ref().map_or(0, |model| model.base_cost())
    }

    /// Typing-model fallback cost (0 when absent).
    #[inline]
    pub fn typing_default_cost(&self) -> u16 {
        self.typo.as_ref().map_or(0, |model| model.default_cost())
    }

    /// Looks up a typing-model cost by exact key sequence.
    #[inline]
    pub fn typing_lookup(&self, key: &[u8]) -> Option<u16> {
        self.typo
            .as_ref()
            .and_then(|model| model.lookup(self.bytes(), key))
    }

    /// Typing cost of `cur` after `prev2 prev1` (None when absent).
    #[inline]
    pub fn typing_step_cost(&self, prev2: u8, prev1: u8, cur: u8) -> Option<u16> {
        self.typo
            .as_ref()
            .map(|model| model.step_cost(self.bytes(), prev2, prev1, cur))
    }

    /// Builds the flat `29^3` typing-cost table (None when no `TYPO` section).
    #[inline]
    pub fn build_typing_step_table(&self) -> Option<Box<[u16; crate::typing::TYPO_TABLE_LEN]>> {
        self.typo
            .map(|model| model.build_ascii_step_table(self.bytes()))
    }

    /// Whether the dictionary carries a `SYMB` section.
    #[inline]
    pub fn has_symbols(&self) -> bool {
        self.symb.is_some()
    }

    /// Number of symbol / emoji / emoticon entries (0 when absent).
    #[inline]
    pub fn symbol_count(&self) -> usize {
        self.symb.as_ref().map_or(0, |t| t.entry_count())
    }

    /// Calls `f` with every `(surface, kind)` registered for `reading`.
    #[inline]
    pub fn for_each_symbol(
        &self,
        reading: &str,
        mut f: impl FnMut(&str, crate::symbols::SymbolKind),
    ) {
        if let Some(table) = &self.symb {
            table.for_each(self.bytes(), reading, &mut f);
        }
    }

    /// All symbol entries registered for `reading`, in stored order.
    pub fn lookup_symbols<'a>(&'a self, reading: &str) -> Vec<crate::symbols::SymbolEntry<'a>> {
        let mut out = Vec::new();
        if let Some(table) = &self.symb {
            table.for_each_ref(self.bytes(), reading, |surface, kind| {
                out.push(crate::symbols::SymbolEntry { surface, kind });
            });
        }
        out
    }

    /// Whether the dictionary carries a `ZQRY` section.
    #[inline]
    pub fn has_zero_query(&self) -> bool {
        self.zqry.is_some()
    }

    /// Number of zero-query candidate values (0 when absent).
    #[inline]
    pub fn zero_query_count(&self) -> usize {
        self.zqry.as_ref().map_or(0, |t| t.entry_count())
    }

    /// Longest `General` zero-query key in characters (0 when absent).
    #[inline]
    pub fn zero_query_max_key_chars(&self) -> usize {
        self.zqry.as_ref().map_or(0, |t| t.max_general_key_chars())
    }

    /// Calls `f` with every zero-query value registered for `(kind, key)`.
    #[inline]
    pub fn for_each_zero_query(
        &self,
        kind: crate::zero_query::ZeroQueryKind,
        key: &str,
        mut f: impl FnMut(&str),
    ) {
        if let Some(table) = &self.zqry {
            table.for_each(self.bytes(), kind, key, &mut f);
        }
    }

    /// All zero-query values registered for `(kind, key)`, in stored order.
    pub fn lookup_zero_query<'a>(
        &'a self,
        kind: crate::zero_query::ZeroQueryKind,
        key: &str,
    ) -> Vec<&'a str> {
        let mut out = Vec::new();
        if let Some(table) = &self.zqry {
            table.for_each_ref(self.bytes(), kind, key, |value| out.push(value));
        }
        out
    }

    #[inline]
    pub fn connection_view(&self) -> &ConnectionView {
        &self.conn
    }

    pub fn entry_count(&self) -> usize {
        self.entr.entry_count
    }

    pub fn key_count(&self) -> usize {
        self.keys.len()
    }

    pub fn connection_size(&self) -> usize {
        self.conn.size()
    }

    /// Cost of connecting a word with right id `rid` to a following word with left id `lid`.
    #[inline]
    pub fn connection_cost(&self, rid: u16, lid: u16) -> i32 {
        self.conn.cost(self.bytes(), rid, lid)
    }

    /// Number of collocations (0 when the dictionary has none).
    pub fn collocation_count(&self) -> usize {
        self.collocations.as_ref().map_or(0, |s| s.len())
    }

    /// Fast Bloom pre-check: returns `false` if no collocation in the dictionary starts with `c`.
    #[inline]
    pub fn collocation_may_start_with(&self, c: char) -> bool {
        let h = coll_char_hash(c);
        (self.coll_first_chars[h >> 6] & (1u64 << (h & 63))) != 0
    }

    /// Walks the collocation FST along `left` and returns the node address if any
    /// collocation has `left` as a prefix.
    #[inline]
    pub fn collocation_prefix_addr(&self, left: &str) -> Option<u64> {
        if left.is_empty() {
            return None;
        }
        let set = self.collocations.as_ref()?;
        let fst = set.as_fst();
        let mut node = fst.root();
        for &byte in left.as_bytes() {
            let ti = node.find_input(byte)?;
            node = fst.node(node.transition_addr(ti));
        }
        Some(node.addr() as u64)
    }

    /// Continues a collocation lookup from an address returned by [`Self::collocation_prefix_addr`].
    #[inline]
    pub fn has_collocation_suffix(&self, prefix_addr: u64, right: &str) -> bool {
        if right.is_empty() {
            return false;
        }
        let Some(set) = &self.collocations else {
            return false;
        };
        let fst = set.as_fst();
        let mut node = fst.node(prefix_addr as usize);
        for &byte in right.as_bytes() {
            let Some(ti) = node.find_input(byte) else {
                return false;
            };
            node = fst.node(node.transition_addr(ti));
        }
        node.is_final()
    }

    /// Whether `left` followed by `right` is a known collocation.
    #[inline]
    pub fn has_collocation(&self, left: &str, right: &str) -> bool {
        if left.is_empty() || right.is_empty() {
            return false;
        }
        self.collocation_prefix_addr(left)
            .is_some_and(|addr| self.has_collocation_suffix(addr, right))
    }

    /// Whether the dictionary carries segmenter rules.
    pub fn has_segmenter(&self) -> bool {
        self.segb.is_some()
    }

    /// Segment boundary between a word with right id `rid` and the next word's `lid`,
    /// or `None` when the dictionary has no segmenter rules.
    #[inline]
    pub fn is_boundary(&self, rid: u16, lid: u16) -> Option<bool> {
        let segb = self.segb.as_ref()?;
        let (r, l) = (rid as usize, lid as usize);
        if r >= segb.size || l >= segb.size {
            return Some(true);
        }
        let b = self.bytes();
        let rc = read_u16(b, segb.row_class.start + r * 2) as usize;
        let cc = read_u16(b, segb.col_class.start + l * 2) as usize;
        let bit = rc * segb.col_classes + cc;
        let byte = b[segb.bits.start + bit / 8];
        Some(byte & (1 << (bit % 8)) != 0)
    }

    /// Whether the dictionary carries boundary.def penalties.
    #[inline]
    pub fn has_penalties(&self) -> bool {
        self.bdry.is_some()
    }

    /// Penalty for a node that begins the conversion (0 if none / out of range).
    #[inline]
    pub fn prefix_penalty(&self, lid: u16) -> i32 {
        let Some((count, range)) = &self.bdry else {
            return 0;
        };
        let i = lid as usize;
        if i >= *count {
            return 0;
        }
        read_u16(self.bytes(), range.start + i * 2) as i32
    }

    /// Penalty for a node that ends the conversion (0 if none / out of range).
    #[inline]
    pub fn suffix_penalty(&self, rid: u16) -> i32 {
        let Some((count, range)) = &self.bdry else {
            return 0;
        };
        let i = rid as usize;
        if i >= *count {
            return 0;
        }
        read_u16(self.bytes(), range.start + (*count + i) * 2) as i32
    }

    #[inline]
    pub fn pos_count(&self) -> usize {
        self.posc.len()
    }

    #[inline]
    pub fn pos_pair_count(&self) -> usize {
        self.posp.len() / 4
    }

    #[inline(always)]
    pub fn pos_pair_at(&self, pair_idx: u16) -> (u16, u16) {
        self.pos_pair(pair_idx as usize)
    }

    /// Entry records and the POS pair table (`[lid: u16, rid: u16]`).
    #[inline]
    pub fn entries_and_posp(&self) -> (EntryTable<'_>, &[[u8; 4]]) {
        (
            self.entry_table(),
            self.bytes()[self.posp.clone()].as_chunks::<4>().0,
        )
    }

    #[inline]
    pub fn pos_class(&self, id: u16) -> PosClass {
        let i = id as usize;
        if i >= self.posc.len() {
            return PosClass::Other;
        }
        PosClass::from_u8(self.bytes()[self.posc.start + i])
    }

    /// Iterates all `(pos_id, pos_name)` pairs without allocating the full name table.
    pub fn for_each_pos_name(&self, mut f: impl FnMut(u16, &str)) {
        let b = self.bytes();
        let body = &b[self.posn_body.clone()];
        let num_blocks = self.posn_count.div_ceil(POSN_BLOCK);
        let mut buf = String::with_capacity(64);
        for blk in 0..num_blocks {
            let start = read_u32(b, self.posn_block_offs.start + blk * 4) as usize;
            let end = read_u32(b, self.posn_block_offs.start + (blk + 1) * 4) as usize;
            let mut at = start;
            let count_in_blk = (self.posn_count - blk * POSN_BLOCK).min(POSN_BLOCK);
            for j in 0..count_in_blk {
                if at + 2 > end || end > body.len() {
                    break;
                }
                let lcp = body[at] as usize;
                let mut rem_len = body[at + 1] as usize;
                at += 2;
                if rem_len == 255 {
                    if at + 2 > end {
                        break;
                    }
                    rem_len = read_u16(body, at) as usize;
                    at += 2;
                }
                if at + rem_len > end {
                    break;
                }
                if lcp <= buf.len() && buf.is_char_boundary(lcp) {
                    buf.truncate(lcp);
                } else {
                    buf.clear();
                }
                if let Ok(s) = std::str::from_utf8(&body[at..at + rem_len]) {
                    buf.push_str(s);
                }
                at += rem_len;
                f((blk * POSN_BLOCK + j) as u16, &buf);
            }
        }
    }

    pub fn pos_name(&self, id: u16) -> &str {
        let i = id as usize;
        if i >= self.posn_count {
            return "";
        }
        let (offsets, blob) = self.posn_cache.get_or_init(|| {
            let mut offsets = Vec::with_capacity(self.posn_count + 1);
            let mut blob = String::new();
            offsets.push(0);
            self.for_each_pos_name(|_, name| {
                blob.push_str(name);
                offsets.push(blob.len() as u32);
            });
            (offsets, blob)
        });
        let start = offsets[i] as usize;
        let end = offsets[i + 1] as usize;
        &blob[start..end]
    }

    /// First POS id whose name starts with `prefix`.
    pub fn find_pos(&self, prefix: &str) -> Option<u16> {
        let mut found = None;
        self.for_each_pos_name(|id, name| {
            if found.is_none() && name.starts_with(prefix) {
                found = Some(id);
            }
        });
        found
    }

    #[inline(always)]
    fn pos_pair(&self, idx: usize) -> (u16, u16) {
        let off = idx * 4;
        if off + 4 > self.posp.len() {
            return (0, 0);
        }
        let b = self.bytes();
        let at = self.posp.start + off;
        (read_u16(b, at), read_u16(b, at + 2))
    }

    fn group_count(&self, first: u32) -> u32 {
        self.entry_table().group(first as usize).count() as u32
    }

    fn decode_token<'a>(
        &'a self,
        reading: &'a str,
        idx: u32,
        pair_idx: u16,
        cost: i16,
        tail: u32,
    ) -> Token<'a> {
        let (lid, rid) = self.pos_pair(pair_idx as usize);
        let kind = (tail >> 29) & 0x3;
        let surface = match kind {
            KIND_READING => Cow::Borrowed(reading),
            KIND_KATAKANA => Cow::Owned(hiragana_to_katakana(reading)),
            KIND_STORED => {
                let mut s = String::new();
                self.push_entry_surface(reading, tail, &mut s);
                Cow::Owned(s)
            }
            _ => Cow::Borrowed(""),
        };
        Token {
            index: idx,
            lid,
            rid,
            cost,
            surface,
        }
    }

    pub fn tokens<'a>(
        &'a self,
        reading: &'a str,
        first: u32,
        count: u32,
    ) -> impl Iterator<Item = Token<'a>> + 'a {
        self.entry_table()
            .group(first as usize)
            .take(count as usize)
            .enumerate()
            .map(move |(off, (pair_idx, cost, tail))| {
                self.decode_token(
                    reading,
                    first.wrapping_add(off as u32),
                    pair_idx,
                    cost,
                    tail,
                )
            })
    }

    /// Exact lookup returning the group handle (`key_id`) of `reading`.
    #[inline]
    pub fn lookup_group(&self, reading: &str) -> Option<u32> {
        self.keys.get(self.bytes(), reading)
    }

    /// Like [`Self::for_each_prefix_group`], accelerated by a lazy 2-hiragana-char jump table.
    #[inline]
    pub fn for_each_prefix_group_cached(
        &self,
        input: &str,
        cache: &mut Kana2Cache,
        f: impl FnMut(usize, u32),
    ) {
        self.keys
            .for_each_prefix_cached(self.bytes(), input, cache, f);
    }

    /// Calls `f(byte_len, group_id)` for each reading that is a prefix of `input`.
    #[inline]
    pub fn for_each_prefix_group(&self, input: &str, f: impl FnMut(usize, u32)) {
        self.keys.for_each_prefix(self.bytes(), input, f);
    }

    /// Iterates raw `(pair_idx, cost, tail)` in the group `first` without reading `POSP`.
    #[inline]
    pub fn for_each_group_raw(&self, first: u32, f: impl FnMut(u16, i16, u32)) {
        self.entry_table().for_each_in_group(first as usize, f);
    }

    /// Iterates `(cost, tail)` for `KIND_STORED` entries in the group `first` without reading `POSP`.
    #[inline]
    pub fn for_each_group_stored(&self, first: u32, mut f: impl FnMut(i16, u32)) {
        self.entry_table()
            .for_each_in_group(first as usize, |_, cost, tail| {
                if ((tail >> 29) & 0x3) == KIND_STORED {
                    f(cost, tail);
                }
            });
    }

    /// Iterates entries in the group `first` without decoding their surfaces.
    #[inline]
    pub fn for_each_group_entry(&self, first: u32, mut f: impl FnMut(EntryMeta)) {
        self.for_each_group_entry_while(first, |meta| {
            f(meta);
            true
        });
    }

    /// Iterates entries in the group `first` without decoding their surfaces.
    /// Stops early when `f` returns `false`.
    #[inline]
    pub fn for_each_group_entry_while(&self, first: u32, mut f: impl FnMut(EntryMeta) -> bool) {
        let mut off = 0u32;
        self.entry_table()
            .for_each_in_group_while(first as usize, |pair_idx, cost, tail| {
                let (lid, rid) = self.pos_pair(pair_idx as usize);
                let keep_going = f(EntryMeta {
                    index: first.wrapping_add(off),
                    lid,
                    rid,
                    cost,
                    tail,
                });
                off += 1;
                keep_going
            });
    }

    /// Visits every reading in the dictionary in UTF-8 byte order along with its `key_id`.
    pub fn for_each_key(&self, f: impl FnMut(&str, u32)) {
        self.keys.for_each_key(self.bytes(), f);
    }

    /// Returns prefix-sum entry offsets of length `key_count() + 1` so that
    /// entry `off` (0-based) inside group `key_id` has unique global index
    /// `offsets[key_id as usize] + off` in `0..entry_count()`.
    pub fn key_entry_offsets(&self) -> Vec<u32> {
        let table = self.entry_table();
        let key_count = self.key_count();
        let mut offsets = Vec::with_capacity(key_count + 1);
        offsets.push(0);
        let mut cnt = 0u32;
        for kid in 0..key_count {
            table.for_each_in_group(kid, |_, _, _| cnt += 1);
            offsets.push(cnt);
        }
        offsets
    }

    /// Appends the decoded surface of an entry (given its `reading` and `tail`) to `out`.
    #[inline]
    pub fn push_entry_surface(&self, reading: &str, tail: u32, out: &mut String) {
        let kind = (tail >> 29) & 0x3;
        match kind {
            KIND_STORED => {
                let pfx = ((tail >> PFX_SHIFT) & 0x7) as usize;
                let sfx = ((tail >> SFX_SHIFT) & 0xF) as usize;
                let pk = ((tail >> PK_SHIFT) & 1) != 0;
                let sk = ((tail >> SK_SHIFT) & 1) != 0;
                if pfx > 0 {
                    let ps = reading_prefix_slice(reading, pfx);
                    if pk {
                        hiragana_to_katakana_into(ps, out);
                    } else {
                        out.push_str(ps);
                    }
                }
                let str_id = (tail & STR_ID_MASK) as usize;
                if str_id > 0 {
                    self.strs.push_into(self.bytes(), str_id - 1, out);
                }
                if sfx > 0 {
                    let ss = reading_suffix_slice(reading, sfx);
                    if sk {
                        hiragana_to_katakana_into(ss, out);
                    } else {
                        out.push_str(ss);
                    }
                }
            }
            KIND_READING => out.push_str(reading),
            KIND_KATAKANA => hiragana_to_katakana_into(reading, out),
            _ => {}
        }
    }

    /// Checks whether an entry's surface equals `target` without allocating a full surface when possible.
    #[inline]
    pub fn entry_surface_eq(&self, reading: &str, tail: u32, target: &str) -> bool {
        let kind = (tail >> 29) & 0x3;
        match kind {
            KIND_READING => reading == target,
            KIND_KATAKANA => {
                let mut a = reading.chars().map(hiragana_char_to_katakana);
                let mut b = target.chars();
                loop {
                    match (a.next(), b.next()) {
                        (Some(ca), Some(cb)) if ca == cb => continue,
                        (None, None) => return true,
                        _ => return false,
                    }
                }
            }
            KIND_STORED => {
                let pfx = ((tail >> PFX_SHIFT) & 0x7) as usize;
                let sfx = ((tail >> SFX_SHIFT) & 0xF) as usize;
                let pk = ((tail >> PK_SHIFT) & 1) != 0;
                let sk = ((tail >> SK_SHIFT) & 1) != 0;

                let mut rem = target;
                if pfx > 0 {
                    let ps = reading_prefix_slice(reading, pfx);
                    if pk {
                        let mut tc = rem.char_indices();
                        for pc in ps.chars().map(hiragana_char_to_katakana) {
                            match tc.next() {
                                Some((_, c)) if c == pc => {}
                                _ => return false,
                            }
                        }
                        rem = match tc.next() {
                            Some((i, _)) => &rem[i..],
                            None => "",
                        };
                    } else {
                        let Some(rest) = rem.strip_prefix(ps) else {
                            return false;
                        };
                        rem = rest;
                    }
                }
                if sfx > 0 {
                    let ss = reading_suffix_slice(reading, sfx);
                    if sk {
                        let mut tc = rem.char_indices().rev();
                        let mut cut = rem.len();
                        for sc in ss.chars().rev().map(hiragana_char_to_katakana) {
                            match tc.next() {
                                Some((i, c)) if c == sc => cut = i,
                                _ => return false,
                            }
                        }
                        rem = &rem[..cut];
                    } else {
                        let Some(head) = rem.strip_suffix(ss) else {
                            return false;
                        };
                        rem = head;
                    }
                }
                let str_id = (tail & STR_ID_MASK) as usize;
                if str_id == 0 {
                    rem.is_empty()
                } else {
                    self.strs.eq_str(self.bytes(), str_id - 1, rem)
                }
            }
            _ => target.is_empty(),
        }
    }

    /// Checks whether an entry's surface contains any ASCII digit (`'0'..='9'`).
    #[inline]
    pub fn entry_surface_has_ascii_digit(&self, reading: &str, tail: u32) -> bool {
        let kind = (tail >> 29) & 0x3;
        match kind {
            KIND_READING | KIND_KATAKANA => reading.bytes().any(|b| b.is_ascii_digit()),
            KIND_STORED => {
                let pfx = ((tail >> PFX_SHIFT) & 0x7) as usize;
                if pfx > 0
                    && reading_prefix_slice(reading, pfx)
                        .bytes()
                        .any(|b| b.is_ascii_digit())
                {
                    return true;
                }
                let sfx = ((tail >> SFX_SHIFT) & 0xF) as usize;
                if sfx > 0
                    && reading_suffix_slice(reading, sfx)
                        .bytes()
                        .any(|b| b.is_ascii_digit())
                {
                    return true;
                }
                let str_id = (tail & STR_ID_MASK) as usize;
                str_id > 0 && self.strs.has_ascii_digit(self.bytes(), str_id - 1)
            }
            _ => false,
        }
    }

    /// Exact lookup of a reading. Tokens are sorted by cost ascending.
    pub fn lookup<'a>(&'a self, reading: &'a str) -> Vec<Token<'a>> {
        match self.lookup_group(reading) {
            Some(first) => {
                let count = self.group_count(first);
                self.tokens(reading, first, count).collect()
            }
            None => Vec::new(),
        }
    }

    /// All readings that are a prefix of `input` (shortest first).
    pub fn common_prefix_search(&self, input: &str) -> Vec<PrefixMatch> {
        let mut found = Vec::new();
        self.for_each_prefix_group(input, |len, first| {
            let count = self.group_count(first);
            found.push(PrefixMatch { len, first, count });
        });
        found
    }

    /// Readings starting with `prefix`, in byte order, at most `limit`.
    pub fn predictive_search(&self, prefix: &str, limit: usize) -> Vec<(String, PrefixMatch)> {
        self.keys
            .predictive_search(self.bytes(), prefix, limit)
            .into_iter()
            .map(|(reading, first)| {
                let len = reading.len();
                let count = self.group_count(first);
                (reading, PrefixMatch { len, first, count })
            })
            .collect()
    }

    /// Visits up to `limit` readings starting with `prefix`, stopping early when
    /// `f` returns `false`.
    pub fn for_each_predictive(
        &self,
        prefix: &str,
        limit: usize,
        f: impl FnMut(&str, u32) -> bool,
    ) {
        self.keys
            .for_each_predictive(self.bytes(), prefix, limit, f);
    }
}

/// Collects Mozc data and serializes it into the binary format.
#[derive(Default)]
pub struct DictionaryBuilder {
    entries: Vec<RawEntry>,
    connection: Option<ConnectionMatrix>,
    pos_names: Vec<String>,
    boundaries: Option<BoundaryTable>,
    collocations: Vec<String>,
    penalties: Option<PenaltyTable>,
    lex_bigrams: Option<(Vec<(u64, i32)>, i16)>,
    symbols: Vec<crate::symbols::RawSymbolEntry>,
    typing_model: Option<crate::typing::RawTypingModel>,
    zero_query: Vec<crate::zero_query::RawZeroQueryEntry>,
}

impl DictionaryBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_entries(&mut self, entries: Vec<RawEntry>) {
        self.entries.extend(entries);
    }

    pub fn set_connection(&mut self, matrix: ConnectionMatrix) {
        self.connection = Some(matrix);
    }

    pub fn set_pos_names(&mut self, names: Vec<String>) {
        self.pos_names = names;
    }

    pub fn set_boundaries(&mut self, table: BoundaryTable) {
        self.boundaries = Some(table);
    }

    pub fn set_collocations(&mut self, collocations: Vec<String>) {
        self.collocations = collocations;
    }

    pub fn set_penalties(&mut self, table: PenaltyTable) {
        self.penalties = Some(table);
    }

    pub fn set_lex_bigrams(&mut self, entries: Vec<(u64, i32)>, scale: i16) {
        self.lex_bigrams = Some((entries, scale));
    }

    pub fn add_symbols(&mut self, entries: Vec<crate::symbols::RawSymbolEntry>) {
        self.symbols.extend(entries);
    }

    pub fn set_typing_model(&mut self, model: crate::typing::RawTypingModel) {
        self.typing_model = Some(model);
    }

    pub fn add_zero_query(&mut self, entries: Vec<crate::zero_query::RawZeroQueryEntry>) {
        self.zero_query.extend(entries);
    }

    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    pub fn build(self) -> Result<Vec<u8>> {
        let conn = self
            .connection
            .ok_or_else(|| format_err("connection matrix is not set"))?;
        if self.pos_names.len() != conn.size {
            return Err(format_err(format!(
                "pos count {} does not match connection size {}",
                self.pos_names.len(),
                conn.size
            )));
        }
        let mut entries = self.entries;
        if let Some(bad) = entries
            .iter()
            .find(|e| e.lid as usize >= conn.size || e.rid as usize >= conn.size)
        {
            return Err(format_err(format!(
                "entry {}/{} has pos id out of range",
                bad.reading, bad.surface
            )));
        }
        // Drop exact duplicates (keeping the lowest cost), then order by reading and cost.
        entries.par_sort_unstable_by(|a, b| {
            (&a.reading, &a.surface, a.lid, a.rid, a.cost)
                .cmp(&(&b.reading, &b.surface, b.lid, b.rid, b.cost))
        });
        entries.dedup_by(|b, a| {
            a.reading == b.reading && a.surface == b.surface && a.lid == b.lid && a.rid == b.rid
        });
        entries.par_sort_by(|a, b| {
            (&a.reading, a.cost, &a.surface).cmp(&(&b.reading, b.cost, &b.surface))
        });
        if entries.len() > u32::MAX as usize {
            return Err(format_err("too many entries"));
        }

        // 1. Collect sorted unique readings & their entry ranges, and build KEYS trie.
        let mut reading_ranges: Vec<Range<usize>> = Vec::new();
        let mut readings: Vec<&str> = Vec::new();
        let mut i = 0usize;
        while i < entries.len() {
            let mut j = i + 1;
            while j < entries.len() && entries[j].reading == entries[i].reading {
                j += 1;
            }
            readings.push(entries[i].reading.as_str());
            reading_ranges.push(i..j);
            i = j;
        }
        let (keys_bytes, bfs_order) = keys::build(&readings)?;
        let key_count = readings.len();

        // 2. Sort POS pairs by frequency descending so frequent pairs get tiny Huffman codes.
        let mut pair_freq: HashMap<(u16, u16), u64> = HashMap::new();
        for e in &entries {
            *pair_freq.entry((e.lid, e.rid)).or_default() += 1;
        }
        let mut pair_list: Vec<((u16, u16), u64)> = pair_freq.into_iter().collect();
        pair_list.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        if pair_list.len() > u16::MAX as usize {
            return Err(format_err("too many (lid, rid) pairs"));
        }
        let pos_pairs: Vec<(u16, u16)> = pair_list.iter().map(|&(p, _)| p).collect();
        let pos_pair_map: HashMap<(u16, u16), u16> = pos_pairs
            .iter()
            .enumerate()
            .map(|(idx, &p)| (p, idx as u16))
            .collect();

        // 3. Split surfaces into (kind, middle, pfx, sfx, pk, sk) and classify MULTI vs ONCE.
        let splits: Vec<(u32, &str, u8, u8, bool, bool)> = entries
            .iter()
            .map(|e| split_surface(&e.reading, &e.surface))
            .collect();
        // Count non-consecutive-duplicate references per string across reading groups
        // (consecutive duplicates in the same group reuse `SUB_SAME_STR` for free).
        let mut head_refs: HashMap<&str, u64> = HashMap::new();
        for &orig_k in &bfs_order {
            let range = &reading_ranges[orig_k];
            let mut prev_head: Option<&str> = None;
            for idx in range.clone() {
                let s = splits[idx];
                if s.0 == KIND_STORED && !s.1.is_empty() && prev_head != Some(s.1) {
                    *head_refs.entry(s.1).or_default() += 1;
                    prev_head = Some(s.1);
                }
            }
        }
        // Put a string in MULTI only when sharing it saves bits over duplicating it in ONCE
        // (for small dictionaries, pointer width <= 10 bits so every f >= 2 wins; for large
        // dictionaries, short low-frequency strings cost fewer total bits in ONCE).
        let large_pool = head_refs.len() > HOT0_MULTI_CAP;
        let mut multi_with_freq: Vec<(&str, u64)> = head_refs
            .iter()
            .filter_map(|(&h, &f)| {
                if f < 2 {
                    return None;
                }
                if !large_pool {
                    return Some((h, f));
                }
                let char_len = h.chars().count() as u64;
                let worth_multi = 10 * char_len * (f - 1) > 15 * f || f >= 20;
                worth_multi.then_some((h, f))
            })
            .collect();
        multi_with_freq.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        let hot0_count = multi_with_freq.len().min(HOT0_MULTI_CAP);
        let hot1_end = multi_with_freq.len().min(HOT0_MULTI_CAP + HOT1_MULTI_CAP);
        let mut hot0_strs: Vec<&str> = multi_with_freq[..hot0_count]
            .iter()
            .map(|&(h, _)| h)
            .collect();
        let mut hot1_strs: Vec<&str> = multi_with_freq[hot0_count..hot1_end]
            .iter()
            .map(|&(h, _)| h)
            .collect();
        let mut cold_strs: Vec<&str> = multi_with_freq[hot1_end..]
            .iter()
            .map(|&(h, _)| h)
            .collect();
        hot0_strs.sort_unstable();
        hot1_strs.sort_unstable();
        cold_strs.sort_unstable();
        let mut multi_strs: Vec<&str> = Vec::with_capacity(multi_with_freq.len());
        multi_strs.extend_from_slice(&hot0_strs);
        multi_strs.extend_from_slice(&hot1_strs);
        multi_strs.extend_from_slice(&cold_strs);
        let multi_map: HashMap<&str, u32> = multi_strs
            .iter()
            .enumerate()
            .map(|(idx, &s)| (s, idx as u32))
            .collect();

        // 4. Traverse groups in `bfs_order` (`key_id` order) to collect ONCE strings,
        //    pair base costs, and Huffman symbol frequencies for ENTR.
        let mut once_strs: Vec<&str> = Vec::new();
        let mut once_per_group: Vec<usize> = Vec::with_capacity(key_count);
        let mut first_costs_by_pair: Vec<Vec<i16>> = vec![Vec::new(); PAIR_BASE_CAP + 1];

        for &orig_k in &bfs_order {
            let range = &reading_ranges[orig_k];
            let first_e = &entries[range.start];
            let first_pair = pos_pair_map[&(first_e.lid, first_e.rid)] as usize;
            first_costs_by_pair[first_pair.min(PAIR_BASE_CAP)].push(first_e.cost);
            let mut n_once = 0usize;
            let mut prev_head: Option<&str> = None;
            for idx in range.clone() {
                let s = splits[idx];
                if s.0 == KIND_STORED && !s.1.is_empty() && prev_head != Some(s.1) {
                    prev_head = Some(s.1);
                    if !multi_map.contains_key(s.1) {
                        once_strs.push(s.1);
                        n_once += 1;
                    }
                }
            }
            once_per_group.push(n_once);
        }

        if multi_strs.len() + once_strs.len() > STR_ID_MASK as usize {
            return Err(format_err("string pool exceeds 20-bit id limit"));
        }

        // Compute median cost_first for top 256 pairs + global median.
        let mut all_first_costs: Vec<i16> = first_costs_by_pair.iter().flatten().copied().collect();
        all_first_costs.sort_unstable();
        let global_med = if all_first_costs.is_empty() {
            0i16
        } else {
            all_first_costs[all_first_costs.len() / 2]
        };
        let mut pair_base_cost = vec![global_med; PAIR_BASE_CAP + 1];
        for (p, cs) in first_costs_by_pair
            .iter_mut()
            .enumerate()
            .take(PAIR_BASE_CAP)
        {
            if !cs.is_empty() {
                cs.sort_unstable();
                pair_base_cost[p] = cs[cs.len() / 2];
            }
        }

        // First pass over groups to collect Huffman frequencies and split flag tables.
        let mut flag_first_map: HashMap<u16, u16> = HashMap::new();
        let mut flag_first_table: Vec<u16> = Vec::new();
        let mut flag_first_freqs: Vec<u64> = Vec::new();
        let mut flag_rest_map: HashMap<u16, u16> = HashMap::new();
        let mut flag_rest_table: Vec<u16> = Vec::new();
        let mut flag_rest_freqs: Vec<u64> = Vec::new();
        let mut pair_freqs = vec![0u64; PAIR_DIRECT_SYMS + 1];
        let mut cf_freqs = vec![0u64; COST_FIRST_MAX_HI + 1];
        let mut cd_freqs = vec![0u64; COST_DELTA_SYMS];

        struct PreparedEntry {
            flag_sym: u16,
            same_pair: bool,
            pair: u16,
            is_first: bool,
            cost: i16,
            cost_delta: i32,
            multi_id: u32,
            subkind: u16,
        }
        let mut prepared: Vec<PreparedEntry> = Vec::with_capacity(entries.len());

        for &orig_k in &bfs_order {
            let range = &reading_ranges[orig_k];
            let mut prev_pair = 0u16;
            let mut prev_cost = 0i32;
            let mut prev_head: Option<&str> = None;

            for (offset, idx) in range.clone().enumerate() {
                let is_first = offset == 0;
                let e = &entries[idx];
                let (kind, head, pfx, sfx, pk, sk) = splits[idx];
                let pair = pos_pair_map[&(e.lid, e.rid)];
                let (subkind, multi_id) = match kind {
                    KIND_READING => (SUB_READING, 0),
                    KIND_KATAKANA => (SUB_KATAKANA, 0),
                    _ if head.is_empty() => (SUB_EMPTY, 0),
                    _ if prev_head == Some(head) => (SUB_SAME_STR, 0),
                    _ => {
                        prev_head = Some(head);
                        if let Some(&m) = multi_map.get(head) {
                            if (m as usize) < hot0_count {
                                (SUB_HOT0_MULTI, m)
                            } else if (m as usize) < hot1_end {
                                (SUB_HOT1_MULTI, m)
                            } else {
                                (SUB_COLD_MULTI, m)
                            }
                        } else {
                            (SUB_ONCE, 0)
                        }
                    }
                };
                let same_pair = !is_first && pair == prev_pair;
                let f_val = pack_flag(subkind, u16::from(pfx), u16::from(sfx), pk, sk, same_pair);
                let flag_sym = if is_first {
                    match flag_first_map.get(&f_val) {
                        Some(&s) => {
                            flag_first_freqs[s as usize] += 1;
                            s
                        }
                        None => {
                            let s = flag_first_table.len() as u16;
                            flag_first_table.push(f_val);
                            flag_first_freqs.push(1);
                            flag_first_map.insert(f_val, s);
                            s
                        }
                    }
                } else {
                    match flag_rest_map.get(&f_val) {
                        Some(&s) => {
                            flag_rest_freqs[s as usize] += 1;
                            s
                        }
                        None => {
                            let s = flag_rest_table.len() as u16;
                            flag_rest_table.push(f_val);
                            flag_rest_freqs.push(1);
                            flag_rest_map.insert(f_val, s);
                            s
                        }
                    }
                };
                if is_first || !same_pair {
                    pair_freqs[(pair as usize).min(PAIR_ESC_SYM)] += 1;
                }
                let cost_delta = if is_first {
                    let base = i32::from(pair_base_cost[(pair as usize).min(PAIR_BASE_CAP)]);
                    let zz = zigzag_encode(i32::from(e.cost) - base);
                    let hi = (zz >> COST_FIRST_SHIFT) as usize;
                    cf_freqs[hi.min(COST_FIRST_MAX_HI)] += 1;
                    0
                } else {
                    let d = i32::from(e.cost) - prev_cost;
                    let cs = if d < 16 {
                        d as usize
                    } else {
                        let b = 32 - (d as u32).leading_zeros();
                        (16 + (b - 5)) as usize
                    };
                    cd_freqs[cs] += 1;
                    d
                };
                prev_pair = pair;
                prev_cost = i32::from(e.cost);
                prepared.push(PreparedEntry {
                    flag_sym,
                    same_pair,
                    pair,
                    is_first,
                    cost: e.cost,
                    cost_delta,
                    multi_id,
                    subkind,
                });
            }
        }

        let flag_first_huff = HuffEncoder::from_freqs(&flag_first_freqs);
        let flag_rest_huff = HuffEncoder::from_freqs(&flag_rest_freqs);
        let pair_huff = HuffEncoder::from_freqs(&pair_freqs);
        let cf_huff = HuffEncoder::from_freqs(&cf_freqs);
        let cd_huff = HuffEncoder::from_freqs(&cd_freqs);

        let pair_bits = bits_for(pos_pairs.len().saturating_sub(1) as u64);
        let hot0_bits = bits_for(hot0_count.saturating_sub(1) as u64);
        let hot1_count = hot1_end - hot0_count;
        let hot1_bits = bits_for(hot1_count.saturating_sub(1) as u64);
        let cold_count = multi_strs.len() - hot1_end;
        let cold_bits = bits_for(cold_count.saturating_sub(1) as u64);

        // Second pass: encode ENTR bitstream and group bit offsets.
        let mut ew = BitWriter::with_capacity_bytes(entries.len() * 4);
        let mut group_bit_offs: Vec<u32> = Vec::with_capacity(key_count + 1);
        let mut p_cursor = 0usize;
        for &orig_k in &bfs_order {
            group_bit_offs.push(ew.bit_len() as u32);
            let glen = reading_ranges[orig_k].len();
            for pe in &prepared[p_cursor..p_cursor + glen] {
                if pe.is_first {
                    flag_first_huff.write(&mut ew, pe.flag_sym as usize);
                } else {
                    flag_rest_huff.write(&mut ew, pe.flag_sym as usize);
                }
                if pe.is_first || !pe.same_pair {
                    if (pe.pair as usize) < PAIR_DIRECT_SYMS {
                        pair_huff.write(&mut ew, pe.pair as usize);
                    } else {
                        pair_huff.write(&mut ew, PAIR_ESC_SYM);
                        ew.push_bits(u64::from(pe.pair), pair_bits);
                    }
                }
                if pe.is_first {
                    let base = i32::from(pair_base_cost[(pe.pair as usize).min(PAIR_BASE_CAP)]);
                    let zz = zigzag_encode(i32::from(pe.cost) - base);
                    let hi = (zz >> COST_FIRST_SHIFT) as usize;
                    if hi < COST_FIRST_MAX_HI {
                        cf_huff.write(&mut ew, hi);
                        ew.push_bits(
                            u64::from(zz & ((1 << COST_FIRST_SHIFT) - 1)),
                            COST_FIRST_SHIFT,
                        );
                    } else {
                        cf_huff.write(&mut ew, COST_FIRST_MAX_HI);
                        ew.push_bits(u64::from(pe.cost as u16), 16);
                    }
                } else {
                    let d = pe.cost_delta;
                    if d < 16 {
                        cd_huff.write(&mut ew, d as usize);
                    } else {
                        let b = 32 - (d as u32).leading_zeros();
                        let extra_bits = b - 1;
                        cd_huff.write(&mut ew, (16 + (b - 5)) as usize);
                        ew.push_bits((d as u64) & ((1u64 << extra_bits) - 1), extra_bits);
                    }
                }
                if pe.subkind == SUB_HOT0_MULTI {
                    ew.push_bits(u64::from(pe.multi_id), hot0_bits);
                } else if pe.subkind == SUB_HOT1_MULTI {
                    ew.push_bits(u64::from(pe.multi_id - hot0_count as u32), hot1_bits);
                } else if pe.subkind == SUB_COLD_MULTI {
                    ew.push_bits(u64::from(pe.multi_id - hot1_end as u32), cold_bits);
                }
            }
            p_cursor += glen;
        }
        group_bit_offs.push(ew.bit_len() as u32);
        let (entr_stream, _) = ew.finish();

        // Build Elias-Fano for group_bit_offs and unary bitvector for once_per_group.
        let ef_bytes = encode_elias_fano_stride(&group_bit_offs, 6);
        let once_bv_bits = key_count + once_strs.len();
        let mut once_bv_words = vec![0u64; once_bv_bits.div_ceil(64)];
        let mut bit_pos = 0usize;
        for &n_once in &once_per_group {
            for _ in 0..n_once {
                once_bv_words[bit_pos >> 6] |= 1u64 << (bit_pos & 63);
                bit_pos += 1;
            }
            bit_pos += 1; // 0-terminator for this group
        }
        let once_bv_bytes =
            encode_bitvec_stride(&once_bv_words, once_bv_bits, false, false, true, 7);

        let ff_t = flag_first_huff.encode_table();
        let fr_t = flag_rest_huff.encode_table();
        let ph_t = pair_huff.encode_table();
        let cf_t = cf_huff.encode_table();
        let cd_t = cd_huff.encode_table();

        let mut entr = Vec::with_capacity(
            ENTR_HEADER
                + flag_first_table.len() * 2
                + flag_rest_table.len() * 2
                + pair_base_cost.len() * 2
                + ff_t.len()
                + fr_t.len()
                + ph_t.len()
                + cf_t.len()
                + cd_t.len()
                + ef_bytes.len()
                + once_bv_bytes.len()
                + entr_stream.len(),
        );
        entr.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        entr.extend_from_slice(&(key_count as u32).to_le_bytes());
        entr.extend_from_slice(&(multi_strs.len() as u32).to_le_bytes());
        entr.extend_from_slice(&(hot0_count as u32).to_le_bytes());
        entr.extend_from_slice(&(hot1_end as u32).to_le_bytes());
        entr.extend_from_slice(&(entr_stream.len() as u32).to_le_bytes());
        entr.extend_from_slice(&(flag_first_table.len() as u16).to_le_bytes());
        entr.extend_from_slice(&(pair_base_cost.len() as u16).to_le_bytes());
        entr.extend_from_slice(&(COST_FIRST_MAX_HI as u16).to_le_bytes());
        entr.extend_from_slice(&[
            pair_bits as u8,
            hot0_bits as u8,
            hot1_bits as u8,
            cold_bits as u8,
        ]);
        entr.extend_from_slice(&(flag_rest_table.len() as u16).to_le_bytes());
        entr.extend_from_slice(&[0u8; 12]);
        for &f in &flag_first_table {
            entr.extend_from_slice(&f.to_le_bytes());
        }
        for &f in &flag_rest_table {
            entr.extend_from_slice(&f.to_le_bytes());
        }
        for &c in &pair_base_cost {
            entr.extend_from_slice(&c.to_le_bytes());
        }
        entr.extend_from_slice(&ff_t);
        entr.extend_from_slice(&fr_t);
        entr.extend_from_slice(&ph_t);
        entr.extend_from_slice(&cf_t);
        entr.extend_from_slice(&cd_t);
        entr.extend_from_slice(&ef_bytes);
        entr.extend_from_slice(&once_bv_bytes);
        entr.extend_from_slice(&entr_stream);

        // 5. Build STRS, POSP, CONN, POSC, POSN, SEGB, COLL, BDRY.
        let strs = strings::encode(&multi_strs, &once_strs)?;

        let mut posp = Vec::with_capacity(4 + pos_pairs.len() * 4);
        posp.extend_from_slice(&(pos_pairs.len() as u32).to_le_bytes());
        for (lid, rid) in pos_pairs {
            posp.extend_from_slice(&lid.to_le_bytes());
            posp.extend_from_slice(&rid.to_le_bytes());
        }

        if conn.size > u16::MAX as usize {
            return Err(format_err(format!(
                "connection matrix too large: {}",
                conn.size
            )));
        }
        let conn_bytes = connection::encode(&conn);

        let mut posc = Vec::with_capacity(4 + self.pos_names.len());
        posc.extend_from_slice(&(self.pos_names.len() as u32).to_le_bytes());
        for name in &self.pos_names {
            posc.push(PosClass::classify(name) as u8);
        }

        let posn = encode_posn(&self.pos_names);

        let mut segb = Vec::new();
        if let Some(table) = &self.boundaries {
            if table.size != conn.size {
                return Err(format_err(format!(
                    "segmenter size {} does not match connection size {}",
                    table.size, conn.size
                )));
            }
            segb = encode_segb(table);
        }
        let coll = if self.collocations.is_empty() {
            Vec::new()
        } else {
            let mut items = self.collocations.clone();
            items.sort();
            items.dedup();
            Set::from_iter(items)?.as_fst().as_bytes().to_vec()
        };

        let mut bdry = Vec::new();
        if let Some(table) = &self.penalties {
            if table.prefix.len() != conn.size || table.suffix.len() != conn.size {
                return Err(format_err(format!(
                    "boundary penalty size ({}, {}) does not match connection size {}",
                    table.prefix.len(),
                    table.suffix.len(),
                    conn.size
                )));
            }
            bdry.reserve(4 + conn.size * 4);
            bdry.extend_from_slice(&(conn.size as u32).to_le_bytes());
            for &p in &table.prefix {
                bdry.extend_from_slice(&p.to_le_bytes());
            }
            for &s in &table.suffix {
                bdry.extend_from_slice(&s.to_le_bytes());
            }
        }

        let mut lexb = Vec::new();
        if let Some((entries, scale)) = &self.lex_bigrams {
            lexb = crate::lex::encode_lex_bigrams(entries, *scale);
        }

        let symb = if self.symbols.is_empty() {
            Vec::new()
        } else {
            crate::symbols::encode_symbols(&self.symbols)
        };

        let typo = match &self.typing_model {
            Some(model) if !model.entries.is_empty() => crate::typing::encode_typing_model(model),
            _ => Vec::new(),
        };

        let zqry = crate::zero_query::encode_zero_query(&self.zero_query);

        let mut sections: Vec<([u8; 4], &[u8])> = vec![
            (TAG_KEYS, &keys_bytes),
            (TAG_POSP, &posp),
            (TAG_ENTR, &entr),
            (TAG_STRS, &strs),
            (TAG_CONN, &conn_bytes),
            (TAG_POSC, &posc),
            (TAG_POSN, &posn),
        ];
        if self.boundaries.is_some() {
            sections.push((TAG_SEGB, &segb));
        }
        if !self.collocations.is_empty() {
            sections.push((TAG_COLL, &coll));
        }
        if self.penalties.is_some() {
            sections.push((TAG_BDRY, &bdry));
        }
        if self.lex_bigrams.is_some() {
            sections.push((TAG_LEXB, &lexb));
        }
        if !self.symbols.is_empty() {
            sections.push((TAG_SYMB, &symb));
        }
        if !typo.is_empty() {
            sections.push((TAG_TYPO, &typo));
        }
        if zqry.len() >= 4 && read_u32(&zqry, 0) > 0 {
            sections.push((TAG_ZQRY, &zqry));
        }
        let sums_body = [0u8; 8];
        sections.push((TAG_SUMS, &sums_body));
        let mut out = Vec::new();
        out.extend_from_slice(&MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&(sections.len() as u32).to_le_bytes());
        let mut offset = HEADER_SIZE + sections.len() * SECTION_ENTRY_SIZE;
        let mut placed = Vec::with_capacity(sections.len());
        for (tag, body) in &sections {
            offset = offset.div_ceil(8) * 8;
            out.extend_from_slice(tag);
            out.extend_from_slice(&(offset as u64).to_le_bytes());
            out.extend_from_slice(&(body.len() as u64).to_le_bytes());
            placed.push(offset);
            offset += body.len();
        }
        for ((_, body), &at) in sections.iter().zip(&placed) {
            out.resize(at, 0);
            out.extend_from_slice(body);
        }
        let at = *placed.last().expect("SUMS section is always present");
        let checksum = file_checksum(&out, at);
        out[at..at + 8].copy_from_slice(&checksum.to_le_bytes());
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn str_off(tail: u32) -> usize {
        (tail & STR_ID_MASK) as usize
    }

    fn subset_bytes() -> Vec<u8> {
        let mut b = DictionaryBuilder::new();
        let (e0, _) =
            crate::mozc::parse_dictionary_tsv(include_str!("../../../data/test/dictionary00.txt"));
        let (e1, _) =
            crate::mozc::parse_dictionary_tsv(include_str!("../../../data/test/dictionary01.txt"));
        b.add_entries(e0);
        b.add_entries(e1);
        b.set_connection(
            crate::mozc::parse_connection_single_column(include_str!(
                "../../../data/test/connection_single_column.txt"
            ))
            .unwrap(),
        );
        b.set_pos_names(
            crate::pos::parse_id_def(include_str!("../../../data/test/id.def")).unwrap(),
        );
        b.build().unwrap()
    }

    fn subset() -> Dictionary {
        Dictionary::from_bytes(subset_bytes()).unwrap()
    }

    #[test]
    fn checksum_rejects_corrupted_file() {
        let bytes = subset_bytes();
        assert!(Dictionary::from_bytes(bytes.clone()).is_ok());
        let mut bad = bytes;
        let mid = bad.len() / 2;
        bad[mid] ^= 0x01;
        let err = match Dictionary::from_bytes(bad) {
            Err(err) => err,
            Ok(_) => panic!("corrupted dictionary was accepted"),
        };
        assert!(
            err.to_string().contains("checksum"),
            "expected checksum error, got: {err}"
        );
    }

    #[test]
    fn dictionaries_without_sums_are_accepted() {
        let mut bytes = subset_bytes();
        let sec_count = read_u32(&bytes, 12) as usize;
        let mut found = false;
        for i in 0..sec_count {
            let at = HEADER_SIZE + i * SECTION_ENTRY_SIZE;
            if bytes[at..at + 4] == TAG_SUMS {
                bytes[at..at + 4].copy_from_slice(b"OLDS");
                found = true;
                break;
            }
        }
        assert!(found, "SUMS section is missing");
        assert!(Dictionary::from_bytes(bytes).is_ok());
    }

    #[test]
    fn file_checksum_known_answers() {
        assert_eq!(file_checksum(&[], 0), 0xf2b2_281e_88fe_d2f0);
        assert_eq!(file_checksum(b"abcdefghij", 0), 0xdc05_bee1_d0fc_1f14);
    }

    #[test]
    fn file_checksum_ignores_hole() {
        let mut a = [0u8; 24];
        for (i, byte) in a.iter_mut().enumerate() {
            *byte = i as u8;
        }
        let mut b = a;
        b[8..16].fill(0xFF);
        assert_eq!(file_checksum(&a, 8), file_checksum(&b, 8));
    }

    #[test]
    fn lookup_sorted_by_cost() {
        let dict = subset();
        let tokens = dict.lookup("きょう");
        let surfaces: Vec<&str> = tokens.iter().map(|t| &*t.surface).collect();
        assert_eq!(surfaces, vec!["今日", "京", "強", "教"]);
        assert_eq!(tokens[0].cost, 3000);
        assert_eq!(tokens[0].lid, 2);
    }

    #[test]
    fn lookup_missing() {
        let dict = subset();
        assert!(dict.lookup("ぬ").is_empty());
    }

    #[test]
    fn common_prefix() {
        let dict = subset();
        let input = "てんきです";
        let matches = dict.common_prefix_search(input);
        let lens: Vec<usize> = matches.iter().map(|m| m.len).collect();
        assert_eq!(lens, vec![6, 9]);
        let first_surfaces: Vec<String> = matches
            .iter()
            .map(|m| {
                dict.tokens(&input[..m.len], m.first, m.count)
                    .next()
                    .unwrap()
                    .surface
                    .into_owned()
            })
            .collect();
        assert_eq!(first_surfaces, vec!["点", "天気"]);
    }

    /// Stored surfaces share their pool string when they differ only in a prefix/suffix
    /// matching the reading (書く / 書き -> 書), and every accessor sees the full surface.
    #[test]
    fn stored_surfaces_share_the_reading_suffix() {
        let words = [
            ("かく", "書く"),
            ("かき", "書き"),
            ("たべさせられる", "食べさせられる"),
            ("おかし", "かし"),
            ("あいう", "あいウ"),
            ("ねこ1", "猫1"),
            ("いっか", "\u{20B9F}か"),
            (
                "ながいおくりがなのあるごくごくまれなことば",
                "長いおくりがなのあるごくごくまれなことば",
            ),
            ("ごーるでんうぃーく", "ゴールデン・ウィーク"),
            ("てれびをみる", "テレビを見る"),
        ];
        let mut b = DictionaryBuilder::new();
        b.add_entries(
            words
                .iter()
                .map(|&(reading, surface)| RawEntry {
                    reading: reading.into(),
                    lid: 1,
                    rid: 1,
                    cost: 100,
                    surface: surface.into(),
                })
                .collect(),
        );
        b.set_connection(ConnectionMatrix {
            size: 2,
            costs: vec![0; 4],
        });
        b.set_pos_names(vec!["BOS/EOS,*".into(), "名詞,一般".into()]);
        let dict = Dictionary::from_bytes(b.build().unwrap()).unwrap();

        let mut offsets = Vec::new();
        for &(reading, surface) in &words {
            let tokens = dict.lookup(reading);
            assert_eq!(tokens.len(), 1, "{reading}");
            assert_eq!(&*tokens[0].surface, surface, "{reading}");
            let first = dict.lookup_group(reading).unwrap();
            dict.for_each_group_entry(first, |m| {
                assert!(m.is_stored(), "{reading}");
                let mut out = String::from("x");
                dict.push_entry_surface(reading, m.tail, &mut out);
                assert_eq!(out, format!("x{surface}"), "{reading}");
                assert!(dict.entry_surface_eq(reading, m.tail, surface), "{reading}");
                assert!(
                    !dict.entry_surface_eq(reading, m.tail, &format!("{surface}あ")),
                    "{reading}"
                );
                assert!(
                    !dict.entry_surface_eq(
                        reading,
                        m.tail,
                        &surface.chars().skip(1).collect::<String>()
                    ),
                    "{reading}"
                );
                assert_eq!(
                    dict.entry_surface_has_ascii_digit(reading, m.tail),
                    surface.bytes().any(|b| b.is_ascii_digit()),
                    "{reading}"
                );
                offsets.push(str_off(m.tail));
            });
        }
        assert_eq!(offsets[0], offsets[1], "書く and 書き share 書");
    }

    /// Many distinct chars roundtrip cleanly and a corrupt char table is rejected at load.
    #[test]
    fn two_byte_char_codes_roundtrip() {
        let kanji: Vec<char> = (0x4E00u32..0x4E00 + 600)
            .filter_map(char::from_u32)
            .collect();
        let mut entries = Vec::new();
        for (i, pair) in kanji.chunks(2).enumerate() {
            let surface: String = std::iter::repeat_n(pair[0], 1 + (300 - i) / 50)
                .chain([pair[1]])
                .collect();
            entries.push(RawEntry {
                reading: format!("か{i:03}"),
                lid: 1,
                rid: 1,
                cost: 100,
                surface,
            });
        }
        let mut b = DictionaryBuilder::new();
        b.add_entries(entries.clone());
        b.set_connection(ConnectionMatrix {
            size: 2,
            costs: vec![0; 4],
        });
        b.set_pos_names(vec!["BOS/EOS,*".into(), "名詞,一般".into()]);
        let bytes = b.build().unwrap();
        let dict = Dictionary::from_bytes(bytes.clone()).unwrap();
        for e in &entries {
            let tokens = dict.lookup(&e.reading);
            assert_eq!(&*tokens[0].surface, e.surface.as_str(), "{}", e.reading);
        }

        // Locate STRS section and corrupt the first char table entry into a surrogate.
        let mut bad = bytes;
        let sec_count = read_u32(&bad, 12) as usize;
        let mut strs_off = 0usize;
        for i in 0..sec_count {
            let at = HEADER_SIZE + i * SECTION_ENTRY_SIZE;
            if bad[at..at + 4] == TAG_STRS {
                strs_off = read_u64(&bad, at + 4) as usize;
                break;
            }
        }
        let at = strs_off + 20; // right after STRS 20-byte header
        bad[at..at + 4].copy_from_slice(&0xD800u32.to_le_bytes());
        assert!(Dictionary::from_bytes(bad).is_err());
    }

    /// Packed entry records keep every field: negative costs, many POS pairs, all
    /// surface kinds and group ends; a corrupt ENTR section is rejected.
    #[test]
    fn packed_entries_roundtrip() {
        let mut entries = Vec::new();
        for i in 0..699u16 {
            entries.push(RawEntry {
                reading: format!("あ{}", i / 3),
                lid: i % 40,
                rid: (i * 7) % 40,
                cost: (i as i16) * 37 - 9000,
                surface: match i % 3 {
                    0 => format!("あ{}", i / 3),
                    1 => format!("ア{}", i / 3),
                    _ => format!("亜{i}"),
                },
            });
        }
        let mut b = DictionaryBuilder::new();
        b.add_entries(entries.clone());
        b.set_connection(ConnectionMatrix {
            size: 40,
            costs: vec![0; 1600],
        });
        b.set_pos_names((0..40).map(|i| format!("名詞,{i}")).collect());
        let bytes = b.build().unwrap();
        let dict = Dictionary::from_bytes(bytes.clone()).unwrap();
        assert_eq!(dict.entry_count(), entries.len());
        assert!(
            dict.entr.stream.len() < entries.len() * 8,
            "entry stream {} bytes too large",
            dict.entr.stream.len()
        );
        for e in &entries {
            let tokens = dict.lookup(&e.reading);
            assert!(
                tokens.iter().any(|t| t.lid == e.lid
                    && t.rid == e.rid
                    && t.cost == e.cost
                    && t.surface == e.surface),
                "{} {}",
                e.reading,
                e.surface
            );
            assert_eq!(tokens.len(), 3, "{}", e.reading);
        }

        let mut bad = bytes;
        let sec_count = read_u32(&bad, 12) as usize;
        let mut entr_off = 0usize;
        for i in 0..sec_count {
            let at = HEADER_SIZE + i * SECTION_ENTRY_SIZE;
            if bad[at..at + 4] == TAG_ENTR {
                entr_off = read_u64(&bad, at + 4) as usize;
                break;
            }
        }
        bad[entr_off + 20..entr_off + 24].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(Dictionary::from_bytes(bad).is_err());
    }

    /// The kana jump tables must agree with a plain trie walk.
    #[test]
    fn prefix_groups_agree_with_fst_walk() {
        let dict = subset();
        let mut cache = Kana2Cache::default();
        cache.prepare(1);
        for input in [
            "いいてんき",
            "です",
            "でしょう",
            "はい",
            "きょうは",
            "てんきです",
            "ぬ",
            "ア",
        ] {
            let want: Vec<(usize, u32)> = dict
                .common_prefix_search(input)
                .iter()
                .map(|m| (m.len, m.first))
                .collect();
            let mut plain = Vec::new();
            dict.for_each_prefix_group(input, |len, first| plain.push((len, first)));
            for pass in 0..2 {
                let mut cached = Vec::new();
                dict.for_each_prefix_group_cached(input, &mut cache, |len, first| {
                    cached.push((len, first))
                });
                assert_eq!(cached, want, "{input} pass {pass}");
            }
            assert_eq!(plain, want, "{input}");
        }
    }

    #[test]
    fn common_prefix_multi_file() {
        let dict = subset();
        let m1 = dict.common_prefix_search("ひほん");
        assert_eq!(m1.iter().map(|m| m.len).collect::<Vec<_>>(), vec![3]);
        let m2 = dict.common_prefix_search("ほん");
        assert_eq!(m2.iter().map(|m| m.len).collect::<Vec<_>>(), vec![6]);
    }

    #[test]
    fn connection_and_pos() {
        let dict = subset();
        assert_eq!(dict.connection_size(), 22);
        assert_eq!(dict.connection_cost(2, 6), 200);
        assert_eq!(dict.connection_cost(0, 0), 0);
        assert_eq!(dict.connection_cost(99, 0), i16::MAX as i32);
        assert_eq!(dict.pos_class(6), PosClass::Particle);
        assert_eq!(dict.pos_name(1), "名詞,一般,*,*,*,*,*");
        assert_eq!(dict.find_pos("名詞,数"), Some(4));
        assert_eq!(dict.pos_class(999), PosClass::Other);
    }

    #[test]
    fn predictive() {
        let dict = subset();
        let results = dict.predictive_search("にほん", 10);
        let readings: Vec<&str> = results.iter().map(|(r, _)| r.as_str()).collect();
        assert_eq!(readings, vec!["にほん", "にほんご"]);
    }

    #[test]
    fn dedup_keeps_lowest_cost() {
        let mut b = DictionaryBuilder::new();
        b.add_entries(vec![
            RawEntry {
                reading: "あ".into(),
                lid: 1,
                rid: 1,
                cost: 500,
                surface: "亜".into(),
            },
            RawEntry {
                reading: "あ".into(),
                lid: 1,
                rid: 1,
                cost: 300,
                surface: "亜".into(),
            },
            RawEntry {
                reading: "あ".into(),
                lid: 1,
                rid: 1,
                cost: 400,
                surface: "阿".into(),
            },
        ]);
        b.set_connection(ConnectionMatrix {
            size: 2,
            costs: vec![0, 0, 0, 0],
        });
        b.set_pos_names(vec!["BOS/EOS,*".into(), "名詞,一般".into()]);
        let dict = Dictionary::from_bytes(b.build().unwrap()).unwrap();
        let tokens = dict.lookup("あ");
        assert_eq!(tokens.len(), 2);
        assert_eq!(tokens[0].surface, "亜");
        assert_eq!(tokens[0].cost, 300);
        assert_eq!(tokens[1].surface, "阿");
    }

    #[test]
    fn build_requires_connection() {
        let b = DictionaryBuilder::new();
        assert!(matches!(b.build(), Err(DictError::Format(_))));
    }

    #[test]
    fn lex_bigram_cost_by_hash_matches_pair_hash() {
        use crate::lex::{LEX_TAG_ADJ, LEX_TAG_NOUN, LEX_TAG_VERB};

        let build = |with_lex: bool| {
            let mut b = DictionaryBuilder::new();
            b.add_entries(vec![RawEntry {
                reading: "あめ".into(),
                lid: 1,
                rid: 1,
                cost: 100,
                surface: "雨".into(),
            }]);
            b.set_connection(ConnectionMatrix {
                size: 2,
                costs: vec![0; 4],
            });
            b.set_pos_names(vec!["BOS/EOS,*".into(), "名詞,一般".into()]);
            if with_lex {
                let h1 = crate::lex::lex_pair_hash(LEX_TAG_NOUN, "雨", LEX_TAG_VERB, "降");
                let h2 = crate::lex::lex_pair_hash(LEX_TAG_ADJ, "熱", LEX_TAG_NOUN, "スープ");
                b.set_lex_bigrams(vec![(h1, -480), (h2, 320)], 16);
            }
            Dictionary::from_bytes(b.build().unwrap()).unwrap()
        };

        let dict = build(true);
        assert!(dict.has_lex_bigrams());
        let entries = [
            (LEX_TAG_NOUN, "雨", LEX_TAG_VERB, "降", -480),
            (LEX_TAG_ADJ, "熱", LEX_TAG_NOUN, "スープ", 320),
        ];
        for &(tag1, stem1, tag2, stem2, expected) in &entries {
            let hash = crate::lex::lex_pair_hash(tag1, stem1, tag2, stem2);
            assert_eq!(
                dict.lex_bigram_cost_by_hash(hash),
                expected,
                "{stem1:?} -> {stem2:?}"
            );
            assert_eq!(
                dict.lex_bigram_cost_by_hash(hash),
                dict.lex_bigram_cost(tag1, stem1, tag2, stem2),
                "{stem1:?} -> {stem2:?}"
            );
        }
        let missing = crate::lex::lex_pair_hash(LEX_TAG_NOUN, "犬", LEX_TAG_VERB, "走");
        assert_eq!(dict.lex_bigram_cost_by_hash(missing), 0);

        let dict = build(false);
        assert!(!dict.has_lex_bigrams());
        let hash = crate::lex::lex_pair_hash(LEX_TAG_NOUN, "雨", LEX_TAG_VERB, "降");
        assert_eq!(dict.lex_bigram_cost_by_hash(hash), 0);
        assert_eq!(
            dict.lex_bigram_cost(LEX_TAG_NOUN, "雨", LEX_TAG_VERB, "降"),
            0
        );
    }

    #[test]
    fn symbols_roundtrip_through_builder() {
        use crate::symbols::{RawSymbolEntry, SymbolEntry, SymbolKind};

        let build = |with_symbols: bool| {
            let mut b = DictionaryBuilder::new();
            b.add_entries(vec![RawEntry {
                reading: "あめ".into(),
                lid: 1,
                rid: 1,
                cost: 100,
                surface: "雨".into(),
            }]);
            b.set_connection(ConnectionMatrix {
                size: 2,
                costs: vec![0; 4],
            });
            b.set_pos_names(vec!["BOS/EOS,*".into(), "名詞,一般".into()]);
            if with_symbols {
                b.add_symbols(vec![
                    RawSymbolEntry {
                        reading: "やじるし".into(),
                        surface: "→".into(),
                        kind: SymbolKind::Symbol,
                    },
                    RawSymbolEntry {
                        reading: "えがお".into(),
                        surface: "😀".into(),
                        kind: SymbolKind::Emoji,
                    },
                    RawSymbolEntry {
                        reading: "えがお".into(),
                        surface: "😁".into(),
                        kind: SymbolKind::Emoji,
                    },
                    RawSymbolEntry {
                        reading: "えがお".into(),
                        surface: "😀".into(),
                        kind: SymbolKind::Emoji,
                    },
                    RawSymbolEntry {
                        reading: "かお".into(),
                        surface: "(^^)".into(),
                        kind: SymbolKind::Emoticon,
                    },
                ]);
            }
            Dictionary::from_bytes(b.build().unwrap()).unwrap()
        };

        let dict = build(true);
        assert!(dict.has_symbols());
        assert_eq!(dict.symbol_count(), 4);
        assert_eq!(
            dict.lookup_symbols("えがお"),
            vec![
                SymbolEntry {
                    surface: "😀",
                    kind: SymbolKind::Emoji,
                },
                SymbolEntry {
                    surface: "😁",
                    kind: SymbolKind::Emoji,
                },
            ]
        );
        assert_eq!(
            dict.lookup_symbols("やじるし"),
            vec![SymbolEntry {
                surface: "→",
                kind: SymbolKind::Symbol,
            }]
        );
        assert_eq!(
            dict.lookup_symbols("かお"),
            vec![SymbolEntry {
                surface: "(^^)",
                kind: SymbolKind::Emoticon,
            }]
        );
        assert!(dict.lookup_symbols("みつからない").is_empty());
        let mut seen = Vec::new();
        dict.for_each_symbol("えがお", |surface, kind| {
            seen.push((surface.to_string(), kind))
        });
        assert_eq!(
            seen,
            vec![
                ("😀".to_string(), SymbolKind::Emoji),
                ("😁".to_string(), SymbolKind::Emoji),
            ]
        );
        let mut none = 0;
        dict.for_each_symbol("みつからない", |_, _| none += 1);
        assert_eq!(none, 0);

        let dict = build(false);
        assert!(!dict.has_symbols());
        assert_eq!(dict.symbol_count(), 0);
        assert!(dict.lookup_symbols("えがお").is_empty());
        let mut none = 0;
        dict.for_each_symbol("えがお", |_, _| none += 1);
        assert_eq!(none, 0);
    }

    #[test]
    fn zero_query_roundtrip_through_builder() {
        use crate::zero_query::{RawZeroQueryEntry, ZeroQueryKind};

        let build = |with_zero_query: bool| {
            let mut b = DictionaryBuilder::new();
            b.add_entries(vec![RawEntry {
                reading: "あめ".into(),
                lid: 1,
                rid: 1,
                cost: 100,
                surface: "雨".into(),
            }]);
            b.set_connection(ConnectionMatrix {
                size: 2,
                costs: vec![0; 4],
            });
            b.set_pos_names(vec!["BOS/EOS,*".into(), "名詞,一般".into()]);
            if with_zero_query {
                b.add_zero_query(vec![
                    RawZeroQueryEntry {
                        kind: ZeroQueryKind::General,
                        key: "きょう".into(),
                        values: vec!["今日".into(), "京".into()],
                    },
                    RawZeroQueryEntry {
                        kind: ZeroQueryKind::General,
                        key: "きょう".into(),
                        values: vec!["強".into(), "今日".into()],
                    },
                    RawZeroQueryEntry {
                        kind: ZeroQueryKind::Number,
                        key: "default".into(),
                        values: vec!["個".into()],
                    },
                    RawZeroQueryEntry {
                        kind: ZeroQueryKind::Number,
                        key: "1".into(),
                        values: vec!["月".into()],
                    },
                    RawZeroQueryEntry {
                        kind: ZeroQueryKind::General,
                        key: String::new(),
                        values: vec!["invalid".into()],
                    },
                ]);
            }
            Dictionary::from_bytes(b.build().unwrap()).unwrap()
        };

        let dict = build(true);
        assert!(dict.has_zero_query());
        assert_eq!(dict.zero_query_count(), 5);
        assert_eq!(dict.zero_query_max_key_chars(), 3);
        assert_eq!(
            dict.lookup_zero_query(ZeroQueryKind::General, "きょう"),
            vec!["今日", "京", "強"]
        );
        assert_eq!(
            dict.lookup_zero_query(ZeroQueryKind::Number, "default"),
            vec!["個"]
        );
        assert_eq!(
            dict.lookup_zero_query(ZeroQueryKind::Number, "1"),
            vec!["月"]
        );
        assert!(
            dict.lookup_zero_query(ZeroQueryKind::General, "default")
                .is_empty()
        );
        assert!(
            dict.lookup_zero_query(ZeroQueryKind::General, "missing")
                .is_empty()
        );
        let mut seen = Vec::new();
        dict.for_each_zero_query(ZeroQueryKind::General, "きょう", |value| {
            seen.push(value.to_string())
        });
        assert_eq!(seen, vec!["今日", "京", "強"]);
        let mut none = 0;
        dict.for_each_zero_query(ZeroQueryKind::General, "missing", |_| none += 1);
        assert_eq!(none, 0);

        let dict = build(false);
        assert!(!dict.has_zero_query());
        assert_eq!(dict.zero_query_count(), 0);
        assert_eq!(dict.zero_query_max_key_chars(), 0);
        assert!(
            dict.lookup_zero_query(ZeroQueryKind::General, "きょう")
                .is_empty()
        );
        let mut none = 0;
        dict.for_each_zero_query(ZeroQueryKind::General, "きょう", |_| none += 1);
        assert_eq!(none, 0);
    }

    #[test]
    fn empty_zero_query_is_not_written() {
        use crate::zero_query::{RawZeroQueryEntry, ZeroQueryKind};

        let mut b = DictionaryBuilder::new();
        b.set_connection(ConnectionMatrix {
            size: 2,
            costs: vec![0; 4],
        });
        b.set_pos_names(vec!["BOS/EOS,*".into(), "名詞,一般".into()]);
        b.add_zero_query(vec![RawZeroQueryEntry {
            kind: ZeroQueryKind::General,
            key: String::new(),
            values: vec!["invalid".into()],
        }]);
        let dict = Dictionary::from_bytes(b.build().unwrap()).unwrap();
        assert!(!dict.has_zero_query());
        assert_eq!(dict.zero_query_count(), 0);
    }

    #[test]
    fn typing_model_roundtrip_through_builder() {
        let build = |with_typing: bool| {
            let mut b = DictionaryBuilder::new();
            b.add_entries(vec![RawEntry {
                reading: "あめ".into(),
                lid: 1,
                rid: 1,
                cost: 100,
                surface: "雨".into(),
            }]);
            b.set_connection(ConnectionMatrix {
                size: 2,
                costs: vec![0; 4],
            });
            b.set_pos_names(vec!["BOS/EOS,*".into(), "名詞,一般".into()]);
            if with_typing {
                b.set_typing_model(
                    crate::typing::parse_typing_tsv("a\t100\nb\t200\n^a\t50\nUNDEFINED\t5000\n")
                        .unwrap(),
                );
            }
            Dictionary::from_bytes(b.build().unwrap()).unwrap()
        };

        let dict = build(true);
        assert!(dict.has_typing_model());
        assert_eq!(dict.typing_model_count(), 3);
        assert_eq!(dict.typing_base_cost(), 50);
        assert_eq!(dict.typing_default_cost(), 5_000);
        assert_eq!(dict.typing_lookup(b"a"), Some(100));
        assert_eq!(dict.typing_lookup(b"b"), Some(200));
        assert_eq!(dict.typing_lookup(b"c"), None);
        assert_eq!(dict.typing_step_cost(0, 0, b'a'), Some(50));
        assert_eq!(dict.typing_step_cost(b'x', b'a', b'b'), Some(800));
        assert_eq!(dict.typing_step_cost(0, 0, b'z'), Some(5_000));

        let dict = build(false);
        assert!(!dict.has_typing_model());
        assert_eq!(dict.typing_model_count(), 0);
        assert_eq!(dict.typing_base_cost(), 0);
        assert_eq!(dict.typing_default_cost(), 0);
        assert_eq!(dict.typing_lookup(b"a"), None);
        assert_eq!(dict.typing_step_cost(0, 0, b'a'), None);
    }

    #[test]
    fn empty_typing_model_is_not_written() {
        let mut b = DictionaryBuilder::new();
        b.set_connection(ConnectionMatrix {
            size: 2,
            costs: vec![0; 4],
        });
        b.set_pos_names(vec!["BOS/EOS,*".into(), "名詞,一般".into()]);
        b.set_typing_model(crate::typing::RawTypingModel {
            entries: Vec::new(),
            default_cost: 5_000,
            base_cost: 1_500,
        });
        let dict = Dictionary::from_bytes(b.build().unwrap()).unwrap();
        assert!(!dict.has_typing_model());
        assert_eq!(dict.typing_model_count(), 0);
    }

    #[test]
    fn rejects_bad_magic() {
        assert!(matches!(
            Dictionary::from_bytes(vec![0u8; 64]),
            Err(DictError::Format(_))
        ));
    }

    #[test]
    fn pos_id_out_of_range() {
        let mut b = DictionaryBuilder::new();
        b.add_entries(vec![RawEntry {
            reading: "あ".into(),
            lid: 5,
            rid: 0,
            cost: 100,
            surface: "亜".into(),
        }]);
        b.set_connection(ConnectionMatrix {
            size: 2,
            costs: vec![0, 0, 0, 0],
        });
        b.set_pos_names(vec!["BOS/EOS,*".into(), "名詞,一般".into()]);
        assert!(matches!(b.build(), Err(DictError::Format(_))));
    }

    #[test]
    fn segmenter_roundtrip() {
        let mut b = DictionaryBuilder::new();
        let (e0, _) =
            crate::mozc::parse_dictionary_tsv(include_str!("../../../data/test/dictionary00.txt"));
        let (e1, _) =
            crate::mozc::parse_dictionary_tsv(include_str!("../../../data/test/dictionary01.txt"));
        b.add_entries(e0);
        b.add_entries(e1);
        b.set_connection(
            crate::mozc::parse_connection_single_column(include_str!(
                "../../../data/test/connection_single_column.txt"
            ))
            .unwrap(),
        );
        let pos_names =
            crate::pos::parse_id_def(include_str!("../../../data/test/id.def")).unwrap();
        let rules =
            crate::segmenter::parse_segmenter_def(include_str!("../../../data/test/segmenter.def"))
                .unwrap();
        let boundaries = crate::segmenter::compile_boundaries(&rules, &pos_names).unwrap();
        b.set_pos_names(pos_names);
        b.set_boundaries(boundaries.clone());
        let dict = Dictionary::from_bytes(b.build().unwrap()).unwrap();
        assert!(dict.has_segmenter());
        assert_eq!(dict.is_boundary(2, 6), Some(false));
        assert_eq!(dict.is_boundary(6, 1), Some(true));
        assert_eq!(dict.is_boundary(14, 1), Some(false));
        for r in 0..boundaries.size as u16 {
            for l in 0..boundaries.size as u16 {
                assert_eq!(dict.is_boundary(r, l), Some(boundaries.get(r, l)));
            }
        }
        assert_eq!(dict.is_boundary(boundaries.size as u16, 0), Some(true));
        assert_eq!(dict.is_boundary(0, boundaries.size as u16), Some(true));
    }

    #[test]
    fn segmenter_all_rows_equal_encodes_single_row_class() {
        let size = 4usize;
        let mut bits = vec![0u8; (size * size).div_ceil(8)];
        for r in 0..size {
            for l in 0..size {
                if l % 2 == 0 {
                    let bit = r * size + l;
                    bits[bit / 8] |= 1 << (bit % 8);
                }
            }
        }
        let table = BoundaryTable { size, bits };
        let encoded = encode_segb(&table);
        assert_eq!(read_u32(&encoded, 0), size as u32);
        assert_eq!(read_u32(&encoded, 4), 1);
        assert_eq!(read_u32(&encoded, 8), 2);

        let mut b = DictionaryBuilder::new();
        b.set_connection(ConnectionMatrix {
            size,
            costs: vec![0; size * size],
        });
        b.set_pos_names(vec!["BOS/EOS,*".into(); size]);
        b.set_boundaries(table.clone());
        let dict = Dictionary::from_bytes(b.build().unwrap()).unwrap();
        for r in 0..size as u16 {
            for l in 0..size as u16 {
                assert_eq!(dict.is_boundary(r, l), Some(table.get(r, l)));
            }
        }
        assert_eq!(dict.is_boundary(size as u16, 0), Some(true));
    }

    #[test]
    fn no_segmenter_section() {
        let dict = subset();
        assert!(!dict.has_segmenter());
        assert_eq!(dict.is_boundary(1, 2), None);
    }

    #[test]
    fn segmenter_size_mismatch() {
        let mut b = DictionaryBuilder::new();
        b.set_connection(
            crate::mozc::parse_connection_single_column(include_str!(
                "../../../data/test/connection_single_column.txt"
            ))
            .unwrap(),
        );
        b.set_pos_names(
            crate::pos::parse_id_def(include_str!("../../../data/test/id.def")).unwrap(),
        );
        b.set_boundaries(BoundaryTable {
            size: 3,
            bits: vec![0u8; 2],
        });
        assert!(matches!(b.build(), Err(DictError::Format(_))));
    }

    #[test]
    fn collocation_roundtrip() {
        let mut b = DictionaryBuilder::new();
        let (e0, _) =
            crate::mozc::parse_dictionary_tsv(include_str!("../../../data/test/dictionary00.txt"));
        let (e1, _) =
            crate::mozc::parse_dictionary_tsv(include_str!("../../../data/test/dictionary01.txt"));
        b.add_entries(e0);
        b.add_entries(e1);
        b.set_connection(
            crate::mozc::parse_connection_single_column(include_str!(
                "../../../data/test/connection_single_column.txt"
            ))
            .unwrap(),
        );
        b.set_pos_names(
            crate::pos::parse_id_def(include_str!("../../../data/test/id.def")).unwrap(),
        );
        b.set_collocations(vec![
            "機械が止まる".into(),
            "風邪をひく".into(),
            "機械が止まる".into(),
        ]);
        let dict = Dictionary::from_bytes(b.build().unwrap()).unwrap();
        assert_eq!(dict.collocation_count(), 2);
        assert!(dict.has_collocation("機械が", "止まる"));
        assert!(dict.has_collocation("機械", "が止まる"));
        assert!(!dict.has_collocation("機会が", "止まる"));
        assert!(!dict.has_collocation("", "機械が止まる"));
    }

    #[test]
    fn no_collocation_section() {
        let dict = subset();
        assert_eq!(dict.collocation_count(), 0);
        assert!(!dict.has_collocation("機械が", "止まる"));
    }

    #[test]
    fn penalties_roundtrip() {
        let mut b = DictionaryBuilder::new();
        b.set_connection(ConnectionMatrix {
            size: 3,
            costs: vec![0; 9],
        });
        b.set_pos_names(vec![
            "BOS/EOS,*".into(),
            "名詞,一般,*,*,*,*,*".into(),
            "名詞,数,漢数字,*,*,*,*".into(),
        ]);
        b.set_penalties(PenaltyTable {
            prefix: vec![0, 800, 150],
            suffix: vec![0, 300, 1000],
        });
        let dict = Dictionary::from_bytes(b.build().unwrap()).unwrap();
        assert!(dict.has_penalties());
        assert_eq!(dict.prefix_penalty(0), 0);
        assert_eq!(dict.prefix_penalty(1), 800);
        assert_eq!(dict.prefix_penalty(2), 150);
        assert_eq!(dict.prefix_penalty(3), 0);
        assert_eq!(dict.suffix_penalty(0), 0);
        assert_eq!(dict.suffix_penalty(1), 300);
        assert_eq!(dict.suffix_penalty(2), 1000);
        assert_eq!(dict.suffix_penalty(99), 0);
    }

    #[test]
    fn no_penalties_section() {
        let dict = subset();
        assert!(!dict.has_penalties());
        assert_eq!(dict.prefix_penalty(1), 0);
        assert_eq!(dict.suffix_penalty(1), 0);
    }

    #[test]
    fn penalties_size_mismatch() {
        let mut b = DictionaryBuilder::new();
        b.set_connection(ConnectionMatrix {
            size: 2,
            costs: vec![0; 4],
        });
        b.set_pos_names(vec!["BOS/EOS,*".into(), "名詞,一般".into()]);
        b.set_penalties(PenaltyTable {
            prefix: vec![0, 1, 2],
            suffix: vec![0, 1],
        });
        assert!(matches!(b.build(), Err(DictError::Format(_))));
    }

    #[test]
    fn rejects_older_versions_with_rebuild_hint() {
        for old_version in [1u32, 2u32, 3u32, 4u32] {
            let mut bytes = Vec::with_capacity(HEADER_SIZE);
            bytes.extend_from_slice(&MAGIC);
            bytes.extend_from_slice(&old_version.to_le_bytes());
            bytes.extend_from_slice(&0u32.to_le_bytes());
            match Dictionary::from_bytes(bytes) {
                Err(DictError::Format(msg)) => assert!(
                    msg.contains("ime-dictc"),
                    "expected rebuild hint mentioning ime-dictc for version {old_version}, got: {msg}"
                ),
                other => panic!(
                    "expected DictError::Format for version {old_version}, got {}",
                    other.err().unwrap()
                ),
            }
        }
    }

    #[test]
    fn surface_kinds_and_varint_roundtrip() {
        let surface_100 = "漢".repeat(100);
        let surface_200 = "漢".repeat(200);
        assert_eq!(surface_200.encode_utf16().count(), 200);
        let non_bmp = "𠮷野家";
        assert_eq!(non_bmp.encode_utf16().count(), 4);

        let mut b = DictionaryBuilder::new();
        b.add_entries(vec![
            RawEntry {
                reading: "あいう".into(),
                lid: 1,
                rid: 2,
                cost: 100,
                surface: "あいう".into(),
            },
            RawEntry {
                reading: "あいう".into(),
                lid: 2,
                rid: 1,
                cost: 200,
                surface: "アイウ".into(),
            },
            RawEntry {
                reading: "あいう".into(),
                lid: 1,
                rid: 1,
                cost: 300,
                surface: "愛憂".into(),
            },
            RawEntry {
                reading: "あいう".into(),
                lid: 1,
                rid: 2,
                cost: 400,
                surface: surface_100.clone(),
            },
            RawEntry {
                reading: "あいう".into(),
                lid: 1,
                rid: 2,
                cost: 500,
                surface: surface_200.clone(),
            },
            RawEntry {
                reading: "あいう".into(),
                lid: 1,
                rid: 2,
                cost: 600,
                surface: non_bmp.into(),
            },
            RawEntry {
                reading: "ゔぁゝゞ".into(),
                lid: 2,
                rid: 2,
                cost: 150,
                surface: "ヴァヽヾ".into(),
            },
        ]);
        b.set_connection(ConnectionMatrix {
            size: 3,
            costs: vec![0; 9],
        });
        b.set_pos_names(vec![
            "BOS/EOS,*".into(),
            "名詞,一般".into(),
            "名詞,固有名詞".into(),
        ]);

        let dict = Dictionary::from_bytes(b.build().unwrap()).unwrap();

        let tokens = dict.lookup("あいう");
        assert_eq!(tokens.len(), 6);
        assert_eq!(&*tokens[0].surface, "あいう");
        assert!(matches!(tokens[0].surface, Cow::Borrowed(_)));
        assert_eq!((tokens[0].lid, tokens[0].rid, tokens[0].cost), (1, 2, 100));

        assert_eq!(&*tokens[1].surface, "アイウ");
        assert!(matches!(tokens[1].surface, Cow::Owned(_)));
        assert_eq!((tokens[1].lid, tokens[1].rid, tokens[1].cost), (2, 1, 200));

        assert_eq!(&*tokens[2].surface, "愛憂");
        assert!(matches!(tokens[2].surface, Cow::Owned(_)));
        assert_eq!((tokens[2].lid, tokens[2].rid, tokens[2].cost), (1, 1, 300));

        assert_eq!(&*tokens[3].surface, surface_100);
        assert!(matches!(tokens[3].surface, Cow::Owned(_)));
        assert_eq!((tokens[3].lid, tokens[3].rid, tokens[3].cost), (1, 2, 400));

        assert_eq!(&*tokens[4].surface, surface_200);
        assert!(matches!(tokens[4].surface, Cow::Owned(_)));
        assert_eq!((tokens[4].lid, tokens[4].rid, tokens[4].cost), (1, 2, 500));

        assert_eq!(&*tokens[5].surface, non_bmp);
        assert!(matches!(tokens[5].surface, Cow::Owned(_)));
        assert_eq!((tokens[5].lid, tokens[5].rid, tokens[5].cost), (1, 2, 600));

        let vu_tokens = dict.lookup("ゔぁゝゞ");
        assert_eq!(vu_tokens.len(), 1);
        assert_eq!(&*vu_tokens[0].surface, "ヴァヽヾ");
        assert!(matches!(vu_tokens[0].surface, Cow::Owned(_)));
        assert_eq!(
            (vu_tokens[0].lid, vu_tokens[0].rid, vu_tokens[0].cost),
            (2, 2, 150)
        );

        let input = "あいうえお";
        let matches = dict.common_prefix_search(input);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].count, 6);
        let cp_tokens: Vec<_> = dict
            .tokens(&input[..matches[0].len], matches[0].first, matches[0].count)
            .collect();
        assert_eq!(cp_tokens, tokens);

        let pred = dict.predictive_search("あい", 10);
        assert_eq!(pred.len(), 1);
        assert_eq!(pred[0].0, "あいう");
        assert_eq!(pred[0].1.count, 6);
        let pred_tokens: Vec<_> = dict
            .tokens(&pred[0].0, pred[0].1.first, pred[0].1.count)
            .collect();
        assert_eq!(pred_tokens, tokens);
    }

    #[test]
    fn single_entry_and_last_reading_counts() {
        let mut b = DictionaryBuilder::new();
        b.add_entries(vec![
            RawEntry {
                reading: "あ".into(),
                lid: 1,
                rid: 1,
                cost: 100,
                surface: "亜".into(),
            },
            RawEntry {
                reading: "ん".into(),
                lid: 1,
                rid: 1,
                cost: 200,
                surface: "ん".into(),
            },
            RawEntry {
                reading: "ん".into(),
                lid: 1,
                rid: 1,
                cost: 300,
                surface: "ン".into(),
            },
        ]);
        b.set_connection(ConnectionMatrix {
            size: 2,
            costs: vec![0; 4],
        });
        b.set_pos_names(vec!["BOS/EOS,*".into(), "名詞,一般".into()]);
        let dict = Dictionary::from_bytes(b.build().unwrap()).unwrap();

        let cp_a = dict.common_prefix_search("あ");
        assert_eq!(cp_a.len(), 1);
        assert_eq!(cp_a[0].count, 1);
        assert_eq!(dict.lookup("あ").len(), 1);

        let cp_n = dict.common_prefix_search("ん");
        assert_eq!(cp_n.len(), 1);
        assert_eq!(cp_n[0].count, 2);
        let n_tokens = dict.lookup("ん");
        assert_eq!(n_tokens.len(), 2);
        assert_eq!(&*n_tokens[0].surface, "ん");
        assert_eq!(&*n_tokens[1].surface, "ン");
    }

    #[test]
    fn shared_pos_pair_stored_once() {
        let mut b = DictionaryBuilder::new();
        b.add_entries(vec![
            RawEntry {
                reading: "あ".into(),
                lid: 1,
                rid: 2,
                cost: 100,
                surface: "亜".into(),
            },
            RawEntry {
                reading: "い".into(),
                lid: 1,
                rid: 2,
                cost: 200,
                surface: "伊".into(),
            },
        ]);
        b.set_connection(ConnectionMatrix {
            size: 3,
            costs: vec![0; 9],
        });
        b.set_pos_names(vec![
            "BOS/EOS,*".into(),
            "名詞,一般".into(),
            "名詞,固有名詞".into(),
        ]);
        let dict = Dictionary::from_bytes(b.build().unwrap()).unwrap();
        assert_eq!(dict.posp.len(), 4);
        assert_eq!(dict.lookup("あ")[0].lid, 1);
        assert_eq!(dict.lookup("あ")[0].rid, 2);
        assert_eq!(dict.lookup("い")[0].lid, 1);
        assert_eq!(dict.lookup("い")[0].rid, 2);
    }

    #[test]
    fn for_each_key_and_entry_offsets_cover_all_entries() {
        let dict = subset();

        let mut keys = Vec::new();
        dict.for_each_key(|key, key_id| keys.push((key.to_string(), key_id)));
        assert_eq!(keys.len(), dict.key_count());
        assert!(
            keys.windows(2)
                .all(|w| w[0].0.as_bytes() < w[1].0.as_bytes())
        );
        assert!(
            keys.iter()
                .all(|&(_, key_id)| (key_id as usize) < dict.key_count())
        );

        let offsets = dict.key_entry_offsets();
        assert_eq!(offsets.len(), dict.key_count() + 1);
        assert_eq!(offsets[0], 0);
        assert_eq!(offsets[dict.key_count()], dict.entry_count() as u32);

        let table = dict.entry_table();
        let mut seen = vec![false; dict.entry_count()];
        for (key_id, &start) in offsets.iter().take(dict.key_count()).enumerate() {
            let mut off = 0u32;
            table.for_each_in_group(key_id, |_, _, _| {
                let index = (start + off) as usize;
                assert!(index < seen.len());
                assert!(!seen[index], "duplicate global entry index {index}");
                seen[index] = true;
                off += 1;
            });
        }
        assert_eq!(seen.iter().filter(|&&b| b).count(), dict.entry_count());
        assert!(seen.iter().all(|&b| b));
    }

    #[test]
    fn for_each_group_entry_while_matches_and_stops_early() {
        let dict = subset();
        let mut keys = Vec::new();
        dict.for_each_key(|key, key_id| keys.push((key.to_string(), key_id)));
        assert!(!keys.is_empty());

        let mut saw_multi = false;
        for (reading, first) in keys {
            let mut full = Vec::new();
            dict.for_each_group_entry(first, |meta| full.push(meta));
            assert!(!full.is_empty(), "{reading}");

            let mut while_all = Vec::new();
            dict.for_each_group_entry_while(first, |meta| {
                while_all.push(meta);
                true
            });
            assert_eq!(while_all, full, "{reading}");

            if full.len() > 1 {
                saw_multi = true;
                let mut stopped = Vec::new();
                dict.for_each_group_entry_while(first, |meta| {
                    stopped.push(meta);
                    false
                });
                assert_eq!(stopped, full[..1].to_vec(), "{reading}");
            }
        }
        assert!(saw_multi);
    }

    #[test]
    fn dictionary_for_each_predictive_matches_predictive_search() {
        let dict = subset();
        for prefix in ["", "あ", "き", "きょう", "にほ", "てんき", "みつからない"] {
            for limit in [0usize, 1, 3, 10, usize::MAX] {
                let expected: Vec<(String, u32)> = dict
                    .predictive_search(prefix, limit)
                    .into_iter()
                    .map(|(reading, m)| (reading, m.first))
                    .collect();
                let mut got = Vec::new();
                dict.for_each_predictive(prefix, limit, |reading, first| {
                    got.push((reading.to_string(), first));
                    true
                });
                assert_eq!(got, expected, "prefix={prefix:?} limit={limit}");
            }
        }
    }
}
