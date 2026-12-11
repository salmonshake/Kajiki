//! Binary dictionary format (`remozc.dic`).
//!
//! Layout (all integers little-endian):
//! - header: magic (8) | version u32 | section_count u32
//! - section table: section_count x { tag [u8; 4] | offset u64 | len u64 }
//! - sections, each aligned to 8 bytes:
//!   KEYS fst::Map reading -> (first_entry << 32) | entry_count
//!   ENTR [lid u16 | rid u16 | cost i16 | surface_len u16 | surface_off u32] (12 bytes each)
//!   STRS UTF-8 string pool
//!   CONN compressed connection matrix (see `connection.rs`)
//!   POSC count u32 | u8[count] (PosClass)
//!   POSN count u32 | u32[count + 1] offsets | UTF-8 blob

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
pub const ENTRY_SIZE: usize = 12;

const TAG_KEYS: [u8; 4] = *b"KEYS";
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token<'a> {
    pub index: u32,
    pub lid: u16,
    pub rid: u16,
    pub cost: i16,
    pub surface: &'a str,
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

/// Read-only dictionary over an owned buffer or a memory map.
pub struct Dictionary {
    data: Arc<Storage>,
    keys: Map<SectionBytes>,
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
        let entries = get(TAG_ENTR)?;
        let strings = get(TAG_STRS)?;
        let conn_sec = get(TAG_CONN)?;
        let posc_sec = get(TAG_POSC)?;
        let posn_sec = get(TAG_POSN)?;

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

    pub fn token(&self, index: u32) -> Option<Token<'_>> {
        let i = index as usize;
        if i >= self.entry_count() {
            return None;
        }
        let b = self.bytes();
        let at = self.entries.start + i * ENTRY_SIZE;
        let surface_len = read_u16(b, at + 6) as usize;
        let surface_off = read_u32(b, at + 8) as usize;
        let pool = &b[self.strings.clone()];
        let surface = pool
            .get(surface_off..surface_off + surface_len)
            .and_then(|s| std::str::from_utf8(s).ok())
            .unwrap_or("");
        Some(Token {
            index,
            lid: read_u16(b, at),
            rid: read_u16(b, at + 2),
            cost: read_u16(b, at + 4) as i16,
            surface,
        })
    }

    pub fn tokens(&self, first: u32, count: u32) -> impl Iterator<Item = Token<'_>> + '_ {
        (first..first.saturating_add(count)).filter_map(move |i| self.token(i))
    }

    /// Exact lookup of a reading. Tokens are sorted by cost ascending.
    pub fn lookup(&self, reading: &str) -> Vec<Token<'_>> {
        match self.keys.get(reading) {
            Some(v) => self.tokens((v >> 32) as u32, v as u32).collect(),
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
                let v = out.cat(node.final_output()).value();
                found.push(PrefixMatch {
                    len: i + 1,
                    first: (v >> 32) as u32,
                    count: v as u32,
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
            found.push((
                reading,
                PrefixMatch {
                    len,
                    first: (v >> 32) as u32,
                    count: v as u32,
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
        if let Some(bad) = entries.iter().find(|e| e.surface.len() > u16::MAX as usize) {
            return Err(format_err(format!("surface too long: {}", bad.reading)));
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

        // String pool and entry records.
        let mut strings: Vec<u8> = Vec::new();
        let mut string_offsets: HashMap<&str, u32> = HashMap::new();
        let mut entr: Vec<u8> = Vec::with_capacity(entries.len() * ENTRY_SIZE);
        for e in &entries {
            let off = match string_offsets.get(e.surface.as_str()) {
                Some(&o) => o,
                None => {
                    let o = u32::try_from(strings.len()).map_err(|_| format_err("string pool too large"))?;
                    strings.extend_from_slice(e.surface.as_bytes());
                    string_offsets.insert(e.surface.as_str(), o);
                    o
                }
            };
            entr.extend_from_slice(&e.lid.to_le_bytes());
            entr.extend_from_slice(&e.rid.to_le_bytes());
            entr.extend_from_slice(&e.cost.to_le_bytes());
            entr.extend_from_slice(&(e.surface.len() as u16).to_le_bytes());
            entr.extend_from_slice(&off.to_le_bytes());
        }

        // Reading -> entry range.
        let mut keys = MapBuilder::memory();
        let mut i = 0usize;
        while i < entries.len() {
            let mut j = i + 1;
            while j < entries.len() && entries[j].reading == entries[i].reading {
                j += 1;
            }
            let value = ((i as u64) << 32) | ((j - i) as u64);
            keys.insert(entries[i].reading.as_bytes(), value)?;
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
        let surfaces: Vec<&str> = tokens.iter().map(|t| t.surface).collect();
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
        let matches = dict.common_prefix_search("てんきです");
        let lens: Vec<usize> = matches.iter().map(|m| m.len).collect();
        assert_eq!(lens, vec![6, 9]);
        let first_surfaces: Vec<&str> = matches
            .iter()
            .map(|m| dict.tokens(m.first, m.count).next().unwrap().surface)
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
}
