//! Compact 2-level MARISA-style Patricia LOUDS trie (`KEYS` section).
//!
//! Readings are encoded into an order-preserving compact alphabet:
//! - In 7-bit mode (used whenever `< U+3041` <= 256, `U+3041..=U+30FF` <= 125, `> U+30FF` <= 128,
//!   which covers Mozc OSS with 157 / 93 / 7 chars): every kana maps to a single 7-bit symbol
//!   (`2..127`), `< U+3041` maps to `[0|1, 0..127]`, and `> U+30FF` maps to `[127, 0..127]`,
//!   strictly preserving UTF-8/Unicode order while packing `labels1` and `labels2` at 7 bits/edge.
//! - Otherwise falls back to an 8-bit order-preserving 1-byte/2-byte alphabet.
//!
//! Single-child non-terminal chains with tail length >= 1 are collapsed into Patricia
//! edges whose tails (`syms[1..]`) are stored in a reversed 2nd-level LOUDS trie so
//! walking parent pointers reads any tail in forward order. Frequent tail targets use
//! a 1-byte hot tier (`<= 256` entries) split via a rank bitvector from the cold tier.

use std::collections::{HashMap, VecDeque};

use crate::bits::{BitVecMeta, BitWriter, encode_bitvec_stride, read_u16, read_u32, read_u64};
use crate::error::{DictError, Result};

fn format_err(msg: impl Into<String>) -> DictError {
    DictError::Format(msg.into())
}

const MIN_TAIL_LEN: usize = 1;
const HOT_TAIL_CAP: usize = 256;
const HEADER_BYTES: usize = 40;

const KANA2_DIM: usize = 96; // U+3040..=U+309F
const KANA2_LEN: usize = KANA2_DIM * KANA2_DIM;
const KANA2_UNCACHED: u32 = u32::MAX;
const KANA2_DEAD: u32 = u32::MAX - 1;
const KANA_DEAD: u32 = u32::MAX;

#[derive(Clone, Copy)]
struct Kana2Entry {
    node: u32,
    tail_node: u32,
    final_key: u32,
}

/// Reusable per-thread lazy 2-hiragana-char trie jump table (~108 KiB).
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
                    node: KANA2_UNCACHED,
                    tail_node: 0,
                    final_key: u32::MAX,
                },
            );
        }
    }
}

#[derive(Clone, Copy)]
struct KanaRoot {
    node: u32,
    tail_node: u32,
    final_key: u32,
}

/// Encodes a char into 1 or 2 symbols (`u8`), preserving strict Unicode codepoint order.
#[derive(Clone)]
struct AlphabetCodec {
    label_bits: u8, // 7 or 8
    one_byte: usize,
    n_low: usize,
    n_mid: usize,
    chars: Vec<char>,
}

impl AlphabetCodec {
    fn from_chars(chars: Vec<char>) -> Result<Self> {
        let n_low = chars.iter().take_while(|&&c| (c as u32) < 0x3041).count();
        let n_mid = chars[n_low..]
            .iter()
            .take_while(|&&c| (c as u32) <= 0x30FF)
            .count();
        let n_high = chars.len() - n_low - n_mid;
        if n_low <= 256 && n_mid <= 125 && n_high <= 128 {
            Ok(Self {
                label_bits: 7,
                one_byte: 0,
                n_low,
                n_mid,
                chars,
            })
        } else {
            let n = chars.len();
            let one_byte = (0..=256usize)
                .rev()
                .find(|&k| k + (256 - k) * 256 >= n)
                .ok_or_else(|| format_err("too many distinct chars in readings"))?;
            Ok(Self {
                label_bits: 8,
                one_byte,
                n_low: 0,
                n_mid: 0,
                chars,
            })
        }
    }

    #[inline(always)]
    fn encode_index(&self, idx: usize) -> ([u8; 2], usize) {
        if self.label_bits == 7 {
            if idx < self.n_low {
                ([(idx >> 7) as u8, (idx & 0x7F) as u8], 2)
            } else if idx < self.n_low + self.n_mid {
                ([(2 + (idx - self.n_low)) as u8, 0], 1)
            } else {
                let hi = idx - self.n_low - self.n_mid;
                ([127, hi as u8], 2)
            }
        } else if idx < self.one_byte {
            ([idx as u8, 0], 1)
        } else {
            let rest = idx - self.one_byte;
            (
                [(self.one_byte + (rest >> 8)) as u8, (rest & 0xFF) as u8],
                2,
            )
        }
    }

    fn decode_syms_into(&self, syms: &[u8], out: &mut String) {
        out.reserve(syms.len() * 3);
        let mut i = 0usize;
        if self.label_bits == 7 {
            while i < syms.len() {
                let b0 = syms[i] as usize;
                let code = if b0 <= 1 {
                    if i + 1 >= syms.len() {
                        break;
                    }
                    let lo = syms[i + 1] as usize;
                    i += 2;
                    (b0 << 7) | lo
                } else if b0 < 127 {
                    i += 1;
                    self.n_low + (b0 - 2)
                } else {
                    if i + 1 >= syms.len() {
                        break;
                    }
                    let lo = syms[i + 1] as usize;
                    i += 2;
                    self.n_low + self.n_mid + lo
                };
                if let Some(&c) = self.chars.get(code) {
                    out.push(c);
                }
            }
        } else {
            while i < syms.len() {
                let b0 = syms[i] as usize;
                let code = if b0 < self.one_byte {
                    i += 1;
                    b0
                } else if i + 1 < syms.len() {
                    let lo = syms[i + 1] as usize;
                    i += 2;
                    self.one_byte + ((b0 - self.one_byte) << 8 | lo)
                } else {
                    break;
                };
                if let Some(&c) = self.chars.get(code) {
                    out.push(c);
                }
            }
        }
    }

    fn decode_syms(&self, syms: &[u8]) -> String {
        let mut s = String::with_capacity(syms.len() * 3);
        self.decode_syms_into(syms, &mut s);
        s
    }
}

fn pack_labels(labels: &[u8], label_bits: u8) -> Vec<u8> {
    if label_bits == 8 {
        return labels.to_vec();
    }
    let byte_len = (labels.len() * 7).div_ceil(8) + 2;
    let mut out = vec![0u8; byte_len];
    for (i, &lbl) in labels.iter().enumerate() {
        let bit_pos = i * 7;
        let byte_pos = bit_pos >> 3;
        let bit_off = (bit_pos & 7) as u32;
        let shifted = u16::from(lbl & 0x7F) << bit_off;
        out[byte_pos] |= shifted as u8;
        out[byte_pos + 1] |= (shifted >> 8) as u8;
    }
    out
}

#[derive(Default)]
struct BuildNode {
    children: Vec<(u8, usize)>,
    orig_idx: u32,
}

fn insert_plain(nodes: &mut Vec<BuildNode>, key: &[u8], orig_idx: u32) {
    let mut u = 0usize;
    for &b in key {
        let next = match nodes[u].children.binary_search_by_key(&b, |&(k, _)| k) {
            Ok(pos) => nodes[u].children[pos].1,
            Err(pos) => {
                let id = nodes.len();
                nodes.push(BuildNode {
                    children: Vec::new(),
                    orig_idx: u32::MAX,
                });
                nodes[u].children.insert(pos, (b, id));
                id
            }
        };
        u = next;
    }
    nodes[u].orig_idx = orig_idx;
}

/// Builds a 2-level MARISA Patricia LOUDS trie for sorted unique `readings`.
pub(crate) fn build(readings: &[&str]) -> Result<(Vec<u8>, Vec<usize>)> {
    let mut chars: Vec<char> = Vec::new();
    let mut seen = HashMap::new();
    for &r in readings {
        for c in r.chars() {
            if seen.insert(c, ()).is_none() {
                chars.push(c);
            }
        }
    }
    chars.sort_unstable();
    let codec = AlphabetCodec::from_chars(chars)?;
    let char_map: HashMap<char, usize> = codec
        .chars
        .iter()
        .enumerate()
        .map(|(i, &c)| (c, i))
        .collect();

    // 1. Build plain trie over encoded readings.
    let mut plain = vec![BuildNode {
        children: Vec::new(),
        orig_idx: u32::MAX,
    }];
    let mut enc = Vec::new();
    for (idx, &r) in readings.iter().enumerate() {
        enc.clear();
        for c in r.chars() {
            let (buf, len) = codec.encode_index(char_map[&c]);
            enc.extend_from_slice(&buf[..len]);
        }
        insert_plain(&mut plain, &enc, idx as u32);
    }

    // 2. Collapse single-child non-terminal chains of tail length >= MIN_TAIL_LEN in BFS order.
    struct PatEdge {
        first_byte: u8,
        tail: Option<Vec<u8>>,
    }
    let mut bfs_plain: Vec<usize> = Vec::new();
    let mut bfs_edges: Vec<Vec<PatEdge>> = Vec::new();
    let mut queue = VecDeque::new();
    queue.push_back(0usize);

    let mut unique_tails: Vec<Vec<u8>> = Vec::new();
    let mut tail_seen: HashMap<Vec<u8>, ()> = HashMap::new();

    while let Some(u) = queue.pop_front() {
        bfs_plain.push(u);
        let mut edges = Vec::with_capacity(plain[u].children.len());
        for &(b0, v) in &plain[u].children {
            let mut cur = v;
            let mut tail_bytes: Vec<u8> = Vec::new();
            while plain[cur].orig_idx == u32::MAX && plain[cur].children.len() == 1 {
                let (b1, nxt) = plain[cur].children[0];
                tail_bytes.push(b1);
                cur = nxt;
            }
            if tail_bytes.len() >= MIN_TAIL_LEN {
                if tail_seen.insert(tail_bytes.clone(), ()).is_none() {
                    unique_tails.push(tail_bytes.clone());
                }
                edges.push(PatEdge {
                    first_byte: b0,
                    tail: Some(tail_bytes),
                });
                queue.push_back(cur);
            } else {
                edges.push(PatEdge {
                    first_byte: b0,
                    tail: None,
                });
                queue.push_back(v);
            }
        }
        bfs_edges.push(edges);
    }

    // 3. Level 2 reversed LOUDS trie for `unique_tails`.
    unique_tails.sort_unstable();
    let mut rev_plain = vec![BuildNode {
        children: Vec::new(),
        orig_idx: u32::MAX,
    }];
    let mut rev_buf = Vec::new();
    for (ti, t) in unique_tails.iter().enumerate() {
        rev_buf.clear();
        rev_buf.extend(t.iter().rev().copied());
        insert_plain(&mut rev_plain, &rev_buf, ti as u32);
    }
    let mut rev_queue = VecDeque::new();
    rev_queue.push_back(0usize);
    let mut louds2_bits: Vec<u64> = Vec::new();
    let mut louds2_len = 0usize;
    let mut labels2: Vec<u8> = Vec::new();
    let mut tail_to_l2_node: HashMap<Vec<u8>, u32> = HashMap::with_capacity(unique_tails.len());

    let push_bit = |words: &mut Vec<u64>, len: &mut usize, bit: bool| {
        let wi = *len >> 6;
        if wi >= words.len() {
            words.push(0);
        }
        if bit {
            words[wi] |= 1u64 << (*len & 63);
        }
        *len += 1;
    };

    let mut l2_node_id = 0u32;
    while let Some(u) = rev_queue.pop_front() {
        let orig = rev_plain[u].orig_idx;
        if orig != u32::MAX {
            tail_to_l2_node.insert(unique_tails[orig as usize].clone(), l2_node_id);
        }
        for &(b, child) in &rev_plain[u].children {
            push_bit(&mut louds2_bits, &mut louds2_len, true);
            labels2.push(b);
            rev_queue.push_back(child);
        }
        push_bit(&mut louds2_bits, &mut louds2_len, false);
        l2_node_id += 1;
    }
    let l2_nodes = l2_node_id as usize;
    let louds2_bytes = encode_bitvec_stride(&louds2_bits, louds2_len, false, true, false, 8);

    // 4. Level 1 LOUDS, `is_term`, `has_tail`, packed `labels1`, and packed `tail_nodes`.
    let l1_nodes = bfs_plain.len();
    let l1_edges = l1_nodes.saturating_sub(1);
    let mut louds1_bits: Vec<u64> = Vec::with_capacity((l1_nodes * 2).div_ceil(64));
    let mut louds1_len = 0usize;
    let mut term_bits = vec![0u64; l1_nodes.div_ceil(64)];
    let mut has_tail_bits = vec![0u64; l1_edges.div_ceil(64)];
    let mut labels1: Vec<u8> = Vec::with_capacity(l1_edges);
    let mut tail_nodes: Vec<u32> = Vec::new();
    let mut bfs_order: Vec<usize> = Vec::with_capacity(readings.len());

    let mut edge_idx = 0usize;
    for (u_bfs, (&u_plain, edges)) in bfs_plain.iter().zip(&bfs_edges).enumerate() {
        let orig = plain[u_plain].orig_idx;
        if orig != u32::MAX {
            term_bits[u_bfs >> 6] |= 1u64 << (u_bfs & 63);
            bfs_order.push(orig as usize);
        }
        for e in edges {
            push_bit(&mut louds1_bits, &mut louds1_len, true);
            labels1.push(e.first_byte);
            if let Some(t) = &e.tail {
                has_tail_bits[edge_idx >> 6] |= 1u64 << (edge_idx & 63);
                tail_nodes.push(tail_to_l2_node[t]);
            }
            edge_idx += 1;
        }
        push_bit(&mut louds1_bits, &mut louds1_len, false);
    }

    let louds1_bytes = encode_bitvec_stride(&louds1_bits, louds1_len, false, false, true, 8);
    let term_bytes = encode_bitvec_stride(&term_bits, l1_nodes, true, false, false, 8);
    let has_tail_bytes = encode_bitvec_stride(&has_tail_bits, l1_edges, true, false, false, 8);
    let labels1_packed = pack_labels(&labels1, codec.label_bits);
    let labels2_packed = pack_labels(&labels2, codec.label_bits);

    let max_tail_node = tail_nodes.iter().copied().max().unwrap_or(0);
    let tail_node_bits = if max_tail_node == 0 {
        0u32
    } else {
        32 - max_tail_node.leading_zeros()
    };

    // Choose 2-tier tail storage (top 256 frequent tail targets at 1 byte + remaining at tail_node_bits)
    // whenever it is strictly smaller than flat `tail_node_bits` storage.
    let mut tail_freq: HashMap<u32, u64> = HashMap::new();
    for &tn in &tail_nodes {
        *tail_freq.entry(tn).or_default() += 1;
    }
    let mut freq_list: Vec<(u32, u64)> = tail_freq.into_iter().collect();
    freq_list.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));

    let flat_bytes = (tail_nodes.len() * tail_node_bits as usize).div_ceil(8) + 8;
    let hot_k = freq_list.len().min(HOT_TAIL_CAP);
    let hot_occ: usize = freq_list[..hot_k].iter().map(|&(_, c)| c as usize).sum();
    let cold_occ = tail_nodes.len() - hot_occ;
    let two_tier_est = hot_k * 4
        + 12
        + tail_nodes.len().div_ceil(64) * 8
        + (tail_nodes.len().div_ceil(256) + 1) * 4
        + hot_occ
        + (cold_occ * tail_node_bits as usize).div_ceil(8)
        + 8;

    let (hot_tail_table, is_cold_bytes, hot_tails, cold_tails_bytes) = if tail_node_bits > 8
        && hot_k > 0
        && two_tier_est < flat_bytes
    {
        let table: Vec<u32> = freq_list[..hot_k].iter().map(|&(tn, _)| tn).collect();
        let hot_map: HashMap<u32, u8> = table
            .iter()
            .enumerate()
            .map(|(i, &tn)| (tn, i as u8))
            .collect();
        let mut is_cold_bits = vec![0u64; tail_nodes.len().div_ceil(64)];
        let mut h_tails = Vec::with_capacity(hot_occ);
        let mut c_writer =
            BitWriter::with_capacity_bytes((cold_occ * tail_node_bits as usize).div_ceil(8) + 8);
        for (i, &tn) in tail_nodes.iter().enumerate() {
            if let Some(&code) = hot_map.get(&tn) {
                h_tails.push(code);
            } else {
                is_cold_bits[i >> 6] |= 1u64 << (i & 63);
                c_writer.push_bits(u64::from(tn), tail_node_bits);
            }
        }
        let ic_bytes = encode_bitvec_stride(&is_cold_bits, tail_nodes.len(), true, false, false, 8);
        let (c_bytes, _) = c_writer.finish();
        (table, ic_bytes, h_tails, c_bytes)
    } else {
        let mut c_writer = BitWriter::with_capacity_bytes(flat_bytes);
        for &tn in &tail_nodes {
            c_writer.push_bits(u64::from(tn), tail_node_bits);
        }
        let (c_bytes, _) = c_writer.finish();
        (Vec::new(), Vec::new(), Vec::new(), c_bytes)
    };

    // Header (40 bytes):
    //   u32 key_count | u32 l1_nodes | u32 l2_nodes | u32 one_byte |
    //   u32 alpha_count | u32 tail_count | u8 tail_node_bits | u8 label_bits |
    //   u16 n_low | u16 n_mid | u16 hot_tail_count | u32 hot_tails_len | u32 reserved
    let total = HEADER_BYTES
        + codec.chars.len() * 4
        + louds1_bytes.len()
        + term_bytes.len()
        + has_tail_bytes.len()
        + labels1_packed.len()
        + hot_tail_table.len() * 4
        + is_cold_bytes.len()
        + hot_tails.len()
        + 4
        + cold_tails_bytes.len()
        + louds2_bytes.len()
        + labels2_packed.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&(readings.len() as u32).to_le_bytes());
    out.extend_from_slice(&(l1_nodes as u32).to_le_bytes());
    out.extend_from_slice(&(l2_nodes as u32).to_le_bytes());
    out.extend_from_slice(&(codec.one_byte as u32).to_le_bytes());
    out.extend_from_slice(&(codec.chars.len() as u32).to_le_bytes());
    out.extend_from_slice(&(tail_nodes.len() as u32).to_le_bytes());
    out.extend_from_slice(&[tail_node_bits as u8, codec.label_bits]);
    out.extend_from_slice(&(codec.n_low as u16).to_le_bytes());
    out.extend_from_slice(&(codec.n_mid as u16).to_le_bytes());
    out.extend_from_slice(&(hot_tail_table.len() as u16).to_le_bytes());
    out.extend_from_slice(&(hot_tails.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for &c in &codec.chars {
        out.extend_from_slice(&(c as u32).to_le_bytes());
    }
    out.extend_from_slice(&louds1_bytes);
    out.extend_from_slice(&term_bytes);
    out.extend_from_slice(&has_tail_bytes);
    out.extend_from_slice(&labels1_packed);
    for &tn in &hot_tail_table {
        out.extend_from_slice(&tn.to_le_bytes());
    }
    out.extend_from_slice(&is_cold_bytes);
    out.extend_from_slice(&hot_tails);
    out.extend_from_slice(&(cold_tails_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&cold_tails_bytes);
    out.extend_from_slice(&louds2_bytes);
    out.extend_from_slice(&labels2_packed);
    Ok((out, bfs_order))
}

/// Validated read-only view of the `KEYS` section with precomputed char & 1-kana jump tables.
pub(crate) struct KeysTrie {
    key_count: usize,
    codec: AlphabetCodec,
    tail_node_bits: u32,
    tail_node_mask: u64,
    ascii_code: [u16; 128],
    kana_code: Box<[u16; 192]>,
    louds1: BitVecMeta,
    term: BitVecMeta,
    has_tail: BitVecMeta,
    labels1_off: usize,
    hot_tail_count: usize,
    hot_tail_table_off: usize,
    is_cold_tail: BitVecMeta,
    hot_tails_off: usize,
    cold_tails_off: usize,
    louds2: BitVecMeta,
    labels2_off: usize,
    kana_roots: Box<[KanaRoot; 192]>,
}

impl KeysTrie {
    pub fn parse(bytes: &[u8], start: usize, end: usize) -> Result<Self> {
        if start + HEADER_BYTES > end || end > bytes.len() {
            return Err(format_err("keys section truncated header"));
        }
        let key_count = read_u32(bytes, start) as usize;
        let l1_nodes = read_u32(bytes, start + 4) as usize;
        let l2_nodes = read_u32(bytes, start + 8) as usize;
        let one_byte = read_u32(bytes, start + 12) as usize;
        let alpha_count = read_u32(bytes, start + 16) as usize;
        let tail_count = read_u32(bytes, start + 20) as usize;
        let tail_node_bits = u32::from(bytes[start + 24]);
        let label_bits = bytes[start + 25];
        let n_low = read_u16(bytes, start + 26) as usize;
        let n_mid = read_u16(bytes, start + 28) as usize;
        let hot_tail_count = read_u16(bytes, start + 30) as usize;
        let hot_tails_len = read_u32(bytes, start + 32) as usize;
        if (label_bits != 7 && label_bits != 8)
            || one_byte > 256
            || tail_node_bits > 31
            || l1_nodes == 0
            || l2_nodes == 0
            || hot_tail_count > HOT_TAIL_CAP
            || hot_tails_len > tail_count
            || (label_bits == 7 && n_low + n_mid > alpha_count)
        {
            return Err(format_err("keys section invalid header"));
        }

        let mut at = start + HEADER_BYTES;
        let alpha_end = at
            .checked_add(
                alpha_count
                    .checked_mul(4)
                    .ok_or_else(|| format_err("keys overflow"))?,
            )
            .filter(|&e| e <= end)
            .ok_or_else(|| format_err("keys alphabet truncated"))?;
        let mut alphabet = Vec::with_capacity(alpha_count);
        let mut ascii_code = [u16::MAX; 128];
        let mut kana_code = Box::new([u16::MAX; 192]);
        for i in 0..alpha_count {
            let cp = read_u32(bytes, at + i * 4);
            let c =
                char::from_u32(cp).ok_or_else(|| format_err("invalid char in keys alphabet"))?;
            alphabet.push(c);
            let cu = c as u32;
            if cu < 128 {
                ascii_code[cu as usize] = i as u16;
            } else if (0x3040..=0x30FF).contains(&cu) {
                kana_code[(cu - 0x3040) as usize] = i as u16;
            }
        }
        at = alpha_end;

        let (louds1, next) = BitVecMeta::parse(bytes, at, end)?;
        at = next;
        let (term, next) = BitVecMeta::parse(bytes, at, end)?;
        at = next;
        let (has_tail, next) = BitVecMeta::parse(bytes, at, end)?;
        at = next;

        let l1_edges = l1_nodes - 1;
        let l1_label_bytes = if label_bits == 8 {
            l1_edges
        } else {
            (l1_edges * 7).div_ceil(8) + 2
        };
        let labels1_off = at;
        let labels1_end = labels1_off
            .checked_add(l1_label_bytes)
            .filter(|&e| e <= end)
            .ok_or_else(|| format_err("keys labels1 truncated"))?;
        at = labels1_end;

        let hot_tail_table_off = at;
        let hot_table_end = hot_tail_table_off
            .checked_add(hot_tail_count * 4)
            .filter(|&e| e <= end)
            .ok_or_else(|| format_err("keys hot_tail_table truncated"))?;
        at = hot_table_end;

        let (is_cold_tail, hot_tails_off, cold_count) = if hot_tail_count > 0 {
            let (bv, next) = BitVecMeta::parse(bytes, at, end)?;
            if bv.bit_len != tail_count || bv.ones + hot_tails_len != tail_count {
                return Err(format_err("keys is_cold_tail count mismatch"));
            }
            let ht_off = next;
            let ht_end = ht_off
                .checked_add(hot_tails_len)
                .filter(|&e| e <= end)
                .ok_or_else(|| format_err("keys hot_tails truncated"))?;
            at = ht_end;
            (bv, ht_off, bv.ones)
        } else {
            if hot_tails_len != 0 {
                return Err(format_err("keys unexpected hot_tails"));
            }
            (BitVecMeta::default(), at, tail_count)
        };

        if at + 4 > end {
            return Err(format_err("keys cold_tails length truncated"));
        }
        let tn_len = read_u32(bytes, at) as usize;
        at += 4;
        let cold_tails_off = at;
        let tn_end = cold_tails_off
            .checked_add(tn_len)
            .filter(|&e| e <= end)
            .ok_or_else(|| format_err("keys cold_tails truncated"))?;
        if tn_len < (cold_count * tail_node_bits as usize).div_ceil(8) + 8 {
            return Err(format_err("keys cold_tails too short"));
        }
        at = tn_end;

        let (louds2, next) = BitVecMeta::parse(bytes, at, end)?;
        at = next;
        let l2_edges = l2_nodes - 1;
        let l2_label_bytes = if label_bits == 8 {
            l2_edges
        } else {
            (l2_edges * 7).div_ceil(8) + 2
        };
        let labels2_off = at;
        let labels2_end = labels2_off
            .checked_add(l2_label_bytes)
            .filter(|&e| e <= end)
            .ok_or_else(|| format_err("keys labels2 truncated"))?;
        if labels2_end != end {
            return Err(format_err("keys section trailing bytes"));
        }
        if term.ones != key_count || has_tail.ones != tail_count {
            return Err(format_err("keys section bitvector count mismatch"));
        }

        let tail_node_mask = if tail_node_bits == 0 {
            0
        } else {
            (1u64 << tail_node_bits) - 1
        };
        let codec = AlphabetCodec {
            label_bits,
            one_byte,
            n_low,
            n_mid,
            chars: alphabet,
        };
        let mut trie = KeysTrie {
            key_count,
            codec,
            tail_node_bits,
            tail_node_mask,
            ascii_code,
            kana_code,
            louds1,
            term,
            has_tail,
            labels1_off,
            hot_tail_count,
            hot_tail_table_off,
            is_cold_tail,
            hot_tails_off,
            cold_tails_off,
            louds2,
            labels2_off,
            kana_roots: Box::new(
                [KanaRoot {
                    node: KANA_DEAD,
                    tail_node: 0,
                    final_key: u32::MAX,
                }; 192],
            ),
        };
        trie.build_kana_roots(bytes);
        Ok(trie)
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.key_count
    }

    #[inline(always)]
    fn label_at(&self, bytes: &[u8], off: usize, idx: usize) -> u8 {
        if self.codec.label_bits == 7 {
            let bit_pos = idx * 7;
            ((read_u16(bytes, off + (bit_pos >> 3)) >> (bit_pos & 7)) & 0x7F) as u8
        } else {
            bytes[off + idx]
        }
    }

    #[inline(always)]
    fn encode_char(&self, c: char) -> ([u8; 2], usize) {
        let cu = c as u32;
        let code = if (0x3040..=0x30FF).contains(&cu) {
            self.kana_code[(cu - 0x3040) as usize]
        } else if cu < 128 {
            self.ascii_code[cu as usize]
        } else {
            match self.codec.chars.binary_search(&c) {
                Ok(i) => i as u16,
                Err(_) => u16::MAX,
            }
        };
        if code == u16::MAX {
            return ([0, 0], 0);
        }
        self.codec.encode_index(code as usize)
    }

    #[inline(always)]
    fn children_range(&self, bytes: &[u8], u: usize) -> (usize, usize) {
        let first_pos = if u == 0 {
            0
        } else {
            self.louds1.select0(bytes, u - 1) + 1
        };
        let first_edge = first_pos - u;
        let mut wi = first_pos >> 6;
        let bit_off = first_pos & 63;
        let mut inv = (!self.louds1.word(bytes, wi)) >> bit_off;
        if inv != 0 {
            return (first_edge, inv.trailing_zeros() as usize);
        }
        let mut deg = 64 - bit_off;
        loop {
            wi += 1;
            inv = !self.louds1.word(bytes, wi);
            if inv != 0 {
                return (first_edge, deg + inv.trailing_zeros() as usize);
            }
            deg += 64;
        }
    }

    #[inline(always)]
    fn find_child_edge(&self, bytes: &[u8], u: usize, label: u8) -> Option<usize> {
        let (first_edge, deg) = self.children_range(bytes, u);
        if deg == 0 {
            return None;
        }
        if self.codec.label_bits == 8 {
            let slice = &bytes[self.labels1_off + first_edge..self.labels1_off + first_edge + deg];
            if deg <= 8 {
                for (i, &b) in slice.iter().enumerate() {
                    if b >= label {
                        return (b == label).then_some(first_edge + i);
                    }
                }
                None
            } else {
                slice.binary_search(&label).ok().map(|i| first_edge + i)
            }
        } else if deg <= 8 {
            for i in 0..deg {
                let b = self.label_at(bytes, self.labels1_off, first_edge + i);
                if b >= label {
                    return (b == label).then_some(first_edge + i);
                }
            }
            None
        } else {
            let mut lo = 0usize;
            let mut hi = deg;
            while lo < hi {
                let mid = (lo + hi) >> 1;
                let b = self.label_at(bytes, self.labels1_off, first_edge + mid);
                if b < label {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            if lo < deg && self.label_at(bytes, self.labels1_off, first_edge + lo) == label {
                Some(first_edge + lo)
            } else {
                None
            }
        }
    }

    #[inline(always)]
    fn edge_tail_node(&self, bytes: &[u8], edge: usize) -> u32 {
        if !self.has_tail.get(bytes, edge) {
            return 0;
        }
        let idx = self.has_tail.rank1(bytes, edge);
        let cold_idx = if self.hot_tail_count == 0 {
            idx
        } else {
            let c_idx = self.is_cold_tail.rank1(bytes, idx);
            if !self.is_cold_tail.get(bytes, idx) {
                let code = bytes[self.hot_tails_off + (idx - c_idx)] as usize;
                return read_u32(bytes, self.hot_tail_table_off + code * 4);
            }
            c_idx
        };
        let bit_pos = cold_idx * self.tail_node_bits as usize;
        let byte_pos = self.cold_tails_off + (bit_pos >> 3);
        let bit_off = (bit_pos & 7) as u32;
        ((read_u64(bytes, byte_pos) >> bit_off) & self.tail_node_mask) as u32
    }

    #[inline(always)]
    fn step_byte(&self, bytes: &[u8], node: u32, tail_node: u32, b: u8) -> Option<(u32, u32)> {
        if tail_node != 0 {
            let t = tail_node as usize;
            if self.label_at(bytes, self.labels2_off, t - 1) != b {
                return None;
            }
            let pos = self.louds2.select1(bytes, t - 1);
            let parent = (pos - (t - 1)) as u32;
            Some((node, parent))
        } else {
            let edge = self.find_child_edge(bytes, node as usize, b)?;
            let next_node = (edge + 1) as u32;
            let next_tail = self.edge_tail_node(bytes, edge);
            Some((next_node, next_tail))
        }
    }

    #[inline(always)]
    fn terminal_key(&self, bytes: &[u8], node: u32, tail_node: u32) -> u32 {
        if tail_node == 0 && self.term.get(bytes, node as usize) {
            self.term.rank1(bytes, node as usize) as u32
        } else {
            u32::MAX
        }
    }

    fn build_kana_roots(&mut self, bytes: &[u8]) {
        for idx in 0..192usize {
            let c = char::from_u32(0x3040 + idx as u32).unwrap();
            let (buf, len) = self.encode_char(c);
            if len == 0 {
                continue;
            }
            let mut state = (0u32, 0u32);
            let mut ok = true;
            for &b in &buf[..len] {
                match self.step_byte(bytes, state.0, state.1, b) {
                    Some(nxt) => state = nxt,
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                let final_key = self.terminal_key(bytes, state.0, state.1);
                self.kana_roots[idx] = KanaRoot {
                    node: state.0,
                    tail_node: state.1,
                    final_key,
                };
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn fill_kana2(
        &self,
        bytes: &[u8],
        kr: KanaRoot,
        idx2: usize,
        slot: &mut Kana2Entry,
    ) -> Kana2Entry {
        let code = self.kana_code[idx2];
        if code == u16::MAX {
            let dead = Kana2Entry {
                node: KANA2_DEAD,
                tail_node: 0,
                final_key: u32::MAX,
            };
            *slot = dead;
            return dead;
        }
        let (buf, len) = self.codec.encode_index(code as usize);
        let res = if len == 1 {
            self.step_byte(bytes, kr.node, kr.tail_node, buf[0])
        } else {
            self.step_byte(bytes, kr.node, kr.tail_node, buf[0])
                .and_then(|(n, t)| self.step_byte(bytes, n, t, buf[1]))
        };
        let entry = match res {
            Some((n, t)) => Kana2Entry {
                node: n,
                tail_node: t,
                final_key: self.terminal_key(bytes, n, t),
            },
            None => Kana2Entry {
                node: KANA2_DEAD,
                tail_node: 0,
                final_key: u32::MAX,
            },
        };
        *slot = entry;
        entry
    }

    /// Exact lookup returning `key_id` (`0..key_count`).
    #[inline]
    pub fn get(&self, bytes: &[u8], reading: &str) -> Option<u32> {
        let mut node = 0u32;
        let mut tail_node = 0u32;
        for c in reading.chars() {
            let (buf, len) = self.encode_char(c);
            if len == 0 {
                return None;
            }
            for &b in &buf[..len] {
                (node, tail_node) = self.step_byte(bytes, node, tail_node, b)?;
            }
        }
        let k = self.terminal_key(bytes, node, tail_node);
        (k != u32::MAX).then_some(k)
    }

    #[inline]
    fn walk_rest(
        &self,
        bytes: &[u8],
        input: &str,
        start_byte: usize,
        mut node: u32,
        mut tail_node: u32,
        mut f: impl FnMut(usize, u32),
    ) {
        let ib = input.as_bytes();
        let mut pos = start_byte;
        while pos < ib.len() {
            let b0 = ib[pos];
            if b0 == 0xE3 && pos + 2 < ib.len() && (0x81..=0x83).contains(&ib[pos + 1]) {
                let idx = ((ib[pos + 1] - 0x81) as usize) * 64 + ((ib[pos + 2] & 0x3F) as usize);
                let code = self.kana_code[idx];
                if code == u16::MAX {
                    break;
                }
                let (buf, len) = self.codec.encode_index(code as usize);
                let Some(s0) = self.step_byte(bytes, node, tail_node, buf[0]) else {
                    break;
                };
                let next = if len == 1 {
                    s0
                } else {
                    let Some(s1) = self.step_byte(bytes, s0.0, s0.1, buf[1]) else {
                        break;
                    };
                    s1
                };
                node = next.0;
                tail_node = next.1;
                pos += 3;
                if tail_node == 0 && self.term.get(bytes, node as usize) {
                    f(pos, self.term.rank1(bytes, node as usize) as u32);
                }
                continue;
            }
            let Some(c) = input[pos..].chars().next() else {
                break;
            };
            let (buf, len) = self.encode_char(c);
            if len == 0 {
                break;
            }
            let Some(s0) = self.step_byte(bytes, node, tail_node, buf[0]) else {
                break;
            };
            let next = if len == 1 {
                s0
            } else {
                let Some(s1) = self.step_byte(bytes, s0.0, s0.1, buf[1]) else {
                    break;
                };
                s1
            };
            node = next.0;
            tail_node = next.1;
            pos += c.len_utf8();
            if tail_node == 0 && self.term.get(bytes, node as usize) {
                f(pos, self.term.rank1(bytes, node as usize) as u32);
            }
        }
    }

    #[inline]
    pub fn for_each_prefix(&self, bytes: &[u8], input: &str, mut f: impl FnMut(usize, u32)) {
        let ib = input.as_bytes();
        let (node, tail_node, start_idx) =
            if ib.len() >= 3 && ib[0] == 0xE3 && (0x81..=0x83).contains(&ib[1]) {
                let idx = ((ib[1] - 0x81) as usize) * 64 + ((ib[2] & 0x3F) as usize);
                let kr = self.kana_roots[idx];
                if kr.node == KANA_DEAD {
                    return;
                }
                if kr.final_key != u32::MAX {
                    f(3, kr.final_key);
                }
                if ib.len() == 3 {
                    return;
                }
                (kr.node, kr.tail_node, 3usize)
            } else {
                (0u32, 0u32, 0usize)
            };
        self.walk_rest(bytes, input, start_idx, node, tail_node, f);
    }

    #[inline]
    pub fn for_each_prefix_cached(
        &self,
        bytes: &[u8],
        input: &str,
        cache: &mut Kana2Cache,
        mut f: impl FnMut(usize, u32),
    ) {
        let ib = input.as_bytes();
        let (node, tail_node, start_idx) =
            if ib.len() >= 3 && ib[0] == 0xE3 && (0x81..=0x83).contains(&ib[1]) {
                let idx1 = ((ib[1] - 0x81) as usize) * 64 + ((ib[2] & 0x3F) as usize);
                let kr = self.kana_roots[idx1];
                if kr.node == KANA_DEAD {
                    return;
                }
                if kr.final_key != u32::MAX {
                    f(3, kr.final_key);
                }
                if ib.len() == 3 {
                    return;
                }
                if idx1 < KANA2_DIM
                    && ib.len() >= 6
                    && ib[3] == 0xE3
                    && (ib[4] == 0x81 || (ib[4] == 0x82 && ib[5] < 0xA0))
                    && cache.entries.len() == KANA2_LEN
                {
                    let idx2 = ((ib[4] - 0x81) as usize) * 64 + ((ib[5] & 0x3F) as usize);
                    let slot_idx = idx1 * KANA2_DIM + idx2;
                    let mut e = cache.entries[slot_idx];
                    if e.node == KANA2_UNCACHED {
                        e = self.fill_kana2(bytes, kr, idx2, &mut cache.entries[slot_idx]);
                    }
                    if e.node == KANA2_DEAD {
                        return;
                    }
                    if e.final_key != u32::MAX {
                        f(6, e.final_key);
                    }
                    if ib.len() == 6 {
                        return;
                    }
                    (e.node, e.tail_node, 6usize)
                } else {
                    (kr.node, kr.tail_node, 3usize)
                }
            } else {
                (0u32, 0u32, 0usize)
            };
        self.walk_rest(bytes, input, start_idx, node, tail_node, f);
    }

    fn append_tail_bytes(&self, bytes: &[u8], mut cur: u32, out: &mut Vec<u8>) {
        while cur != 0 {
            let t = cur as usize;
            out.push(self.label_at(bytes, self.labels2_off, t - 1));
            let pos = self.louds2.select1(bytes, t - 1);
            cur = (pos - (t - 1)) as u32;
        }
    }

    /// Readings starting with `prefix`, in exact UTF-8 byte order, at most `limit`.
    pub fn predictive_search(
        &self,
        bytes: &[u8],
        prefix: &str,
        limit: usize,
    ) -> Vec<(String, u32)> {
        if limit == 0 {
            return Vec::new();
        }
        let mut enc_buf = Vec::with_capacity(prefix.len());
        let mut node = 0u32;
        let mut tail_node = 0u32;
        for c in prefix.chars() {
            let (buf, len) = self.encode_char(c);
            if len == 0 {
                return Vec::new();
            }
            for &b in &buf[..len] {
                enc_buf.push(b);
                let Some(nxt) = self.step_byte(bytes, node, tail_node, b) else {
                    return Vec::new();
                };
                node = nxt.0;
                tail_node = nxt.1;
            }
        }
        if tail_node != 0 {
            self.append_tail_bytes(bytes, tail_node, &mut enc_buf);
        }

        let mut results = Vec::new();
        self.dfs(bytes, node as usize, &mut enc_buf, limit, &mut results);
        results
    }

    /// Visits up to `limit` readings starting with `prefix` in exact UTF-8 byte order,
    /// reusing a single internal string buffer. Stops early when `f` returns `false`.
    pub fn for_each_predictive(
        &self,
        bytes: &[u8],
        prefix: &str,
        limit: usize,
        mut f: impl FnMut(&str, u32) -> bool,
    ) {
        if limit == 0 {
            return;
        }
        let mut enc_buf = Vec::with_capacity(prefix.len());
        let mut node = 0u32;
        let mut tail_node = 0u32;
        for c in prefix.chars() {
            let (buf, len) = self.encode_char(c);
            if len == 0 {
                return;
            }
            for &b in &buf[..len] {
                enc_buf.push(b);
                let Some(nxt) = self.step_byte(bytes, node, tail_node, b) else {
                    return;
                };
                node = nxt.0;
                tail_node = nxt.1;
            }
        }
        if tail_node != 0 {
            self.append_tail_bytes(bytes, tail_node, &mut enc_buf);
        }

        let mut key_buf = String::new();
        let mut remaining = limit;
        self.for_each_predictive_dfs(
            bytes,
            node as usize,
            &mut enc_buf,
            &mut key_buf,
            &mut remaining,
            &mut f,
        );
    }

    fn for_each_predictive_dfs(
        &self,
        bytes: &[u8],
        u: usize,
        enc_buf: &mut Vec<u8>,
        key_buf: &mut String,
        remaining: &mut usize,
        f: &mut impl FnMut(&str, u32) -> bool,
    ) -> bool {
        if self.term.get(bytes, u) {
            let key_id = self.term.rank1(bytes, u) as u32;
            key_buf.clear();
            self.codec.decode_syms_into(enc_buf, key_buf);
            let keep_going = f(key_buf, key_id);
            *remaining -= 1;
            if !keep_going || *remaining == 0 {
                return false;
            }
        }
        let (first_edge, deg) = self.children_range(bytes, u);
        for i in 0..deg {
            let edge = first_edge + i;
            let saved_len = enc_buf.len();
            enc_buf.push(self.label_at(bytes, self.labels1_off, edge));
            let tn = self.edge_tail_node(bytes, edge);
            if tn != 0 {
                self.append_tail_bytes(bytes, tn, enc_buf);
            }
            let keep_going =
                self.for_each_predictive_dfs(bytes, edge + 1, enc_buf, key_buf, remaining, f);
            enc_buf.truncate(saved_len);
            if !keep_going {
                return false;
            }
        }
        true
    }

    /// Visits every reading in UTF-8 byte order along with its `key_id`.
    pub fn for_each_key(&self, bytes: &[u8], mut f: impl FnMut(&str, u32)) {
        let mut enc_buf: Vec<u8> = Vec::new();
        let mut key_buf = String::new();
        self.for_each_key_dfs(bytes, 0, &mut enc_buf, &mut key_buf, &mut f);
    }

    fn for_each_key_dfs(
        &self,
        bytes: &[u8],
        u: usize,
        enc_buf: &mut Vec<u8>,
        key_buf: &mut String,
        f: &mut impl FnMut(&str, u32),
    ) {
        if self.term.get(bytes, u) {
            let key_id = self.term.rank1(bytes, u) as u32;
            key_buf.clear();
            self.codec.decode_syms_into(enc_buf, key_buf);
            f(key_buf, key_id);
        }
        let (first_edge, deg) = self.children_range(bytes, u);
        for i in 0..deg {
            let edge = first_edge + i;
            let saved_len = enc_buf.len();
            enc_buf.push(self.label_at(bytes, self.labels1_off, edge));
            let tn = self.edge_tail_node(bytes, edge);
            if tn != 0 {
                self.append_tail_bytes(bytes, tn, enc_buf);
            }
            self.for_each_key_dfs(bytes, edge + 1, enc_buf, key_buf, f);
            enc_buf.truncate(saved_len);
        }
    }

    fn dfs(
        &self,
        bytes: &[u8],
        u: usize,
        enc_buf: &mut Vec<u8>,
        limit: usize,
        out: &mut Vec<(String, u32)>,
    ) {
        if out.len() >= limit {
            return;
        }
        if self.term.get(bytes, u) {
            let key_id = self.term.rank1(bytes, u) as u32;
            out.push((self.codec.decode_syms(enc_buf), key_id));
            if out.len() >= limit {
                return;
            }
        }
        let (first_edge, deg) = self.children_range(bytes, u);
        for i in 0..deg {
            if out.len() >= limit {
                break;
            }
            let edge = first_edge + i;
            let saved_len = enc_buf.len();
            enc_buf.push(self.label_at(bytes, self.labels1_off, edge));
            let tn = self.edge_tail_node(bytes, edge);
            if tn != 0 {
                self.append_tail_bytes(bytes, tn, enc_buf);
            }
            self.dfs(bytes, edge + 1, enc_buf, limit, out);
            enc_buf.truncate(saved_len);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_trie_roundtrip_and_predictive_order() {
        let mut words = vec![
            "あ",
            "あい",
            "あいすくりーむ",
            "あいすこーひー",
            "あいう",
            "い",
            "いい",
            "いいてんき",
            "きょう",
            "きょうと",
            "です",
            "でしょう",
            "にほん",
            "にほんご",
            "ぬるまゆ",
            "ヴぁ",
            "CJKとうごう",
            "0123",
            "漢じ",
        ];
        words.sort();
        words.dedup();
        let (sec, bfs_order) = build(&words).unwrap();
        let trie = KeysTrie::parse(&sec, 0, sec.len()).unwrap();
        assert_eq!(trie.len(), words.len());
        assert_eq!(trie.codec.label_bits, 7);

        for (orig_i, &w) in words.iter().enumerate() {
            let kid = trie.get(&sec, w).expect(w);
            assert_eq!(bfs_order[kid as usize], orig_i, "{w}");
        }
        assert_eq!(trie.get(&sec, "ないよ"), None);
        assert_eq!(trie.get(&sec, "あいす"), None);

        let mut cache = Kana2Cache::default();
        cache.prepare(1);
        for input in [
            "あいすくりーむや",
            "いいてんきです",
            "ぬるまゆ",
            "きょうとは",
            "CJKとうごう漢字",
            "ぬ",
            "漢じテスト",
        ] {
            let mut plain = Vec::new();
            trie.for_each_prefix(&sec, input, |len, k| {
                plain.push((len, bfs_order[k as usize]))
            });
            for _ in 0..2 {
                let mut cached = Vec::new();
                trie.for_each_prefix_cached(&sec, input, &mut cache, |len, k| {
                    cached.push((len, bfs_order[k as usize]))
                });
                assert_eq!(cached, plain, "{input}");
            }
            let mut expected: Vec<(usize, usize)> = words
                .iter()
                .enumerate()
                .filter(|&(_, &w)| input.starts_with(w))
                .map(|(i, &w)| (w.len(), i))
                .collect();
            expected.sort_by_key(|&(len, _)| len);
            assert_eq!(plain, expected, "{input}");
        }

        let pred = trie.predictive_search(&sec, "あい", 10);
        let pred_words: Vec<&str> = pred.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(
            pred_words,
            vec!["あい", "あいう", "あいすくりーむ", "あいすこーひー"]
        );
        let pred_tail = trie.predictive_search(&sec, "ぬるま", 10);
        assert_eq!(pred_tail.len(), 1);
        assert_eq!(pred_tail[0].0, "ぬるまゆ");
    }

    #[test]
    fn keys_trie_two_byte_alphabet_roundtrip() {
        let mut words: Vec<String> = (0x4E00u32..0x4E00 + 300)
            .filter_map(char::from_u32)
            .map(|c| format!("あ{c}い"))
            .collect();
        words.sort();
        let refs: Vec<&str> = words.iter().map(String::as_str).collect();
        let (sec, bfs_order) = build(&refs).unwrap();
        let trie = KeysTrie::parse(&sec, 0, sec.len()).unwrap();
        assert_eq!(trie.codec.label_bits, 8);
        assert!(trie.codec.one_byte < 256);
        for (i, w) in words.iter().enumerate() {
            let k = trie.get(&sec, w).unwrap();
            assert_eq!(bfs_order[k as usize], i);
        }
        let pred = trie.predictive_search(&sec, "あ", 10);
        let got: Vec<&str> = pred.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(got, &refs[..10]);
    }

    #[test]
    fn for_each_key_matches_predictive_search() {
        let mut words = vec![
            "あ",
            "あい",
            "あいすくりーむ",
            "あいすこーひー",
            "あいう",
            "い",
            "いい",
            "いいてんき",
            "きょう",
            "きょうと",
            "です",
            "でしょう",
            "にほん",
            "にほんご",
            "ぬるまゆ",
            "ヴぁ",
            "CJKとうごう",
            "0123",
            "漢じ",
        ];
        words.sort();
        words.dedup();
        let (sec, _) = build(&words).unwrap();
        let trie = KeysTrie::parse(&sec, 0, sec.len()).unwrap();

        let expected = trie.predictive_search(&sec, "", usize::MAX);
        let mut got = Vec::new();
        trie.for_each_key(&sec, |key, key_id| got.push((key.to_string(), key_id)));
        assert_eq!(got, expected);
        assert_eq!(got.len(), words.len());
        assert!(
            got.windows(2)
                .all(|w| w[0].0.as_bytes() < w[1].0.as_bytes())
        );
    }

    #[test]
    fn for_each_predictive_matches_predictive_search_and_stops() {
        let mut words = vec![
            "あ",
            "あい",
            "あいすくりーむ",
            "あいすこーひー",
            "あいう",
            "い",
            "いい",
            "いいてんき",
            "きょう",
            "きょうと",
            "です",
            "でしょう",
            "にほん",
            "にほんご",
            "ぬるまゆ",
            "ヴぁ",
            "CJKとうごう",
            "0123",
            "漢じ",
        ];
        words.sort();
        words.dedup();
        let (sec, _) = build(&words).unwrap();
        let trie = KeysTrie::parse(&sec, 0, sec.len()).unwrap();

        for prefix in ["", "あ", "あい", "い", "きょ", "ぬるま", "CJK", "漢", "ん"] {
            for limit in [0usize, 1, 2, 5, 100, usize::MAX] {
                let expected = trie.predictive_search(&sec, prefix, limit);
                let mut got = Vec::new();
                trie.for_each_predictive(&sec, prefix, limit, |key, key_id| {
                    got.push((key.to_string(), key_id));
                    true
                });
                assert_eq!(got, expected, "prefix={prefix:?} limit={limit}");
            }
        }

        let expected = trie.predictive_search(&sec, "あ", 100);
        let mut stopped = Vec::new();
        trie.for_each_predictive(&sec, "あ", 100, |key, key_id| {
            stopped.push((key.to_string(), key_id));
            stopped.len() < 3
        });
        assert_eq!(stopped, expected[..3].to_vec());

        let mut called = 0usize;
        trie.for_each_predictive(&sec, "あ", 100, |_, _| {
            called += 1;
            false
        });
        assert_eq!(called, 1);
    }
}
