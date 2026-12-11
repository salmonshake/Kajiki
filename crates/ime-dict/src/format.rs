//! Binary dictionary format (`remozc.dic`).
//!
//! Layout (all integers little-endian):
//! - header: magic (8) | version u32 | section_count u32
//! - section table: section_count x { tag [u8; 4] | offset u64 | len u64 }
//! - sections, each aligned to 8 bytes:
//!   KEYS fst::Map reading -> first_entry_index
//!   POSP count u32 | count x (lid u16 | rid u16)
//!   ENTR [pos_pair u16 | cost i16 | tail u32] (8 bytes each; off:29 | kind:2 | last:1)
//!   STRS deduplicated UTF-8 string pool (LEB128 varint len + UTF-8 bytes)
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
pub const VERSION: u32 = 2;
pub const ENTRY_SIZE: usize = 8;

const TAG_KEYS: [u8; 4] = *b"KEYS";
const TAG_POSP: [u8; 4] = *b"POSP";
const TAG_ENTR: [u8; 4] = *b"ENTR";
const TAG_STRS: [u8; 4] = *b"STRS";
const TAG_CONN: [u8; 4] = *b"CONN";
const TAG_POSC: [u8; 4] = *b"POSC";
const TAG_POSN: [u8; 4] = *b"POSN";
/// Optional: bunsetsu boundary bits (size u32 | bits).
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

const MAX_STR_OFFSET: usize = (1 << 29) - 1;
const KIND_STORED: u32 = 0;
const KIND_READING: u32 = 1;
const KIND_KATAKANA: u32 = 2;
const LAST_IN_GROUP_BIT: u32 = 1 << 31;

fn hiragana_to_katakana(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{3041}'..='\u{3096}' => char::from_u32(c as u32 + 0x60).unwrap_or(c),
            'ゝ' => 'ヽ',
            'ゞ' => 'ヾ',
            _ => c,
        })
        .collect()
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

/// Read-only dictionary over an owned buffer or a memory map.
pub struct Dictionary {
    data: Arc<Storage>,
    keys: Map<SectionBytes>,
    posp: Range<usize>,
    entries: Range<usize>,
    strings: Range<usize>,
    conn: ConnectionView,
    posc: Range<usize>,
    posn_offsets: Range<usize>,
    posn_blob: Range<usize>,
    /// (size, bits range) when the dictionary carries segmenter rules.
    segb: Option<(usize, Range<usize>)>,
    collocations: Option<Set<SectionBytes>>,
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
        if version == 1 {
            return Err(format_err(
                "unsupported dictionary version 1; please rebuild the dictionary with ime-dictc",
            ));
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
        let strings = get(TAG_STRS)?;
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
        if entries.len() % ENTRY_SIZE != 0 {
            return Err(format_err("entry section size"));
        }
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
                if r.len() < 4 {
                    return Err(format_err("segmenter section size"));
                }
                let size = read_u32(b, r.start) as usize;
                if size != conn_size || r.len() != 4 + (size * size).div_ceil(8) {
                    return Err(format_err("segmenter section size"));
                }
                Some((size, r.start + 4..r.end))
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

        let keys = Map::new(SectionBytes {
            data: Arc::clone(&data),
            range: keys_range,
        })?;
        Ok(Dictionary {
            keys,
            posp: posp_sec.start + 4..posp_sec.end,
            entries,
            strings,
            conn,
            posc: posc_sec.start + 4..posc_sec.end,
            posn_offsets: posn_sec.start + 4..offsets_end,
            posn_blob: offsets_end..posn_sec.end,
            segb,
            collocations,
            bdry,
            data,
        })
    }

    #[inline]
    fn bytes(&self) -> &[u8] {
        self.data.as_ref().as_ref()
    }

    pub fn entry_count(&self) -> usize {
        self.entries.len() / ENTRY_SIZE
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

    /// Whether `left` followed by `right` is a known collocation.
    pub fn has_collocation(&self, left: &str, right: &str) -> bool {
        if left.is_empty() || right.is_empty() {
            return false;
        }
        let Some(set) = &self.collocations else {
            return false;
        };
        let mut key = String::with_capacity(left.len() + right.len());
        key.push_str(left);
        key.push_str(right);
        set.contains(key)
    }

    /// Whether the dictionary carries segmenter rules.
    pub fn has_segmenter(&self) -> bool {
        self.segb.is_some()
    }

    /// Segment boundary between a word with right id `rid` and the next word's `lid`,
    /// or `None` when the dictionary has no segmenter rules.
    pub fn is_boundary(&self, rid: u16, lid: u16) -> Option<bool> {
        let (size, range) = self.segb.as_ref()?;
        let (r, l) = (rid as usize, lid as usize);
        if r >= *size || l >= *size {
            return Some(true);
        }
        let bit = r * size + l;
        let byte = self.bytes()[range.start + bit / 8];
        Some(byte & (1 << (bit % 8)) != 0)
    }

    /// Whether the dictionary carries boundary.def penalties.
    pub fn has_penalties(&self) -> bool {
        self.bdry.is_some()
    }

    /// Penalty for a node that begins the conversion (0 if none / out of range).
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

    pub fn pos_count(&self) -> usize {
        self.posc.len()
    }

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
        let total = self.entry_count();
        let b = self.bytes();
        let mut i = first as usize;
        let mut count = 0u32;
        while i < total {
            let at = self.entries.start + i * ENTRY_SIZE;
            let tail = read_u32(b, at + 4);
            count += 1;
            if tail & LAST_IN_GROUP_BIT != 0 {
                break;
            }
            i += 1;
        }
        count
    }

    pub fn token<'a>(&'a self, reading: &'a str, index: u32) -> Option<Token<'a>> {
        let i = index as usize;
        if i >= self.entry_count() {
            return None;
        }
        let b = self.bytes();
        let at = self.entries.start + i * ENTRY_SIZE;
        let pair_idx = read_u16(b, at) as usize;
        let (lid, rid) = self.pos_pair(pair_idx);
        let cost = read_u16(b, at + 2) as i16;
        let tail = read_u32(b, at + 4);
        let kind = (tail >> 29) & 0x3;
        let surface = match kind {
            KIND_STORED => {
                let off = (tail & (MAX_STR_OFFSET as u32)) as usize;
                let pool = &b[self.strings.clone()];
                let s = read_varint(pool, off)
                    .and_then(|(len, start)| pool.get(start..start.checked_add(len)?))
                    .and_then(|bytes| std::str::from_utf8(bytes).ok())
                    .unwrap_or("");
                Cow::Borrowed(s)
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
        let mut strings: Vec<u8> = Vec::new();
        let mut string_offsets: HashMap<&str, u32> = HashMap::new();
        let mut entr: Vec<u8> = Vec::with_capacity(entries.len() * ENTRY_SIZE);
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

            let (kind, off) = if e.surface == e.reading {
                (KIND_READING, 0u32)
            } else if e.surface == hiragana_to_katakana(&e.reading) {
                (KIND_KATAKANA, 0u32)
            } else {
                let o = match string_offsets.get(e.surface.as_str()) {
                    Some(&o) => o,
                    None => {
                        if strings.len() > MAX_STR_OFFSET {
                            return Err(format_err("string pool too large"));
                        }
                        let o = strings.len() as u32;
                        write_varint(&mut strings, e.surface.len());
                        strings.extend_from_slice(e.surface.as_bytes());
                        string_offsets.insert(e.surface.as_str(), o);
                        o
                    }
                };
                (KIND_STORED, o)
            };

            let is_last = idx + 1 == entries.len() || entries[idx + 1].reading != e.reading;
            let tail = off | (kind << 29) | if is_last { LAST_IN_GROUP_BIT } else { 0 };

            entr.extend_from_slice(&pair_idx.to_le_bytes());
            entr.extend_from_slice(&e.cost.to_le_bytes());
            entr.extend_from_slice(&tail.to_le_bytes());
        }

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
            segb.extend_from_slice(&(table.size as u32).to_le_bytes());
            segb.extend_from_slice(&table.bits);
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
            (TAG_STRS, &strings),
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
        b.set_boundaries(boundaries);
        let dict = Dictionary::from_bytes(b.build().unwrap()).unwrap();
        assert!(dict.has_segmenter());
        assert_eq!(dict.is_boundary(2, 6), Some(false));
        assert_eq!(dict.is_boundary(6, 1), Some(true));
        assert_eq!(dict.is_boundary(14, 1), Some(false));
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
    fn rejects_version_1_with_rebuild_hint() {
        let mut bytes = Vec::with_capacity(HEADER_SIZE);
        bytes.extend_from_slice(&MAGIC);
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        match Dictionary::from_bytes(bytes) {
            Err(DictError::Format(msg)) => assert!(
                msg.contains("ime-dictc"),
                "expected rebuild hint mentioning ime-dictc, got: {msg}"
            ),
            other => panic!("expected DictError::Format, got {}", other.err().unwrap()),
        }
    }

    #[test]
    fn surface_kinds_and_varint_roundtrip() {
        let long_surface = "漢".repeat(100); // 300 bytes -> 2-byte varint
        assert_eq!(long_surface.len(), 300);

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
                surface: long_surface.clone(), // kind 0: 300-byte surface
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
        assert_eq!(tokens.len(), 4);
        assert_eq!(&*tokens[0].surface, "あいう");
        assert!(matches!(tokens[0].surface, Cow::Borrowed(_)));
        assert_eq!((tokens[0].lid, tokens[0].rid, tokens[0].cost), (1, 2, 100));

        assert_eq!(&*tokens[1].surface, "アイウ");
        assert!(matches!(tokens[1].surface, Cow::Owned(_)));
        assert_eq!((tokens[1].lid, tokens[1].rid, tokens[1].cost), (2, 1, 200));

        assert_eq!(&*tokens[2].surface, "愛憂");
        assert!(matches!(tokens[2].surface, Cow::Borrowed(_)));
        assert_eq!((tokens[2].lid, tokens[2].rid, tokens[2].cost), (1, 1, 300));

        assert_eq!(&*tokens[3].surface, long_surface);
        assert!(matches!(tokens[3].surface, Cow::Borrowed(_)));
        assert_eq!((tokens[3].lid, tokens[3].rid, tokens[3].cost), (1, 2, 400));

        let vu_tokens = dict.lookup("ゔぁゝゞ");
        assert_eq!(vu_tokens.len(), 1);
        assert_eq!(&*vu_tokens[0].surface, "ヴァヽヾ");
        assert!(matches!(vu_tokens[0].surface, Cow::Owned(_)));
        assert_eq!((vu_tokens[0].lid, vu_tokens[0].rid, vu_tokens[0].cost), (2, 2, 150));

        // common_prefix_search + tokens
        let input = "あいうえお";
        let matches = dict.common_prefix_search(input);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].count, 4);
        let cp_tokens: Vec<_> = dict
            .tokens(&input[..matches[0].len], matches[0].first, matches[0].count)
            .collect();
        assert_eq!(cp_tokens, tokens);

        // predictive_search
        let pred = dict.predictive_search("あい", 10);
        assert_eq!(pred.len(), 1);
        assert_eq!(pred[0].0, "あいう");
        assert_eq!(pred[0].1.count, 4);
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
