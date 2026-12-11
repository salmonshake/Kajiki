//! Binary dictionary format (`remozc.dic`).
//!
//! Layout (all integers little-endian):
//! - header: magic (8) | version u32 | section_count u32
//! - section table: section_count x { tag [u8; 4] | offset u64 | len u64 }
//! - sections, each aligned to 8 bytes:
//!   KEYS fst::Map reading -> first_entry_index
//!   POSP count u32 | count x (lid u16 | rid u16)
//!   ENTR count u32 | record_size u8 | pair_bits u8 | cost_bits u8 | off_bits u8 | cost_bias i32 |
//!   reserved u32 | count x record | 8 zero bytes. A record is a little-endian bit field,
//!   low bits first: last:1 | code:4 | off | pair | cost - cost_bias. `code` < 14 is a stored
//!   surface with that many reading-suffix chars, 14 the reading, 15 its katakana.
//!   [`Dictionary`] hands out a 32-bit tail `off:25 | sfx:4 | kind:2 | last:1`.
//!   STRS one_byte_codes u32 | code_count u32 | u32[code_count] chars (most frequent first) |
//!   deduplicated string pool (LEB128 varint byte len + codes). Code `i` is one byte
//!   when `i < one_byte_codes`, else two bytes `one_byte_codes + (hi << 8 | lo)`
//!   with `hi = byte0 - one_byte_codes`. A stored surface is its pool string followed
//!   by the last `sfx` chars of the reading, so 書く / 書き / 書け share 書.
//!   CONN compressed connection matrix (see `connection.rs`)
//!   POSC count u32 | u8[count] (PosClass)
//!   POSN count u32 | u32[count + 1] offsets | UTF-8 blob

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use fst::automaton::{Automaton, Str};
use fst::raw::Output;
use fst::{IntoStreamer, Map, MapBuilder, Set, Streamer};
use rayon::slice::ParallelSliceMut;

use crate::boundary::PenaltyTable;
use crate::connection::{self, ConnectionView};
use crate::error::{DictError, Result};
use crate::mozc::{ConnectionMatrix, RawEntry};
use crate::pos::PosClass;
use crate::segmenter::BoundaryTable;

pub const MAGIC: [u8; 8] = *b"RMZCDIC\0";
pub const VERSION: u32 = 4;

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
const HEADER_SIZE: usize = 16;
const SECTION_ENTRY_SIZE: usize = 20;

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

/// A byte range of a shared storage, used as the backing data of the FST.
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

fn read_u16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn read_u32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn read_u64(b: &[u8], at: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(a)
}

fn format_err(msg: impl Into<String>) -> DictError {
    DictError::Format(msg.into())
}

const MAX_STR_OFFSET: usize = (1 << 25) - 1;
const SFX_SHIFT: u32 = 25;
const MAX_SFX: usize = 13;
const CODE_READING: u64 = 14;
const CODE_KATAKANA: u64 = 15;
const ENTR_HEADER: usize = 16;
const ENTR_PAD: usize = 8;
const KIND_STORED: u32 = 0;
const KIND_READING: u32 = 1;
const KIND_KATAKANA: u32 = 2;
const LAST_IN_GROUP_BIT: u32 = 1 << 31;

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

fn write_varint(buf: &mut Vec<u8>, mut val: usize) {
    loop {
        let mut byte = (val & 0x7f) as u8;
        val >>= 7;
        if val != 0 {
            byte |= 0x80;
        }
        buf.push(byte);
        if val == 0 {
            break;
        }
    }
}

fn read_varint(b: &[u8], mut at: usize) -> Option<(usize, usize)> {
    let mut val = 0usize;
    let mut shift = 0u32;
    loop {
        let &byte = b.get(at)?;
        at += 1;
        let low = ((byte & 0x7f) as usize).checked_shl(shift)?;
        val |= low;
        if byte & 0x80 == 0 {
            return Some((val, at));
        }
        shift += 7;
    }
}

/// The string pool of a dictionary: frequency-ordered char codes and the code strings.
#[derive(Clone, Copy)]
struct Pool<'a> {
    one_byte: usize,
    codes: &'a [u8],
    bytes: &'a [u8],
}

impl<'a> Pool<'a> {
    /// Chars of the pool string at `off` (empty if `off` is out of range).
    #[inline]
    fn chars(self, off: usize) -> PoolChars<'a> {
        let body = read_varint(self.bytes, off)
            .and_then(|(len, start)| self.bytes.get(start..start.checked_add(len)?))
            .unwrap_or(&[]);
        PoolChars { pool: self, body, at: 0 }
    }

    #[inline]
    fn code_char(self, code: usize) -> char {
        match self.codes.get(code * 4..code * 4 + 4) {
            Some(b) => char::from_u32(u32::from_le_bytes([b[0], b[1], b[2], b[3]])).unwrap_or('\u{FFFD}'),
            None => '\u{FFFD}',
        }
    }
}

struct PoolChars<'a> {
    pool: Pool<'a>,
    body: &'a [u8],
    at: usize,
}

impl Iterator for PoolChars<'_> {
    type Item = char;

    #[inline]
    fn next(&mut self) -> Option<char> {
        let &b0 = self.body.get(self.at)?;
        let b0 = b0 as usize;
        if b0 < self.pool.one_byte {
            self.at += 1;
            return Some(self.pool.code_char(b0));
        }
        let lo = *self.body.get(self.at + 1)? as usize;
        self.at += 2;
        Some(self.pool.code_char(self.pool.one_byte + ((b0 - self.pool.one_byte) << 8 | lo)))
    }
}

/// Packs `(pair_idx, cost, code, pool offset, last)` records into an ENTR section.
fn pack_entries(records: &[(u16, i16, u64, u64, bool)], pair_count: usize) -> Result<Vec<u8>> {
    let cost_bias = records.iter().map(|r| i32::from(r.1)).min().unwrap_or(0);
    let cost_max = records.iter().map(|r| (i32::from(r.1) - cost_bias) as u64).max().unwrap_or(0);
    let off_max = records.iter().map(|r| r.3).max().unwrap_or(0);
    let pair_bits = bits_for(pair_count.saturating_sub(1) as u64);
    let cost_bits = bits_for(cost_max);
    let off_bits = bits_for(off_max);
    if off_bits > 25 {
        return Err(format_err("string pool too large"));
    }
    let bits = 5 + off_bits + pair_bits + cost_bits;
    let size = bits.div_ceil(8) as usize;
    if size > 8 {
        return Err(format_err("entry record wider than 64 bits"));
    }
    let mut out = Vec::with_capacity(ENTR_HEADER + records.len() * size + ENTR_PAD);
    out.extend_from_slice(&(records.len() as u32).to_le_bytes());
    out.extend_from_slice(&[size as u8, pair_bits as u8, cost_bits as u8, off_bits as u8]);
    out.extend_from_slice(&cost_bias.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for &(pair, cost, code, off, last) in records {
        let w = u64::from(last)
            | (code << 1)
            | (off << 5)
            | (u64::from(pair) << (5 + off_bits))
            | (((i32::from(cost) - cost_bias) as u64) << (5 + off_bits + pair_bits));
        out.extend_from_slice(&w.to_le_bytes()[..size]);
    }
    out.extend_from_slice(&[0; ENTR_PAD]);
    Ok(out)
}

/// Builds the char code table for `heads`: most frequent chars first, as many one-byte
/// codes as fit. Returns `(one_byte_codes, chars)`.
fn build_char_codes<'s>(heads: impl Iterator<Item = &'s str>) -> Result<(usize, Vec<char>)> {
    let mut freq: HashMap<char, u64> = HashMap::new();
    for h in heads {
        for c in h.chars() {
            *freq.entry(c).or_default() += 1;
        }
    }
    let mut chars: Vec<(char, u64)> = freq.into_iter().collect();
    chars.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let n = chars.len();
    let one_byte = (0..=256usize)
        .rev()
        .find(|&k| k + (256 - k) * 256 >= n)
        .ok_or_else(|| format_err("too many distinct chars in surfaces"))?;
    Ok((one_byte, chars.into_iter().map(|(c, _)| c).collect()))
}

fn encode_pool_string(out: &mut Vec<u8>, s: &str, code_of: &HashMap<char, usize>, one_byte: usize) {
    let mut body = Vec::with_capacity(s.len());
    for c in s.chars() {
        let code = code_of[&c];
        if code < one_byte {
            body.push(code as u8);
        } else {
            let rest = code - one_byte;
            body.push((one_byte + (rest >> 8)) as u8);
            body.push((rest & 0xFF) as u8);
        }
    }
    write_varint(out, body.len());
    out.extend_from_slice(&body);
}

/// Field widths of the packed entry records, read once at load.
#[derive(Clone, Copy, Default)]
struct EntryLayout {
    count: usize,
    size: usize,
    off_bits: u32,
    pair_bits: u32,
    cost_bits: u32,
    cost_bias: i32,
}

/// Bit-packed entry records (see the module docs).
#[derive(Clone, Copy)]
pub struct EntryTable<'a> {
    records: &'a [u8],
    count: usize,
    size: usize,
    off_bits: u32,
    pair_bits: u32,
    cost_bits: u32,
    cost_bias: i32,
}

impl EntryLayout {
    /// Parses the ENTR header of `section` and checks its size.
    fn parse(section: &[u8]) -> Result<Self> {
        if section.len() < ENTR_HEADER {
            return Err(format_err("entry section size"));
        }
        let count = read_u32(section, 0) as usize;
        let (size, pair_bits, cost_bits, off_bits) =
            (section[4] as usize, u32::from(section[5]), u32::from(section[6]), u32::from(section[7]));
        let cost_bias = read_u32(section, 8) as i32;
        let bits = 5 + off_bits + pair_bits + cost_bits;
        if !(1..=8).contains(&size)
            || bits > (size * 8) as u32
            || off_bits > 25
            || pair_bits > 16
            || cost_bits > 16
            || count.checked_mul(size).and_then(|n| n.checked_add(ENTR_HEADER + ENTR_PAD)) != Some(section.len())
        {
            return Err(format_err("entry section size"));
        }
        Ok(EntryLayout {
            count,
            size,
            off_bits,
            pair_bits,
            cost_bits,
            cost_bias,
        })
    }
}

impl<'a> EntryTable<'a> {

    #[inline]
    pub fn len(&self) -> usize {
        self.count
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// `(pair_idx, cost, tail)` of record `i`, or `None` past the end.
    #[inline]
    pub fn get(&self, i: usize) -> Option<(u16, i16, u32)> {
        if i >= self.count {
            return None;
        }
        let at = i * self.size;
        let w = u64::from_le_bytes(self.records.get(at..at + 8)?.try_into().ok()?);
        let mask = |bits: u32| (1u64 << bits) - 1;
        let last = (w & 1) as u32;
        let code = (w >> 1) & 0xF;
        let off = ((w >> 5) & mask(self.off_bits)) as u32;
        let pair = ((w >> (5 + self.off_bits)) & mask(self.pair_bits)) as u16;
        let cost = ((w >> (5 + self.off_bits + self.pair_bits)) & mask(self.cost_bits)) as i32 + self.cost_bias;
        let (kind, sfx) = match code {
            CODE_READING => (KIND_READING, 0),
            CODE_KATAKANA => (KIND_KATAKANA, 0),
            n => (KIND_STORED, n as u32),
        };
        let tail = off | (sfx << SFX_SHIFT) | (kind << 29) | (last << 31);
        Some((pair, cost as i16, tail))
    }

    /// Records from `first` through the last one of its group.
    #[inline]
    pub fn group(self, first: usize) -> impl Iterator<Item = (u16, i16, u32)> + 'a {
        let mut i = first;
        let mut done = false;
        std::iter::from_fn(move || {
            if done {
                return None;
            }
            let r = self.get(i)?;
            i += 1;
            done = r.2 & LAST_IN_GROUP_BIT != 0;
            Some(r)
        })
    }
}

fn bits_for(max: u64) -> u32 {
    64 - max.leading_zeros()
}

/// Pool offset of a stored surface.
#[inline]
fn str_off(tail: u32) -> usize {
    (tail & (MAX_STR_OFFSET as u32)) as usize
}

/// The reading suffix a stored surface ends with (the last `sfx` chars of `reading`).
#[inline]
fn reading_suffix(reading: &str, tail: u32) -> &str {
    let n = ((tail >> SFX_SHIFT) & 0xF) as usize;
    if n == 0 {
        return "";
    }
    match reading.char_indices().rev().nth(n - 1) {
        Some((i, _)) => &reading[i..],
        None => reading,
    }
}

/// Number of trailing chars `surface` and `reading` share, at most [`MAX_SFX`], keeping
/// at least one char of `surface` for the pool.
fn shared_suffix_chars(surface: &str, reading: &str) -> usize {
    let n = surface
        .chars()
        .rev()
        .zip(reading.chars().rev())
        .take_while(|(a, b)| a == b)
        .count();
    n.min(MAX_SFX).min(surface.chars().count().saturating_sub(1))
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

const KANA2_DIM: usize = 96; // U+3040..=U+309F (all hiragana)
const KANA2_LEN: usize = KANA2_DIM * KANA2_DIM; // 9,216 entries (~108 KiB)
const KANA2_UNCACHED: u32 = u32::MAX;
/// No such 2-char prefix. FST address 0 is a real node (a final state with no
/// transitions), so it cannot double as "dead".
const KANA2_DEAD: u32 = u32::MAX - 1;
/// No such 1-char prefix (see [`KANA2_DEAD`]).
const KANA_DEAD: usize = usize::MAX;

#[derive(Clone, Copy)]
struct Kana2Entry {
    /// FST node address after consuming 2 hiragana chars (`KANA2_DEAD` = dead, `KANA2_UNCACHED` = uncached).
    addr: u32,
    out: u32,
    final_first: u32,
}

/// Reusable per-thread lazy 2-hiragana-char FST jump table (~108 KiB).
#[derive(Default)]
pub struct Kana2Cache {
    engine_id: u64,
    entries: Vec<Kana2Entry>,
}

impl Kana2Cache {
    #[inline]
    pub fn prepare(&mut self, engine_id: u64) {
        if self.engine_id != engine_id || self.entries.len() != KANA2_LEN {
            self.engine_id = engine_id;
            self.entries.clear();
            self.entries.resize(
                KANA2_LEN,
                Kana2Entry {
                    addr: KANA2_UNCACHED,
                    out: 0,
                    final_first: u32::MAX,
                },
            );
        }
    }
}

#[derive(Clone, Copy)]
struct KanaRoot {
    /// FST node address after consuming the 3-byte UTF-8 kana (`KANA_DEAD` = no transition).
    addr: usize,
    /// Accumulated FST output along those 3 transitions.
    out: u64,
    /// First entry index if this 1-char kana is a final key, else `u32::MAX`.
    final_first: u32,
}

fn build_kana_roots(keys: &Map<SectionBytes>) -> Box<[KanaRoot; 192]> {
    let mut table = Box::new(
        [KanaRoot {
            addr: KANA_DEAD,
            out: 0,
            final_first: u32::MAX,
        }; 192],
    );
    let fst = keys.as_fst();
    let root = fst.root();
    let Some(ti0) = root.find_input(0xE3) else {
        return table;
    };
    let t0 = root.transition(ti0);
    let n1 = fst.node(t0.addr);
    let out0 = t0.out;
    for b1 in 0x81u8..=0x83u8 {
        let Some(ti1) = n1.find_input(b1) else {
            continue;
        };
        let t1 = n1.transition(ti1);
        let n2 = fst.node(t1.addr);
        let out1 = out0.cat(t1.out);
        let base = ((b1 - 0x81) as usize) * 64;
        for t2 in n2.transitions() {
            if (0x80..=0xBF).contains(&t2.inp) {
                let out2 = out1.cat(t2.out);
                let n3 = fst.node(t2.addr);
                let final_first = if n3.is_final() {
                    out2.cat(n3.final_output()).value() as u32
                } else {
                    u32::MAX
                };
                table[base + (t2.inp & 0x3F) as usize] = KanaRoot {
                    addr: t2.addr,
                    out: out2.value(),
                    final_first,
                };
            }
        }
    }
    table
}

/// Read-only dictionary over an owned buffer or a memory map.
pub struct Dictionary {
    data: Arc<Storage>,
    keys: Map<SectionBytes>,
    /// Precomputed 1-char FST jump table for `U+3040..=U+30FF` (hiragana + katakana + `ー`).
    kana_roots: Box<[KanaRoot; 192]>,
    posp: Range<usize>,
    entries: Range<usize>,
    entry_layout: EntryLayout,
    strings: Range<usize>,
    str_codes: Range<usize>,
    str_one_byte: usize,
    conn: ConnectionView,
    posc: Range<usize>,
    posn_offsets: Range<usize>,
    posn_blob: Range<usize>,
    /// Class-compressed segmenter rules, when present.
    segb: Option<Segb>,
    collocations: Option<Set<SectionBytes>>,
    /// 1024-bit Bloom filter over the first `char` of every collocation in `COLL`.
    coll_first_chars: [u64; 16],
    /// (count, payload range) when the dictionary carries boundary.def penalties.
    bdry: Option<(usize, Range<usize>)>,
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
        let get = |tag: [u8; 4]| -> Result<Range<usize>> {
            sections
                .get(&tag)
                .cloned()
                .ok_or_else(|| format_err(format!("missing section {}", String::from_utf8_lossy(&tag))))
        };
        let keys_range = get(TAG_KEYS)?;
        let posp_sec = get(TAG_POSP)?;
        let entries = get(TAG_ENTR)?;
        let strs_sec = get(TAG_STRS)?;
        let conn_sec = get(TAG_CONN)?;
        let posc_sec = get(TAG_POSC)?;
        let posn_sec = get(TAG_POSN)?;

        if posp_sec.len() < 4 {
            return Err(format_err("pos pair section size"));
        }
        let posp_count = read_u32(b, posp_sec.start) as usize;
        let posp_expected = posp_count.checked_mul(4).and_then(|n| n.checked_add(4));
        if posp_expected != Some(posp_sec.len()) {
            return Err(format_err("pos pair section size"));
        }
        let entry_layout = EntryLayout::parse(&b[entries.clone()])?;
        let entries = entries.start + ENTR_HEADER..entries.end;
        if strs_sec.len() < 8 {
            return Err(format_err("string section size"));
        }
        let str_one_byte = read_u32(b, strs_sec.start) as usize;
        let code_count = read_u32(b, strs_sec.start + 4) as usize;
        let codes_end = code_count
            .checked_mul(4)
            .and_then(|n| n.checked_add(strs_sec.start + 8))
            .filter(|&e| e <= strs_sec.end)
            .ok_or_else(|| format_err("string code table size"))?;
        if str_one_byte > 256 {
            return Err(format_err("string code table size"));
        }
        let str_codes = strs_sec.start + 8..codes_end;
        if b[str_codes.clone()]
            .as_chunks::<4>()
            .0
            .iter()
            .any(|c| char::from_u32(u32::from_le_bytes(*c)).is_none())
        {
            return Err(format_err("invalid char in string code table"));
        }
        let strings = codes_end..strs_sec.end;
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
        let offsets_end = posn_sec.start + 4 + (posn_count + 1) * 4;
        if offsets_end > posn_sec.end || posn_count != posc_count {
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

        let keys = Map::new(SectionBytes {
            data: Arc::clone(&data),
            range: keys_range,
        })?;
        let kana_roots = build_kana_roots(&keys);
        Ok(Dictionary {
            keys,
            kana_roots,
            posp: posp_sec.start + 4..posp_sec.end,
            entries,
            entry_layout,
            strings,
            str_codes,
            str_one_byte,
            conn,
            posc: posc_sec.start + 4..posc_sec.end,
            posn_offsets: posn_sec.start + 4..offsets_end,
            posn_blob: offsets_end..posn_sec.end,
            segb,
            collocations,
            coll_first_chars,
            bdry,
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
        let l = self.entry_layout;
        EntryTable {
            records: &self.bytes()[self.entries.clone()],
            count: l.count,
            size: l.size,
            off_bits: l.off_bits,
            pair_bits: l.pair_bits,
            cost_bits: l.cost_bits,
            cost_bias: l.cost_bias,
        }
    }

    #[inline]
    fn pool(&self) -> Pool<'_> {
        let b = self.bytes();
        Pool {
            one_byte: self.str_one_byte,
            codes: &b[self.str_codes.clone()],
            bytes: &b[self.strings.clone()],
        }
    }

    #[inline]
    pub fn raw_bytes(&self) -> &[u8] {
        self.bytes()
    }

    #[inline]
    pub fn connection_view(&self) -> &ConnectionView {
        &self.conn
    }

    pub fn entry_count(&self) -> usize {
        self.entry_table().len()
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
        (self.entry_table(), self.bytes()[self.posp.clone()].as_chunks::<4>().0)
    }

    #[inline]
    pub fn pos_class(&self, id: u16) -> PosClass {
        let i = id as usize;
        if i >= self.posc.len() {
            return PosClass::Other;
        }
        PosClass::from_u8(self.bytes()[self.posc.start + i])
    }

    pub fn pos_name(&self, id: u16) -> &str {
        let i = id as usize;
        if i >= self.pos_count() {
            return "";
        }
        let b = self.bytes();
        let start = read_u32(b, self.posn_offsets.start + i * 4) as usize;
        let end = read_u32(b, self.posn_offsets.start + (i + 1) * 4) as usize;
        let blob = &b[self.posn_blob.clone()];
        if start > end || end > blob.len() {
            return "";
        }
        std::str::from_utf8(&blob[start..end]).unwrap_or("")
    }

    /// First POS id whose name starts with `prefix`.
    pub fn find_pos(&self, prefix: &str) -> Option<u16> {
        (0..self.pos_count()).find_map(|i| {
            let id = i as u16;
            self.pos_name(id).starts_with(prefix).then_some(id)
        })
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

    pub fn token<'a>(&'a self, reading: &'a str, index: u32) -> Option<Token<'a>> {
        let (pair_idx, cost, tail) = self.entry_table().get(index as usize)?;
        let (lid, rid) = self.pos_pair(pair_idx as usize);
        let kind = (tail >> 29) & 0x3;
        let surface = match kind {
            KIND_STORED => {
                let mut s: String = self.pool().chars(str_off(tail)).collect();
                s.push_str(reading_suffix(reading, tail));
                Cow::Owned(s)
            }
            KIND_READING => Cow::Borrowed(reading),
            KIND_KATAKANA => Cow::Owned(hiragana_to_katakana(reading)),
            _ => Cow::Borrowed(""),
        };
        Some(Token {
            index,
            lid,
            rid,
            cost,
            surface,
        })
    }

    pub fn tokens<'a>(&'a self, reading: &'a str, first: u32, count: u32) -> impl Iterator<Item = Token<'a>> + 'a {
        (first..first.saturating_add(count)).filter_map(move |i| self.token(reading, i))
    }

    /// Exact lookup returning the first entry index of `reading`'s group.
    #[inline]
    pub fn lookup_group(&self, reading: &str) -> Option<u32> {
        self.keys.get(reading).map(|v| v as u32)
    }

    #[cold]
    #[inline(never)]
    fn fill_kana2(
        &self,
        kr: KanaRoot,
        b3: u8,
        b4: u8,
        b5: u8,
        slot: &mut Kana2Entry,
    ) -> Kana2Entry {
        let fst = self.keys.as_fst();
        let mut node = fst.node(kr.addr);
        let mut out = Output::new(kr.out);
        for byte in [b3, b4, b5] {
            let Some(ti) = node.find_input(byte) else {
                let dead = Kana2Entry {
                    addr: KANA2_DEAD,
                    out: 0,
                    final_first: u32::MAX,
                };
                *slot = dead;
                return dead;
            };
            let t = node.transition(ti);
            out = out.cat(t.out);
            node = fst.node(t.addr);
        }
        let final_first = if node.is_final() {
            out.cat(node.final_output()).value() as u32
        } else {
            u32::MAX
        };
        let entry = Kana2Entry {
            addr: node.addr() as u32,
            out: out.value() as u32,
            final_first,
        };
        *slot = entry;
        entry
    }

    /// Like [`Self::for_each_prefix_group`], accelerated by a lazy 2-hiragana-char jump table.
    #[inline]
    pub fn for_each_prefix_group_cached(
        &self,
        input: &str,
        cache: &mut Kana2Cache,
        mut f: impl FnMut(usize, u32),
    ) {
        let fst = self.keys.as_fst();
        let bytes = input.as_bytes();
        let (mut node, mut out, start_idx) = if bytes.len() >= 3
            && bytes[0] == 0xE3
            && (0x81..=0x83).contains(&bytes[1])
        {
            let idx1 = ((bytes[1] - 0x81) as usize) * 64 + ((bytes[2] & 0x3F) as usize);
            let kr = self.kana_roots[idx1];
            if kr.addr == KANA_DEAD {
                return;
            }
            if kr.final_first != u32::MAX {
                f(3, kr.final_first);
            }
            if bytes.len() == 3 {
                return;
            }
            if idx1 < KANA2_DIM
                && bytes.len() >= 6
                && bytes[3] == 0xE3
                && (bytes[4] == 0x81 || (bytes[4] == 0x82 && bytes[5] < 0xA0))
                && cache.entries.len() == KANA2_LEN
                && self.keys.as_fst().as_bytes().len() < (u32::MAX as usize)
            {
                let idx2 = ((bytes[4] - 0x81) as usize) * 64 + ((bytes[5] & 0x3F) as usize);
                let slot_idx = idx1 * KANA2_DIM + idx2;
                let mut e = cache.entries[slot_idx];
                if e.addr == KANA2_UNCACHED {
                    e = self.fill_kana2(kr, bytes[3], bytes[4], bytes[5], &mut cache.entries[slot_idx]);
                }
                if e.addr == KANA2_DEAD {
                    return;
                }
                if e.final_first != u32::MAX {
                    f(6, e.final_first);
                }
                if bytes.len() == 6 {
                    return;
                }
                (fst.node(e.addr as usize), Output::new(u64::from(e.out)), 6usize)
            } else {
                (fst.node(kr.addr), Output::new(kr.out), 3usize)
            }
        } else {
            (fst.root(), Output::zero(), 0usize)
        };
        for (off, &byte) in bytes[start_idx..].iter().enumerate() {
            let Some(ti) = node.find_input(byte) else {
                break;
            };
            let t = node.transition(ti);
            out = out.cat(t.out);
            node = fst.node(t.addr);
            if node.is_final() {
                let end = start_idx + off + 1;
                if input.is_char_boundary(end) {
                    let first = out.cat(node.final_output()).value() as u32;
                    f(end, first);
                }
            }
        }
    }

    /// Calls `f(byte_len, first_entry_index)` for each reading that is a prefix of `input`.
    #[inline]
    pub fn for_each_prefix_group(&self, input: &str, mut f: impl FnMut(usize, u32)) {
        let fst = self.keys.as_fst();
        let bytes = input.as_bytes();
        let (mut node, mut out, start_idx) = if bytes.len() >= 3
            && bytes[0] == 0xE3
            && (0x81..=0x83).contains(&bytes[1])
        {
            let idx = ((bytes[1] - 0x81) as usize) * 64 + ((bytes[2] & 0x3F) as usize);
            let kr = self.kana_roots[idx];
            if kr.addr == KANA_DEAD {
                return;
            }
            if kr.final_first != u32::MAX {
                f(3, kr.final_first);
            }
            if bytes.len() == 3 {
                return;
            }
            (fst.node(kr.addr), Output::new(kr.out), 3usize)
        } else {
            (fst.root(), Output::zero(), 0usize)
        };
        for (off, &byte) in bytes[start_idx..].iter().enumerate() {
            let Some(ti) = node.find_input(byte) else {
                break;
            };
            let t = node.transition(ti);
            out = out.cat(t.out);
            node = fst.node(t.addr);
            if node.is_final() {
                let end = start_idx + off + 1;
                if input.is_char_boundary(end) {
                    let first = out.cat(node.final_output()).value() as u32;
                    f(end, first);
                }
            }
        }
    }

    /// Iterates raw `(pair_idx, cost, tail)` in the group starting at `first` without reading `POSP`.
    #[inline]
    pub fn for_each_group_raw(&self, first: u32, mut f: impl FnMut(u16, i16, u32)) {
        for (pair_idx, cost, tail) in self.entry_table().group(first as usize) {
            f(pair_idx, cost, tail);
        }
    }

    /// Iterates `(cost, tail)` for `KIND_STORED` entries in the group starting at `first` without reading `POSP`.
    #[inline]
    pub fn for_each_group_stored(&self, first: u32, mut f: impl FnMut(i16, u32)) {
        for (_, cost, tail) in self.entry_table().group(first as usize) {
            if ((tail >> 29) & 0x3) == KIND_STORED {
                f(cost, tail);
            }
        }
    }

    /// Iterates entries in the group starting at `first` without decoding their surfaces.
    #[inline]
    pub fn for_each_group_entry(&self, first: u32, mut f: impl FnMut(EntryMeta)) {
        for (idx, (pair_idx, cost, tail)) in (first..).zip(self.entry_table().group(first as usize)) {
            let (lid, rid) = self.pos_pair(pair_idx as usize);
            f(EntryMeta {
                index: idx,
                lid,
                rid,
                cost,
                tail,
            });
        }
    }

    /// Appends the decoded surface of an entry (given its `reading` and `tail`) to `out`.
    #[inline]
    pub fn push_entry_surface(&self, reading: &str, tail: u32, out: &mut String) {
        let kind = (tail >> 29) & 0x3;
        match kind {
            KIND_STORED => {
                out.extend(self.pool().chars(str_off(tail)));
                out.push_str(reading_suffix(reading, tail));
            }
            KIND_READING => out.push_str(reading),
            KIND_KATAKANA => hiragana_to_katakana_into(reading, out),
            _ => {}
        }
    }

    /// Checks whether an entry's surface equals `target` without allocating.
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
                let suffix = reading_suffix(reading, tail);
                let Some(head) = target.strip_suffix(suffix) else {
                    return false;
                };
                self.pool().chars(str_off(tail)).eq(head.chars())
            }
            _ => target.is_empty(),
        }
    }

    /// Checks whether an entry's surface contains any ASCII digit (`'0'..='9'`) without allocating.
    #[inline]
    pub fn entry_surface_has_ascii_digit(&self, reading: &str, tail: u32) -> bool {
        let kind = (tail >> 29) & 0x3;
        match kind {
            KIND_READING | KIND_KATAKANA => reading.bytes().any(|b| b.is_ascii_digit()),
            KIND_STORED => {
                if reading_suffix(reading, tail).bytes().any(|b| b.is_ascii_digit()) {
                    return true;
                }
                self.pool().chars(str_off(tail)).any(|c| c.is_ascii_digit())
            }
            _ => false,
        }
    }

    /// Exact lookup of a reading. Tokens are sorted by cost ascending.
    pub fn lookup<'a>(&'a self, reading: &'a str) -> Vec<Token<'a>> {
        match self.keys.get(reading) {
            Some(v) => {
                let first = v as u32;
                let count = self.group_count(first);
                self.tokens(reading, first, count).collect()
            }
            None => Vec::new(),
        }
    }

    /// All readings that are a prefix of `input` (shortest first).
    pub fn common_prefix_search(&self, input: &str) -> Vec<PrefixMatch> {
        let fst = self.keys.as_fst();
        let mut node = fst.root();
        let mut out = Output::zero();
        let mut found = Vec::new();
        for (i, &byte) in input.as_bytes().iter().enumerate() {
            let Some(ti) = node.find_input(byte) else {
                break;
            };
            let t = node.transition(ti);
            out = out.cat(t.out);
            node = fst.node(t.addr);
            if node.is_final() && input.is_char_boundary(i + 1) {
                let first = out.cat(node.final_output()).value() as u32;
                let count = self.group_count(first);
                found.push(PrefixMatch {
                    len: i + 1,
                    first,
                    count,
                });
            }
        }
        found
    }

    /// Readings starting with `prefix`, in byte order, at most `limit`.
    pub fn predictive_search(&self, prefix: &str, limit: usize) -> Vec<(String, PrefixMatch)> {
        let aut = Str::new(prefix).starts_with();
        let mut stream = self.keys.search(aut).into_stream();
        let mut found = Vec::new();
        while let Some((key, v)) = stream.next() {
            if found.len() >= limit {
                break;
            }
            let reading = String::from_utf8_lossy(key).into_owned();
            let len = reading.len();
            let first = v as u32;
            let count = self.group_count(first);
            found.push((
                reading,
                PrefixMatch {
                    len,
                    first,
                    count,
                },
            ));
        }
        found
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
            (&a.reading, &a.surface, a.lid, a.rid, a.cost).cmp(&(&b.reading, &b.surface, b.lid, b.rid, b.cost))
        });
        entries.dedup_by(|b, a| a.reading == b.reading && a.surface == b.surface && a.lid == b.lid && a.rid == b.rid);
        entries.par_sort_by(|a, b| (&a.reading, a.cost, &a.surface).cmp(&(&b.reading, b.cost, &b.surface)));
        if entries.len() > u32::MAX as usize {
            return Err(format_err("too many entries"));
        }

        // POS pairs, string pool, and entry records.
        let mut pos_pairs: Vec<(u16, u16)> = Vec::new();
        let mut pos_pair_map: HashMap<(u16, u16), u16> = HashMap::new();
        // Surface split per entry: (kind, pool head, shared reading-suffix chars).
        let splits: Vec<(u32, &str, usize)> = entries
            .iter()
            .map(|e| {
                if e.surface == e.reading {
                    (KIND_READING, "", 0)
                } else if e.surface == hiragana_to_katakana(&e.reading) {
                    (KIND_KATAKANA, "", 0)
                } else {
                    let sfx = shared_suffix_chars(&e.surface, &e.reading);
                    let head = match sfx.checked_sub(1) {
                        Some(k) => e.surface.char_indices().rev().nth(k).map_or("", |(i, _)| &e.surface[..i]),
                        None => e.surface.as_str(),
                    };
                    (KIND_STORED, head, sfx)
                }
            })
            .collect();
        let mut unique_heads: Vec<&str> = splits.iter().filter(|s| s.0 == KIND_STORED).map(|s| s.1).collect();
        unique_heads.sort_unstable();
        unique_heads.dedup();
        let (one_byte, code_chars) = build_char_codes(unique_heads.iter().copied())?;
        let code_of: HashMap<char, usize> = code_chars.iter().enumerate().map(|(i, &c)| (c, i)).collect();
        let mut strings: Vec<u8> = Vec::new();
        let mut string_offsets: HashMap<&str, u32> = HashMap::new();
        let mut records: Vec<(u16, i16, u64, u64, bool)> = Vec::with_capacity(entries.len());
        for (idx, e) in entries.iter().enumerate() {
            let pair = (e.lid, e.rid);
            let pair_idx = match pos_pair_map.get(&pair) {
                Some(&p) => p,
                None => {
                    let p = u16::try_from(pos_pairs.len())
                        .map_err(|_| format_err("too many (lid, rid) pairs"))?;
                    pos_pairs.push(pair);
                    pos_pair_map.insert(pair, p);
                    p
                }
            };

            let (kind, head, sfx) = splits[idx];
            let (kind, off) = if kind != KIND_STORED {
                (kind, 0u32)
            } else {
                let o = match string_offsets.get(head) {
                    Some(&o) => o,
                    None => {
                        if strings.len() > MAX_STR_OFFSET {
                            return Err(format_err("string pool too large"));
                        }
                        let o = strings.len() as u32;
                        encode_pool_string(&mut strings, head, &code_of, one_byte);
                        string_offsets.insert(head, o);
                        o
                    }
                };
                (KIND_STORED, o | ((sfx as u32) << SFX_SHIFT))
            };

            let is_last = idx + 1 == entries.len() || entries[idx + 1].reading != e.reading;
            let code = match kind {
                KIND_READING => CODE_READING,
                KIND_KATAKANA => CODE_KATAKANA,
                _ => u64::from(off >> SFX_SHIFT),
            };
            records.push((pair_idx, e.cost, code, u64::from(off & MAX_STR_OFFSET as u32), is_last));
        }
        let entr = pack_entries(&records, pos_pairs.len())?;

        let mut strs = Vec::with_capacity(8 + code_chars.len() * 4 + strings.len());
        strs.extend_from_slice(&(one_byte as u32).to_le_bytes());
        strs.extend_from_slice(&(code_chars.len() as u32).to_le_bytes());
        for c in &code_chars {
            strs.extend_from_slice(&(*c as u32).to_le_bytes());
        }
        strs.extend_from_slice(&strings);

        let mut posp = Vec::with_capacity(4 + pos_pairs.len() * 4);
        posp.extend_from_slice(&(pos_pairs.len() as u32).to_le_bytes());
        for (lid, rid) in pos_pairs {
            posp.extend_from_slice(&lid.to_le_bytes());
            posp.extend_from_slice(&rid.to_le_bytes());
        }

        // Reading -> first entry index.
        let mut keys = MapBuilder::memory();
        let mut i = 0usize;
        while i < entries.len() {
            let mut j = i + 1;
            while j < entries.len() && entries[j].reading == entries[i].reading {
                j += 1;
            }
            keys.insert(entries[i].reading.as_bytes(), i as u64)?;
            i = j;
        }
        let keys = keys.into_inner()?;

        if conn.size > u16::MAX as usize {
            return Err(format_err(format!("connection matrix too large: {}", conn.size)));
        }
        let conn_bytes = connection::encode(&conn);

        let mut posc = Vec::with_capacity(4 + self.pos_names.len());
        posc.extend_from_slice(&(self.pos_names.len() as u32).to_le_bytes());
        for name in &self.pos_names {
            posc.push(PosClass::classify(name) as u8);
        }

        let mut posn = Vec::new();
        posn.extend_from_slice(&(self.pos_names.len() as u32).to_le_bytes());
        let mut blob = Vec::new();
        posn.extend_from_slice(&0u32.to_le_bytes());
        for name in &self.pos_names {
            blob.extend_from_slice(name.as_bytes());
            posn.extend_from_slice(&(blob.len() as u32).to_le_bytes());
        }
        posn.extend_from_slice(&blob);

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

        let mut sections: Vec<([u8; 4], &[u8])> = vec![
            (TAG_KEYS, &keys),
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
        for ((_, body), at) in sections.iter().zip(placed) {
            out.resize(at, 0);
            out.extend_from_slice(body);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn subset() -> Dictionary {
        let mut b = DictionaryBuilder::new();
        let (e0, _) = crate::mozc::parse_dictionary_tsv(include_str!("../../../data/test/dictionary00.txt"));
        let (e1, _) = crate::mozc::parse_dictionary_tsv(include_str!("../../../data/test/dictionary01.txt"));
        b.add_entries(e0);
        b.add_entries(e1);
        b.set_connection(
            crate::mozc::parse_connection_single_column(include_str!(
                "../../../data/test/connection_single_column.txt"
            ))
            .unwrap(),
        );
        b.set_pos_names(crate::pos::parse_id_def(include_str!("../../../data/test/id.def")).unwrap());
        Dictionary::from_bytes(b.build().unwrap()).unwrap()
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

    /// Stored surfaces share their pool string when they differ only in a suffix that
    /// the reading ends with (書く / 書き -> 書), and every accessor sees the full surface.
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
            ("ながいおくりがなのあるごくごくまれなことば", "長いおくりがなのあるごくごくまれなことば"),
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
        b.set_connection(ConnectionMatrix { size: 2, costs: vec![0; 4] });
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
                assert!(!dict.entry_surface_eq(reading, m.tail, &format!("{surface}あ")), "{reading}");
                assert!(
                    !dict.entry_surface_eq(reading, m.tail, &surface.chars().skip(1).collect::<String>()),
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

    /// More distinct chars than one-byte codes: rare chars get two-byte codes, and a
    /// corrupt code table is rejected at load.
    #[test]
    fn two_byte_char_codes_roundtrip() {
        let kanji: Vec<char> = (0x4E00u32..0x4E00 + 600).filter_map(char::from_u32).collect();
        let mut entries = Vec::new();
        for (i, pair) in kanji.chunks(2).enumerate() {
            // Earlier chars repeat more often, so they get the one-byte codes.
            let surface: String = std::iter::repeat_n(pair[0], 1 + (300 - i) / 50).chain([pair[1]]).collect();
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
        b.set_connection(ConnectionMatrix { size: 2, costs: vec![0; 4] });
        b.set_pos_names(vec!["BOS/EOS,*".into(), "名詞,一般".into()]);
        let bytes = b.build().unwrap();
        let dict = Dictionary::from_bytes(bytes.clone()).unwrap();
        assert!(dict.str_one_byte < 256, "some codes must be two bytes");
        for e in &entries {
            let tokens = dict.lookup(&e.reading);
            assert_eq!(&*tokens[0].surface, e.surface.as_str(), "{}", e.reading);
        }

        // Corrupt the first code table entry into a surrogate.
        let mut bad = bytes;
        let at = dict.str_codes.start;
        bad[at..at + 4].copy_from_slice(&0xD800u32.to_le_bytes());
        assert!(Dictionary::from_bytes(bad).is_err());
    }

    /// Packed entry records keep every field: negative costs, many POS pairs, all
    /// surface kinds and group ends; a truncated ENTR section is rejected.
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
        b.set_connection(ConnectionMatrix { size: 40, costs: vec![0; 1600] });
        b.set_pos_names((0..40).map(|i| format!("名詞,{i}")).collect());
        let bytes = b.build().unwrap();
        let dict = Dictionary::from_bytes(bytes.clone()).unwrap();
        assert_eq!(dict.entry_count(), entries.len());
        assert!(dict.entry_layout.size < 8, "record size {}", dict.entry_layout.size);
        for e in &entries {
            let tokens = dict.lookup(&e.reading);
            assert!(
                tokens
                    .iter()
                    .any(|t| t.lid == e.lid && t.rid == e.rid && t.cost == e.cost && t.surface == e.surface),
                "{} {}",
                e.reading,
                e.surface
            );
            assert_eq!(tokens.len(), 3, "{}", e.reading);
        }

        let mut bad = bytes;
        let entr = dict.entries.start - ENTR_HEADER;
        bad[entr..entr + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(Dictionary::from_bytes(bad).is_err());
    }

    /// The kana jump tables must agree with a plain FST walk, including keys that end
    /// at a leaf node (FST address 0), such as "いい" and "です" in the test data.
    #[test]
    fn prefix_groups_agree_with_fst_walk() {
        let dict = subset();
        let mut cache = Kana2Cache::default();
        cache.prepare(1);
        for input in ["いいてんき", "です", "でしょう", "はい", "きょうは", "てんきです", "ぬ", "ア"] {
            let want: Vec<(usize, u32)> = dict
                .common_prefix_search(input)
                .iter()
                .map(|m| (m.len, m.first))
                .collect();
            let mut plain = Vec::new();
            dict.for_each_prefix_group(input, |len, first| plain.push((len, first)));
            // Twice, so the second walk reads the 2-char slots the first one filled.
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
        let (e0, _) = crate::mozc::parse_dictionary_tsv(include_str!("../../../data/test/dictionary00.txt"));
        let (e1, _) = crate::mozc::parse_dictionary_tsv(include_str!("../../../data/test/dictionary01.txt"));
        b.add_entries(e0);
        b.add_entries(e1);
        b.set_connection(
            crate::mozc::parse_connection_single_column(include_str!(
                "../../../data/test/connection_single_column.txt"
            ))
            .unwrap(),
        );
        let pos_names = crate::pos::parse_id_def(include_str!("../../../data/test/id.def")).unwrap();
        let rules = crate::segmenter::parse_segmenter_def(include_str!("../../../data/test/segmenter.def")).unwrap();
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
        assert_eq!(read_u32(&encoded, 4), 1); // R == 1
        assert_eq!(read_u32(&encoded, 8), 2); // C == 2 (even vs odd columns)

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
        b.set_pos_names(crate::pos::parse_id_def(include_str!("../../../data/test/id.def")).unwrap());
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
        for old_version in [1u32, 2u32] {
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
        let surface_100 = "漢".repeat(100); // 100 one-byte codes -> 1-byte length varint
        let surface_200 = "漢".repeat(200); // 200 one-byte codes -> 2-byte length varint
        assert_eq!(surface_200.encode_utf16().count(), 200);
        let non_bmp = "𠮷野家"; // outside the BMP
        assert_eq!(non_bmp.encode_utf16().count(), 4);

        let mut b = DictionaryBuilder::new();
        b.add_entries(vec![
            RawEntry {
                reading: "あいう".into(),
                lid: 1,
                rid: 2,
                cost: 100,
                surface: "あいう".into(), // kind 1: reading itself
            },
            RawEntry {
                reading: "あいう".into(),
                lid: 2,
                rid: 1,
                cost: 200,
                surface: "アイウ".into(), // kind 2: katakana
            },
            RawEntry {
                reading: "あいう".into(),
                lid: 1,
                rid: 1,
                cost: 300,
                surface: "愛憂".into(), // kind 0: kanji
            },
            RawEntry {
                reading: "あいう".into(),
                lid: 1,
                rid: 2,
                cost: 400,
                surface: surface_100.clone(), // kind 0: 100-unit surface (1-byte varint)
            },
            RawEntry {
                reading: "あいう".into(),
                lid: 1,
                rid: 2,
                cost: 500,
                surface: surface_200.clone(), // kind 0: 200-unit surface (2-byte varint)
            },
            RawEntry {
                reading: "あいう".into(),
                lid: 1,
                rid: 2,
                cost: 600,
                surface: non_bmp.into(), // kind 0: surrogate pair
            },
            RawEntry {
                reading: "ゔぁゝゞ".into(),
                lid: 2,
                rid: 2,
                cost: 150,
                surface: "ヴァヽヾ".into(), // kind 2: ゔ, ゝ, ゞ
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

        // lookup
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
        assert_eq!((vu_tokens[0].lid, vu_tokens[0].rid, vu_tokens[0].cost), (2, 2, 150));

        // common_prefix_search + tokens
        let input = "あいうえお";
        let matches = dict.common_prefix_search(input);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].count, 6);
        let cp_tokens: Vec<_> = dict
            .tokens(&input[..matches[0].len], matches[0].first, matches[0].count)
            .collect();
        assert_eq!(cp_tokens, tokens);

        // predictive_search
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
}
