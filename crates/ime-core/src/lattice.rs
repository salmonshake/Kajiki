//! Word lattice over a kana reading.
//!
//! Positions are character indices into the reading. BOS/EOS are not stored as nodes:
//! a search runs over a [`Span`](crate::viterbi::Span) whose ends carry the context POS ids.

use ime_dict::{Dictionary, Kana2Cache};
use rayon::prelude::*;

use crate::user_dict::{ResolvedUserDict, UserPos};

const FAST_NODE_UNKNOWN: u32 = 1 << 31;
const FAST_NODE_NUMBER: u32 = (1 << 31) | (1 << 30);
const FAST_NODE_USER_TAG: u32 = (1 << 31) | (1 << 29);
const FAST_NODE_USER_MASK: u32 = 0xE000_0000;
const FAST_NODE_USER_IDX_MASK: u32 = 0x1FFF_FFFF;
/// High bit marking a node index that refers to a homophone in `FastLattice::homophones`
/// rather than a primary representative in `FastLattice::nodes`.
pub(crate) const HOMOPHONE_BIT: u32 = 1 << 31;

#[derive(Debug, Clone, Copy)]
struct HomophoneNode {
    primary_idx: u32,
    wcost: i32,
    source_tail: u32,
    next: u32,
}

/// Compact, zero-allocation lattice node used internally by [`Engine`](crate::Engine).
/// Surfaces are decoded lazily only for nodes that appear in output candidates.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FastNode {
    pub begin: u16,
    pub end: u16,
    pub lid: u16,
    pub rid: u16,
    pub wcost: i32,
    /// Bit 31 == 0: dictionary entry tail (bits 0..31).
    /// `FAST_NODE_UNKNOWN`: fallback unknown node (surface = reading slice).
    /// `FAST_NODE_NUMBER`: digit-run node (surface = reading slice).
    /// `FAST_NODE_USER_TAG | idx`: user dictionary node (surface in
    /// `FastLattice::user_surfaces[idx]`).
    pub source_tail: u32,
}

impl FastNode {
    #[inline]
    pub fn is_dictionary(self) -> bool {
        self.source_tail & (1 << 31) == 0
    }

    #[inline]
    pub fn is_number(self) -> bool {
        self.source_tail == FAST_NODE_NUMBER
    }

    #[inline]
    pub fn is_user_dict(self) -> bool {
        (self.source_tail & FAST_NODE_USER_MASK) == FAST_NODE_USER_TAG
    }

    #[inline]
    pub fn user_surface_idx(self) -> usize {
        (self.source_tail & FAST_NODE_USER_IDX_MASK) as usize
    }

    /// True if the node's surface is verbatim its reading slice (`KIND_READING` or `FAST_NODE_UNKNOWN`).
    #[inline]
    pub fn is_reading_surface(self) -> bool {
        self.source_tail == FAST_NODE_UNKNOWN || (self.source_tail >> 29) == 1
    }

    #[inline]
    pub fn dict_tail(self) -> u32 {
        self.source_tail
    }
}

/// Reusable, flat-array lattice with zero per-node heap allocations.
#[derive(Default)]
pub(crate) struct FastLattice {
    offsets: Vec<usize>,
    chars: Vec<char>,
    nodes: Vec<FastNode>,
    /// Surfaces of user dictionary nodes, indexed by `FastNode::user_surface_idx`.
    user_surfaces: Vec<String>,
    /// Parallel to `nodes`: index of first homophone in `homophones` sharing `(begin, end, lid, rid)`,
    /// or `u32::MAX` if none.
    homophone_head: Vec<u32>,
    /// Homophone nodes collapsed out of `nodes` so Viterbi forward DP only sees one representative
    /// per `(begin, end, lid, rid)`.
    homophones: Vec<HomophoneNode>,
    /// Compact 4-byte-per-pair_idx generation-stamped table: `(stamp: u16) << 16 | (local_rep: u16)`.
    /// At ~11K pairs this is ~45 KiB and stays L1D-resident.
    pair_table: Vec<u32>,
    /// Per-current-group `(tail_homophone_idx, chain_len)` indexed by `local_rep` (~10-30 entries).
    local_tail: Vec<(u32, u32)>,
    cur_pair_stamp: u16,
    begin_offsets: Vec<u32>,
    end_offsets: Vec<u32>,
    end_data: Vec<u32>,
    end_rids: Vec<u16>,
    end_counts: Vec<u32>,
    /// Contiguous runs `(end_pos, node_start, node_end)` recorded during `build` for fast CSR scatter.
    end_runs: Vec<(u16, u32, u32)>,
    /// Dictionary prefix groups `(begin, end, first_entry)` recorded during `build` so
    /// `whole_segment_lookup` avoids repeating FST traversals.
    prefix_groups: Vec<(u16, u16, u32)>,
    prefix_group_offsets: Vec<u32>,
    max_pos: usize,
}

impl FastLattice {
    #[inline]
    pub fn len(&self) -> usize {
        self.chars.len()
    }

    #[inline]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    #[inline]
    pub fn homophone_count(&self) -> usize {
        self.homophones.len()
    }

    #[inline]
    pub fn max_pos(&self) -> usize {
        self.max_pos
    }

    #[inline(always)]
    pub fn node(&self, index: u32) -> FastNode {
        if index & HOMOPHONE_BIT == 0 {
            self.nodes[index as usize]
        } else {
            let h = self.homophones[(index & !HOMOPHONE_BIT) as usize];
            let mut p = self.nodes[h.primary_idx as usize];
            p.wcost = h.wcost;
            p.source_tail = h.source_tail;
            p
        }
    }

    #[inline(always)]
    pub fn next_homophone(&self, index: u32) -> Option<(u32, i32)> {
        if index & HOMOPHONE_BIT == 0 {
            let head = self.homophone_head[index as usize];
            if head == u32::MAX {
                None
            } else {
                let h = self.homophones[head as usize];
                Some((
                    HOMOPHONE_BIT | head,
                    h.wcost - self.nodes[index as usize].wcost,
                ))
            }
        } else {
            let cur = self.homophones[(index & !HOMOPHONE_BIT) as usize];
            if cur.next == u32::MAX {
                None
            } else {
                let nxt = self.homophones[cur.next as usize];
                Some((HOMOPHONE_BIT | cur.next, nxt.wcost - cur.wcost))
            }
        }
    }

    #[inline]
    fn next_pair_stamp(&mut self, pair_count: usize) -> u16 {
        if self.pair_table.len() < pair_count {
            self.pair_table.resize(pair_count, 0);
        }
        // 15-bit stamp in bits 17..31 (bit 16 = is_num, bits 0..15 = local_rep).
        self.cur_pair_stamp = (self.cur_pair_stamp + 1) & 0x7FFF;
        if self.cur_pair_stamp == 0 {
            self.pair_table.fill(0);
            self.cur_pair_stamp = 1;
        }
        self.cur_pair_stamp
    }

    #[inline]
    fn push_homophone_ordered(
        &mut self,
        local_rep: usize,
        rep_idx: u32,
        wcost: i32,
        source_tail: u32,
        need_order_check: bool,
    ) {
        let (tail_idx, count) = self.local_tail[local_rep];
        if !need_order_check {
            let h_idx = self.homophones.len() as u32;
            self.homophones.push(HomophoneNode {
                primary_idx: rep_idx,
                wcost,
                source_tail,
                next: u32::MAX,
            });
            if tail_idx == u32::MAX {
                self.homophone_head[rep_idx as usize] = h_idx;
            } else {
                self.homophones[tail_idx as usize].next = h_idx;
            }
            self.local_tail[local_rep] = (h_idx, count + 1);
            return;
        }
        self.insert_homophone_sorted(local_rep, rep_idx, wcost, source_tail);
    }

    #[cold]
    #[inline(never)]
    fn insert_homophone_sorted(
        &mut self,
        local_rep: usize,
        rep_idx: u32,
        wcost: i32,
        source_tail: u32,
    ) {
        let rep = &mut self.nodes[rep_idx as usize];
        if wcost < rep.wcost {
            let old_wcost = rep.wcost;
            let old_tail = rep.source_tail;
            rep.wcost = wcost;
            rep.source_tail = source_tail;
            let old_head = self.homophone_head[rep_idx as usize];
            let h_idx = self.homophones.len() as u32;
            self.homophones.push(HomophoneNode {
                primary_idx: rep_idx,
                wcost: old_wcost,
                source_tail: old_tail,
                next: old_head,
            });
            self.homophone_head[rep_idx as usize] = h_idx;
            let (tail_idx, count) = self.local_tail[local_rep];
            self.local_tail[local_rep] = (
                if tail_idx == u32::MAX {
                    h_idx
                } else {
                    tail_idx
                },
                count + 1,
            );
            return;
        }
        let (tail_idx, count) = self.local_tail[local_rep];
        if tail_idx == u32::MAX || wcost >= self.homophones[tail_idx as usize].wcost {
            let h_idx = self.homophones.len() as u32;
            self.homophones.push(HomophoneNode {
                primary_idx: rep_idx,
                wcost,
                source_tail,
                next: u32::MAX,
            });
            if tail_idx == u32::MAX {
                self.homophone_head[rep_idx as usize] = h_idx;
            } else {
                self.homophones[tail_idx as usize].next = h_idx;
            }
            self.local_tail[local_rep] = (h_idx, count + 1);
            return;
        }
        // Insert into the sorted chain preserving relative order on equal wcost.
        let mut prev = u32::MAX;
        let mut cur = self.homophone_head[rep_idx as usize];
        while cur != u32::MAX && self.homophones[cur as usize].wcost <= wcost {
            prev = cur;
            cur = self.homophones[cur as usize].next;
        }
        let h_idx = self.homophones.len() as u32;
        self.homophones.push(HomophoneNode {
            primary_idx: rep_idx,
            wcost,
            source_tail,
            next: cur,
        });
        if prev == u32::MAX {
            self.homophone_head[rep_idx as usize] = h_idx;
        } else {
            self.homophones[prev as usize].next = h_idx;
        }
        self.local_tail[local_rep] = (if cur == u32::MAX { h_idx } else { tail_idx }, count + 1);
    }

    #[inline(always)]
    pub fn reading_slice<'a>(&self, reading: &'a str, begin: usize, end: usize) -> &'a str {
        let end = end.min(self.chars.len());
        let begin = begin.min(end);
        &reading[self.offsets[begin]..self.offsets[end]]
    }

    #[inline]
    pub fn begin_slice(&self, pos: usize) -> (u32, &[FastNode]) {
        let start = self.begin_offsets[pos];
        let end = self.begin_offsets[pos + 1];
        (start, &self.nodes[start as usize..end as usize])
    }

    #[inline]
    pub fn end_nodes_and_rids(&self, pos: usize) -> (&[u32], &[u16]) {
        let start = self.end_offsets[pos] as usize;
        let end = self.end_offsets[pos + 1] as usize;
        (&self.end_data[start..end], &self.end_rids[start..end])
    }

    #[inline]
    pub fn has_recorded_prefix_groups(&self) -> bool {
        !self.prefix_group_offsets.is_empty()
    }

    #[inline]
    pub fn lookup_recorded_group(&self, begin: usize, end: usize) -> Option<u32> {
        let start = *self.prefix_group_offsets.get(begin)? as usize;
        let stop = *self.prefix_group_offsets.get(begin + 1)? as usize;
        let target = end as u16;
        for &(_, e, first) in &self.prefix_groups[start..stop] {
            if e == target {
                return Some(first);
            }
            if e > target {
                break;
            }
        }
        None
    }

    #[inline]
    pub fn is_digit_at(&self, pos: usize) -> bool {
        self.chars.get(pos).is_some_and(char::is_ascii_digit)
    }

    #[inline]
    pub fn push_node_surface(
        &self,
        dict: &Dictionary,
        reading: &str,
        node: FastNode,
        out: &mut String,
    ) {
        if node.is_user_dict() {
            if let Some(s) = self.user_surfaces.get(node.user_surface_idx()) {
                out.push_str(s);
            }
            return;
        }
        let slice = self.reading_slice(reading, node.begin as usize, node.end as usize);
        if node.is_dictionary() {
            dict.push_entry_surface(slice, node.dict_tail(), out);
        } else {
            out.push_str(slice);
        }
    }

    /// Rebuilds the lattice in place (reusing internal buffers) sequentially.
    pub fn build(
        &mut self,
        dict: &Dictionary,
        reading: &str,
        opts: &LatticeOptions,
        kana2_cache: &mut Kana2Cache,
        max_homophones: usize,
    ) {
        self.build_with_user_dict(dict, reading, opts, kana2_cache, max_homophones, None);
    }

    /// Rebuilds the lattice in place (reusing internal buffers) sequentially,
    /// including any user dictionary words.
    pub(crate) fn build_with_user_dict(
        &mut self,
        dict: &Dictionary,
        reading: &str,
        opts: &LatticeOptions,
        kana2_cache: &mut Kana2Cache,
        max_homophones: usize,
        user_dict: Option<&ResolvedUserDict>,
    ) {
        self.user_surfaces.clear();
        self.chars.clear();
        self.offsets.clear();
        for (byte_idx, ch) in reading.char_indices() {
            self.offsets.push(byte_idx);
            self.chars.push(ch);
        }
        self.offsets.push(reading.len());
        let len = self.chars.len();

        self.nodes.clear();
        self.homophone_head.clear();
        self.homophones.clear();
        self.begin_offsets.clear();
        self.begin_offsets.reserve(len + 1);
        self.end_counts.clear();
        self.end_counts.resize(len + 1, 0);
        self.end_runs.clear();
        self.prefix_groups.clear();
        self.prefix_group_offsets.clear();
        self.prefix_group_offsets.reserve(len + 1);
        let (entries, posp_chunks) = dict.entries_and_posp();
        let pair_count = posp_chunks.len().max(1);
        self.max_pos = dict
            .pos_count()
            .max(dict.connection_size())
            .max(opts.unknown_id as usize + 1)
            .max(opts.number_id as usize + 1);

        let apply_penalties = opts.boundary_penalties && dict.has_penalties();
        let hom_cap = max_homophones.max(1) as u32;

        for begin in 0..len {
            self.begin_offsets.push(self.nodes.len() as u32);
            self.prefix_group_offsets
                .push(self.prefix_groups.len() as u32);
            let ch = self.chars[begin];

            if let Some(ud) = user_dict
                && !ud.is_empty()
                && ud.may_start_with(ch)
            {
                self.push_user_dict_nodes(dict, reading, begin, len, ud, apply_penalties);
            }

            if ch.is_ascii_digit() {
                if begin == 0 || !self.chars[begin - 1].is_ascii_digit() {
                    let mut run = 1;
                    while begin + run < len && self.chars[begin + run].is_ascii_digit() {
                        run += 1;
                    }
                    let end = begin + run;
                    let mut wcost = opts.number_cost;
                    if apply_penalties {
                        if begin == 0 {
                            wcost += dict.prefix_penalty(opts.number_id);
                        }
                        if end == len {
                            wcost += dict.suffix_penalty(opts.number_id);
                        }
                    }
                    let idx = self.nodes.len() as u32;
                    self.nodes.push(FastNode {
                        begin: begin as u16,
                        end: end as u16,
                        lid: opts.number_id,
                        rid: opts.number_id,
                        wcost,
                        source_tail: FAST_NODE_NUMBER,
                    });
                    self.homophone_head.push(u32::MAX);
                    self.end_counts[end] += 1;
                    self.end_runs.push((end as u16, idx, idx + 1));
                }
                continue;
            }

            let first_script = unknown_script(ch);
            let run_end = if first_script != 0 {
                let mut run = 1;
                while begin + run < len && unknown_script(self.chars[begin + run]) == first_script {
                    run += 1;
                }
                if run > 1 { begin + run } else { 0 }
            } else {
                0
            };

            let single_end = begin + 1;
            let mut has_single = false;
            let mut has_run = false;
            let add_prefix = apply_penalties && begin == 0;

            let rest = &reading[self.offsets[begin]..];
            let mut cur_end = begin;
            dict.for_each_prefix_group_cached(rest, kana2_cache, |byte_len, first| {
                let target_byte = self.offsets[begin] + byte_len;
                while self.offsets[cur_end] < target_byte {
                    cur_end += 1;
                }
                let end = cur_end;
                self.prefix_groups.push((begin as u16, end as u16, first));
                let key = &rest[..byte_len];
                let add_suffix = apply_penalties && end == len;
                let check_single = end == single_end;
                let check_run = end == run_end;
                let check_reading = check_single || check_run;
                let before = self.nodes.len();
                let p_stamp = self.next_pair_stamp(pair_count);
                let p_stamp_hi = u32::from(p_stamp) << 17;
                self.local_tail.clear();
                let start_idx = first as usize;
                if start_idx < entries.len() {
                    if !add_prefix && !add_suffix {
                        entries.for_each_in_group(start_idx, |pair_idx, cost, tail| {
                            if check_reading && ((tail >> 29) & 0x3) == 1 {
                                if check_single {
                                    has_single = true;
                                }
                                if check_run {
                                    has_run = true;
                                }
                            }
                            let pi = pair_idx as usize;
                            let raw_tail = tail & 0x7FFF_FFFF;
                            let packed = self.pair_table.get(pi).copied().unwrap_or(0);
                            if (packed & 0xFFFE_0000) == p_stamp_hi {
                                let local_rep = (packed & 0xFFFF) as usize;
                                let rep_idx = (before + local_rep) as u32;
                                let is_num = (packed & (1 << 16)) != 0;
                                if !is_num {
                                    let (tail_idx, count) = self.local_tail[local_rep];
                                    if count < hom_cap {
                                        let h_idx = self.homophones.len() as u32;
                                        self.homophones.push(HomophoneNode {
                                            primary_idx: rep_idx,
                                            wcost: i32::from(cost),
                                            source_tail: raw_tail,
                                            next: u32::MAX,
                                        });
                                        if tail_idx == u32::MAX {
                                            self.homophone_head[rep_idx as usize] = h_idx;
                                        } else {
                                            self.homophones[tail_idx as usize].next = h_idx;
                                        }
                                        self.local_tail[local_rep] = (h_idx, count + 1);
                                    }
                                } else {
                                    let penalty = if dict.entry_surface_has_ascii_digit(key, tail) {
                                        opts.arabic_entry_penalty
                                    } else {
                                        0
                                    };
                                    self.insert_homophone_sorted(
                                        local_rep,
                                        rep_idx,
                                        i32::from(cost) + penalty,
                                        raw_tail,
                                    );
                                }
                            } else {
                                let (lid, rid) = if let Some(p) = posp_chunks.get(pi) {
                                    (
                                        u16::from_le_bytes([p[0], p[1]]),
                                        u16::from_le_bytes([p[2], p[3]]),
                                    )
                                } else {
                                    (0, 0)
                                };
                                let is_num = lid == opts.number_id;
                                let penalty =
                                    if is_num && dict.entry_surface_has_ascii_digit(key, tail) {
                                        opts.arabic_entry_penalty
                                    } else {
                                        0
                                    };
                                let local_rep = self.nodes.len() - before;
                                self.nodes.push(FastNode {
                                    begin: begin as u16,
                                    end: end as u16,
                                    lid,
                                    rid,
                                    wcost: i32::from(cost) + penalty,
                                    source_tail: raw_tail,
                                });
                                self.homophone_head.push(u32::MAX);
                                self.local_tail.push((u32::MAX, 1));
                                if pi < self.pair_table.len() && local_rep <= u16::MAX as usize {
                                    self.pair_table[pi] =
                                        p_stamp_hi | (u32::from(is_num) << 16) | (local_rep as u32);
                                }
                            }
                        });
                    } else {
                        entries.for_each_in_group(start_idx, |pair_idx, cost, tail| {
                            if check_reading && ((tail >> 29) & 0x3) == 1 {
                                if check_single {
                                    has_single = true;
                                }
                                if check_run {
                                    has_run = true;
                                }
                            }
                            let pi = pair_idx as usize;
                            let raw_tail = tail & 0x7FFF_FFFF;
                            let packed = self.pair_table.get(pi).copied().unwrap_or(0);
                            if (packed & 0xFFFE_0000) == p_stamp_hi {
                                let local_rep = (packed & 0xFFFF) as usize;
                                let rep_idx = (before + local_rep) as u32;
                                let rep_node = self.nodes[rep_idx as usize];
                                let is_num = (packed & (1 << 16)) != 0;
                                let penalty =
                                    if is_num && dict.entry_surface_has_ascii_digit(key, tail) {
                                        opts.arabic_entry_penalty
                                    } else {
                                        0
                                    };
                                let mut bpen = 0;
                                if add_prefix {
                                    bpen += dict.prefix_penalty(rep_node.lid);
                                }
                                if add_suffix {
                                    bpen += dict.suffix_penalty(rep_node.rid);
                                }
                                let need_order = is_num;
                                if need_order || self.local_tail[local_rep].1 < hom_cap {
                                    let wcost = i32::from(cost) + penalty + bpen;
                                    self.push_homophone_ordered(
                                        local_rep, rep_idx, wcost, raw_tail, need_order,
                                    );
                                }
                            } else {
                                let (lid, rid) = if let Some(p) = posp_chunks.get(pi) {
                                    (
                                        u16::from_le_bytes([p[0], p[1]]),
                                        u16::from_le_bytes([p[2], p[3]]),
                                    )
                                } else {
                                    (0, 0)
                                };
                                let is_num = lid == opts.number_id;
                                let penalty =
                                    if is_num && dict.entry_surface_has_ascii_digit(key, tail) {
                                        opts.arabic_entry_penalty
                                    } else {
                                        0
                                    };
                                let mut bpen = 0;
                                if add_prefix {
                                    bpen += dict.prefix_penalty(lid);
                                }
                                if add_suffix {
                                    bpen += dict.suffix_penalty(rid);
                                }
                                let wcost = i32::from(cost) + penalty + bpen;
                                let local_rep = self.nodes.len() - before;
                                self.nodes.push(FastNode {
                                    begin: begin as u16,
                                    end: end as u16,
                                    lid,
                                    rid,
                                    wcost,
                                    source_tail: raw_tail,
                                });
                                self.homophone_head.push(u32::MAX);
                                self.local_tail.push((u32::MAX, 1));
                                if pi < self.pair_table.len() && local_rep <= u16::MAX as usize {
                                    self.pair_table[pi] =
                                        p_stamp_hi | (u32::from(is_num) << 16) | (local_rep as u32);
                                }
                            }
                        });
                    }
                }
                let after = self.nodes.len();
                if after > before {
                    self.end_counts[end] += (after - before) as u32;
                    self.end_runs
                        .push((end as u16, before as u32, after as u32));
                }
            });

            if run_end != 0 && !has_run {
                let mut wcost = opts.unknown_run_cost;
                if add_prefix {
                    wcost += dict.prefix_penalty(opts.unknown_id);
                }
                if apply_penalties && run_end == len {
                    wcost += dict.suffix_penalty(opts.unknown_id);
                }
                let idx = self.nodes.len() as u32;
                self.nodes.push(FastNode {
                    begin: begin as u16,
                    end: run_end as u16,
                    lid: opts.unknown_id,
                    rid: opts.unknown_id,
                    wcost,
                    source_tail: FAST_NODE_UNKNOWN,
                });
                self.homophone_head.push(u32::MAX);
                self.end_counts[run_end] += 1;
                self.end_runs.push((run_end as u16, idx, idx + 1));
            }

            if !has_single {
                let mut wcost = opts.unknown_cost;
                if add_prefix {
                    wcost += dict.prefix_penalty(opts.unknown_id);
                }
                if apply_penalties && single_end == len {
                    wcost += dict.suffix_penalty(opts.unknown_id);
                }
                let idx = self.nodes.len() as u32;
                self.nodes.push(FastNode {
                    begin: begin as u16,
                    end: single_end as u16,
                    lid: opts.unknown_id,
                    rid: opts.unknown_id,
                    wcost,
                    source_tail: FAST_NODE_UNKNOWN,
                });
                self.homophone_head.push(u32::MAX);
                self.end_counts[single_end] += 1;
                self.end_runs.push((single_end as u16, idx, idx + 1));
            }
        }
        self.begin_offsets.push(self.nodes.len() as u32);
        self.prefix_group_offsets
            .push(self.prefix_groups.len() as u32);
        self.finalize_end_csr_from_runs(len);
    }

    fn push_user_dict_nodes(
        &mut self,
        dict: &Dictionary,
        reading: &str,
        begin: usize,
        len: usize,
        ud: &ResolvedUserDict,
        apply_penalties: bool,
    ) {
        let rest = &reading[self.offsets[begin]..];
        ud.for_each_prefix(rest, |byte_len, entry| {
            let end = begin + rest[..byte_len].chars().count();
            if entry.pos == UserPos::Abbreviation && !(begin == 0 && end == len) {
                return;
            }
            let surf_idx = self.user_surfaces.len();
            if surf_idx > FAST_NODE_USER_IDX_MASK as usize {
                return;
            }
            let mut wcost = entry.cost;
            if apply_penalties {
                if begin == 0 {
                    wcost += dict.prefix_penalty(entry.lid);
                }
                if end == len {
                    wcost += dict.suffix_penalty(entry.rid);
                }
            }
            self.user_surfaces.push(entry.word.clone());
            let idx = self.nodes.len() as u32;
            self.nodes.push(FastNode {
                begin: begin as u16,
                end: end as u16,
                lid: entry.lid,
                rid: entry.rid,
                wcost,
                source_tail: FAST_NODE_USER_TAG | (surf_idx as u32),
            });
            self.homophone_head.push(u32::MAX);
            self.end_counts[end] += 1;
            self.end_runs.push((end as u16, idx, idx + 1));
        });
    }

    /// Builds a fresh `FastLattice` using the current rayon pool for start positions.
    pub fn build_parallel(dict: &Dictionary, reading: &str, opts: &LatticeOptions) -> Self {
        Self::build_parallel_with_user_dict(dict, reading, opts, None)
    }

    /// Builds a fresh `FastLattice` using the current rayon pool for start
    /// positions, including any user dictionary words.
    pub(crate) fn build_parallel_with_user_dict(
        dict: &Dictionary,
        reading: &str,
        opts: &LatticeOptions,
        user_dict: Option<&ResolvedUserDict>,
    ) -> Self {
        let mut chars = Vec::new();
        let mut offsets = Vec::new();
        for (byte_idx, ch) in reading.char_indices() {
            offsets.push(byte_idx);
            chars.push(ch);
        }
        offsets.push(reading.len());
        let len = chars.len();
        let apply_penalties = opts.boundary_penalties && dict.has_penalties();

        let per_pos: Vec<(Vec<FastNode>, Vec<String>)> = (0..len)
            .into_par_iter()
            .with_min_len(4)
            .map(|begin| {
                let mut out = Vec::new();
                let mut user_surfaces: Vec<String> = Vec::new();
                let ch = chars[begin];
                if let Some(ud) = user_dict
                    && !ud.is_empty()
                    && ud.may_start_with(ch)
                {
                    let rest = &reading[offsets[begin]..];
                    ud.for_each_prefix(rest, |byte_len, entry| {
                        let end = begin + rest[..byte_len].chars().count();
                        if entry.pos == UserPos::Abbreviation && !(begin == 0 && end == len) {
                            return;
                        }
                        let surf_idx = user_surfaces.len();
                        if surf_idx > FAST_NODE_USER_IDX_MASK as usize {
                            return;
                        }
                        let mut wcost = entry.cost;
                        if apply_penalties {
                            if begin == 0 {
                                wcost += dict.prefix_penalty(entry.lid);
                            }
                            if end == len {
                                wcost += dict.suffix_penalty(entry.rid);
                            }
                        }
                        user_surfaces.push(entry.word.clone());
                        out.push(FastNode {
                            begin: begin as u16,
                            end: end as u16,
                            lid: entry.lid,
                            rid: entry.rid,
                            wcost,
                            source_tail: FAST_NODE_USER_TAG | (surf_idx as u32),
                        });
                    });
                }
                if ch.is_ascii_digit() {
                    if begin == 0 || !chars[begin - 1].is_ascii_digit() {
                        let mut run = 1;
                        while begin + run < len && chars[begin + run].is_ascii_digit() {
                            run += 1;
                        }
                        let end = begin + run;
                        let mut wcost = opts.number_cost;
                        if apply_penalties {
                            if begin == 0 {
                                wcost += dict.prefix_penalty(opts.number_id);
                            }
                            if end == len {
                                wcost += dict.suffix_penalty(opts.number_id);
                            }
                        }
                        out.push(FastNode {
                            begin: begin as u16,
                            end: end as u16,
                            lid: opts.number_id,
                            rid: opts.number_id,
                            wcost,
                            source_tail: FAST_NODE_NUMBER,
                        });
                    }
                    return (out, user_surfaces);
                }

                let rest = &reading[offsets[begin]..];
                let mut cur_end = begin;
                dict.for_each_prefix_group(rest, |byte_len, first| {
                    let target_byte = offsets[begin] + byte_len;
                    while offsets[cur_end] < target_byte {
                        cur_end += 1;
                    }
                    let end = cur_end;
                    let key = &rest[..byte_len];
                    dict.for_each_group_entry(first, |entry| {
                        let penalty = if entry.lid == opts.number_id
                            && dict.entry_surface_has_ascii_digit(key, entry.tail)
                        {
                            opts.arabic_entry_penalty
                        } else {
                            0
                        };
                        let mut wcost = i32::from(entry.cost) + penalty;
                        if apply_penalties {
                            if begin == 0 {
                                wcost += dict.prefix_penalty(entry.lid);
                            }
                            if end == len {
                                wcost += dict.suffix_penalty(entry.rid);
                            }
                        }
                        out.push(FastNode {
                            begin: begin as u16,
                            end: end as u16,
                            lid: entry.lid,
                            rid: entry.rid,
                            wcost,
                            source_tail: entry.tail & 0x7FFF_FFFF,
                        });
                    });
                });

                let first_script = unknown_script(ch);
                if first_script != 0 {
                    let mut run = 1;
                    while begin + run < len && unknown_script(chars[begin + run]) == first_script {
                        run += 1;
                    }
                    if run > 1 {
                        let run_end = begin + run;
                        let exists = out
                            .iter()
                            .any(|n| n.end as usize == run_end && n.is_reading_surface());
                        if !exists {
                            let mut wcost = opts.unknown_run_cost;
                            if apply_penalties {
                                if begin == 0 {
                                    wcost += dict.prefix_penalty(opts.unknown_id);
                                }
                                if run_end == len {
                                    wcost += dict.suffix_penalty(opts.unknown_id);
                                }
                            }
                            out.push(FastNode {
                                begin: begin as u16,
                                end: run_end as u16,
                                lid: opts.unknown_id,
                                rid: opts.unknown_id,
                                wcost,
                                source_tail: FAST_NODE_UNKNOWN,
                            });
                        }
                    }
                }

                let single_end = begin + 1;
                let exists = out
                    .iter()
                    .any(|n| n.end as usize == single_end && n.is_reading_surface());
                if !exists {
                    let mut wcost = opts.unknown_cost;
                    if apply_penalties {
                        if begin == 0 {
                            wcost += dict.prefix_penalty(opts.unknown_id);
                        }
                        if single_end == len {
                            wcost += dict.suffix_penalty(opts.unknown_id);
                        }
                    }
                    out.push(FastNode {
                        begin: begin as u16,
                        end: single_end as u16,
                        lid: opts.unknown_id,
                        rid: opts.unknown_id,
                        wcost,
                        source_tail: FAST_NODE_UNKNOWN,
                    });
                }
                (out, user_surfaces)
            })
            .collect();

        let total_nodes: usize = per_pos.iter().map(|(nodes, _)| nodes.len()).sum();
        let total_user_surfaces: usize = per_pos.iter().map(|(_, surfaces)| surfaces.len()).sum();
        let mut nodes = Vec::with_capacity(total_nodes);
        let mut user_surfaces = Vec::with_capacity(total_user_surfaces);
        let mut begin_offsets = Vec::with_capacity(len + 1);
        let mut end_counts = vec![0u32; len + 1];
        for (mut pos_nodes, local_surfaces) in per_pos {
            begin_offsets.push(nodes.len() as u32);
            let base = user_surfaces.len() as u32;
            for n in &mut pos_nodes {
                if n.is_user_dict() {
                    let local = n.source_tail & FAST_NODE_USER_IDX_MASK;
                    n.source_tail = FAST_NODE_USER_TAG | (base + local);
                }
                end_counts[n.end as usize] += 1;
                nodes.push(*n);
            }
            user_surfaces.extend(local_surfaces);
        }
        begin_offsets.push(nodes.len() as u32);

        let max_pos = dict
            .pos_count()
            .max(dict.connection_size())
            .max(opts.unknown_id as usize + 1)
            .max(opts.number_id as usize + 1);
        let homophone_head = vec![u32::MAX; nodes.len()];
        let mut fl = FastLattice {
            offsets,
            chars,
            nodes,
            user_surfaces,
            homophone_head,
            homophones: Vec::new(),
            pair_table: Vec::new(),
            local_tail: Vec::new(),
            cur_pair_stamp: 0,
            begin_offsets,
            end_offsets: Vec::new(),
            end_data: Vec::new(),
            end_rids: Vec::new(),
            end_counts,
            end_runs: Vec::new(),
            prefix_groups: Vec::new(),
            prefix_group_offsets: Vec::new(),
            max_pos,
        };
        fl.finalize_end_csr(len);
        fl
    }

    fn finalize_end_csr_from_runs(&mut self, len: usize) {
        self.end_offsets.clear();
        self.end_offsets.reserve(len + 2);
        let mut acc = 0u32;
        for pos in 0..=len {
            self.end_offsets.push(acc);
            acc += self.end_counts[pos];
        }
        self.end_offsets.push(acc);
        if self.end_data.len() < acc as usize {
            self.end_data.resize(acc as usize, 0);
            self.end_rids.resize(acc as usize, 0);
        }
        self.end_counts.copy_from_slice(&self.end_offsets[..=len]);
        for &(end, start_idx, end_idx) in &self.end_runs {
            let e = end as usize;
            let p = self.end_counts[e] as usize;
            let count = (end_idx - start_idx) as usize;
            let dst_idx = &mut self.end_data[p..p + count];
            let dst_rid = &mut self.end_rids[p..p + count];
            let src_nodes = &self.nodes[start_idx as usize..end_idx as usize];
            for (offset, ((idx_slot, rid_slot), node)) in dst_idx
                .iter_mut()
                .zip(dst_rid.iter_mut())
                .zip(src_nodes.iter())
                .enumerate()
            {
                *idx_slot = start_idx + offset as u32;
                *rid_slot = node.rid;
            }
            self.end_counts[e] = (p + count) as u32;
        }
    }

    fn finalize_end_csr(&mut self, len: usize) {
        self.end_offsets.clear();
        self.end_offsets.reserve(len + 2);
        let mut acc = 0u32;
        for pos in 0..=len {
            self.end_offsets.push(acc);
            acc += self.end_counts[pos];
        }
        self.end_offsets.push(acc);
        if self.end_data.len() < acc as usize {
            self.end_data.resize(acc as usize, 0);
            self.end_rids.resize(acc as usize, 0);
        }
        self.end_counts.copy_from_slice(&self.end_offsets[..=len]);
        for (idx, n) in self.nodes.iter().enumerate() {
            let e = n.end as usize;
            let p = self.end_counts[e] as usize;
            self.end_data[p] = idx as u32;
            self.end_rids[p] = n.rid;
            self.end_counts[e] = (p + 1) as u32;
        }
    }
}

/// Per-conversion decoded-surface cache for lattice nodes so each node's surface
/// is decoded at most once across all N-best paths.
#[derive(Default)]
pub(crate) struct NodeSurfCache {
    arena: String,
    ranges: Vec<(u32, u32, u32)>,
    homophone_ranges: Vec<(u32, u32, u32)>,
    stamp: u32,
}

impl NodeSurfCache {
    pub fn reset(&mut self, node_count: usize, homophone_count: usize) {
        self.arena.clear();
        if self.ranges.len() < node_count {
            self.ranges.resize(node_count, (0, 0, 0));
        }
        if self.homophone_ranges.len() < homophone_count {
            self.homophone_ranges.resize(homophone_count, (0, 0, 0));
        }
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            self.ranges.fill((0, 0, 0));
            self.homophone_ranges.fill((0, 0, 0));
            self.stamp = 1;
        }
    }

    #[inline(always)]
    pub fn get_or_decode(
        &mut self,
        dict: &Dictionary,
        lattice: &FastLattice,
        reading: &str,
        node_idx: u32,
        node: FastNode,
    ) -> &str {
        let entry = if node_idx & HOMOPHONE_BIT == 0 {
            self.ranges[node_idx as usize]
        } else {
            self.homophone_ranges[(node_idx & !HOMOPHONE_BIT) as usize]
        };
        if entry.0 == self.stamp {
            return &self.arena[entry.1 as usize..entry.2 as usize];
        }
        self.decode_cold(dict, lattice, reading, node_idx, node)
    }

    #[cold]
    #[inline(never)]
    fn decode_cold(
        &mut self,
        dict: &Dictionary,
        lattice: &FastLattice,
        reading: &str,
        node_idx: u32,
        node: FastNode,
    ) -> &str {
        let start = self.arena.len() as u32;
        lattice.push_node_surface(dict, reading, node, &mut self.arena);
        let end = self.arena.len() as u32;
        if node_idx & HOMOPHONE_BIT == 0 {
            self.ranges[node_idx as usize] = (self.stamp, start, end);
        } else {
            self.homophone_ranges[(node_idx & !HOMOPHONE_BIT) as usize] = (self.stamp, start, end);
        }
        &self.arena[start as usize..end as usize]
    }
}

#[inline]
fn unknown_script(c: char) -> u8 {
    if crate::kana::is_katakana(c) {
        1
    } else if c.is_ascii_alphabetic() {
        2
    } else {
        0
    }
}

/// Where a lattice node came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeSource {
    /// Dictionary entry with its index.
    Dictionary(u32),
    /// Fallback node for a character the dictionary does not cover.
    Unknown,
    /// Run of ASCII digits.
    Number,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    /// First character position (inclusive).
    pub begin: usize,
    /// Last character position (exclusive).
    pub end: usize,
    pub lid: u16,
    pub rid: u16,
    /// Word cost.
    pub wcost: i32,
    pub surface: String,
    pub source: NodeSource,
}

#[derive(Debug, Clone)]
pub struct Lattice {
    reading: String,
    /// Byte offset of each character, plus the total length at the end.
    offsets: Vec<usize>,
    nodes: Vec<Node>,
    begin_nodes: Vec<Vec<u32>>,
    end_nodes: Vec<Vec<u32>>,
}

impl Lattice {
    /// Builds a lattice from prepared nodes (used by [`build_lattice`] and by tests).
    /// Nodes outside the reading are dropped.
    pub fn from_nodes(reading: &str, nodes: Vec<Node>) -> Self {
        let mut offsets: Vec<usize> = reading.char_indices().map(|(i, _)| i).collect();
        offsets.push(reading.len());
        let len = offsets.len() - 1;
        let nodes: Vec<Node> = nodes
            .into_iter()
            .filter(|n| n.begin < n.end && n.end <= len)
            .collect();
        let mut begin_nodes = vec![Vec::new(); len + 1];
        let mut end_nodes = vec![Vec::new(); len + 1];
        for (i, n) in nodes.iter().enumerate() {
            begin_nodes[n.begin].push(i as u32);
            end_nodes[n.end].push(i as u32);
        }
        Lattice {
            reading: reading.to_string(),
            offsets,
            nodes,
            begin_nodes,
            end_nodes,
        }
    }

    /// Number of characters in the reading.
    pub fn len(&self) -> usize {
        self.offsets.len() - 1
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn reading(&self) -> &str {
        &self.reading
    }

    /// Reading between two character positions.
    pub fn reading_slice(&self, begin: usize, end: usize) -> &str {
        let end = end.min(self.len());
        let begin = begin.min(end);
        &self.reading[self.offsets[begin]..self.offsets[end]]
    }

    pub fn node(&self, index: u32) -> &Node {
        &self.nodes[index as usize]
    }

    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    /// Nodes starting at character position `pos`.
    pub fn begin_nodes(&self, pos: usize) -> &[u32] {
        self.begin_nodes.get(pos).map_or(&[], Vec::as_slice)
    }

    /// Nodes ending at character position `pos`.
    pub fn end_nodes(&self, pos: usize) -> &[u32] {
        self.end_nodes.get(pos).map_or(&[], Vec::as_slice)
    }
}

/// Costs and POS ids for nodes the dictionary does not provide (values follow Mozc's
/// ImmutableConverter: unknown words are a last resort, typed digits are cheap).
#[derive(Debug, Clone, Copy)]
pub struct LatticeOptions {
    /// POS of unknown words (Mozc: 名詞,サ変接続).
    pub unknown_id: u16,
    /// POS of typed digits and Arabic-numeral entries (Mozc: 名詞,数,アラビア数字).
    pub number_id: u16,
    /// Cost of a one-character unknown node.
    pub unknown_cost: i32,
    /// Cost of a run of same-script katakana or ASCII letters.
    pub unknown_run_cost: i32,
    /// Cost of a run of ASCII digits.
    pub number_cost: i32,
    /// Added to Arabic-numeral dictionary entries (e.g. いち → 1) so a kana reading
    /// prefers kanji numerals; the Arabic form is still offered by the number rewriter.
    pub arabic_entry_penalty: i32,
    /// Add the dictionary's boundary.def penalties (Mozc's prefix penalty on nodes that
    /// begin the reading, suffix penalty on nodes that end it).
    pub boundary_penalties: bool,
}

impl LatticeOptions {
    /// Builds options with the given unknown / number POS ids and Mozc's default
    /// costs.
    pub(crate) fn with_pos_ids(unknown_id: u16, number_id: u16) -> Self {
        LatticeOptions {
            unknown_id,
            number_id,
            unknown_cost: i16::MAX as i32,
            unknown_run_cost: i16::MAX as i32 / 2,
            number_cost: 3_000,
            arabic_entry_penalty: 2_000,
            boundary_penalties: true,
        }
    }

    /// Picks POS ids from the dictionary's id.def names.
    pub fn for_dictionary(dict: &Dictionary) -> Self {
        let unknown_id = dict
            .find_pos("名詞,サ変接続")
            .or_else(|| dict.find_pos("名詞,一般"))
            .unwrap_or(0);
        let number_id = dict
            .find_pos("名詞,数,アラビア数字")
            .or_else(|| dict.find_pos("名詞,数"))
            .unwrap_or(unknown_id);
        Self::with_pos_ids(unknown_id, number_id)
    }
}

/// Learning adjustment for a (reading, surface) pair; negative values favour the word.
pub type CostAdjust<'a> = &'a (dyn Fn(&str, &str) -> i32 + Sync);

/// Builds the lattice. With `parallel`, start positions are looked up on the
/// current rayon pool; short readings are faster on one thread.
pub fn build_lattice(
    dict: &Dictionary,
    reading: &str,
    opts: &LatticeOptions,
    adjust: CostAdjust<'_>,
    parallel: bool,
) -> Lattice {
    let chars: Vec<char> = reading.chars().collect();
    let mut offsets: Vec<usize> = reading.char_indices().map(|(i, _)| i).collect();
    offsets.push(reading.len());
    let len = chars.len();

    let at = |begin| nodes_at(dict, reading, &chars, &offsets, begin, opts, adjust);
    let per_position: Vec<Vec<Node>> = if parallel {
        (0..len).into_par_iter().with_min_len(4).map(at).collect()
    } else {
        (0..len).map(at).collect()
    };

    let mut nodes: Vec<Node> = per_position.into_iter().flatten().collect();
    if opts.boundary_penalties && dict.has_penalties() {
        for node in &mut nodes {
            if node.begin == 0 {
                node.wcost += dict.prefix_penalty(node.lid);
            }
            if node.end == len {
                node.wcost += dict.suffix_penalty(node.rid);
            }
        }
    }
    Lattice::from_nodes(reading, nodes)
}

fn nodes_at(
    dict: &Dictionary,
    reading: &str,
    chars: &[char],
    offsets: &[usize],
    begin: usize,
    opts: &LatticeOptions,
    adjust: CostAdjust<'_>,
) -> Vec<Node> {
    let rest = &reading[offsets[begin]..];
    let mut out = Vec::new();

    // Digit runs become one number node, and only at the start of the run.
    if chars[begin].is_ascii_digit() {
        if begin == 0 || !chars[begin - 1].is_ascii_digit() {
            let run = chars[begin..]
                .iter()
                .take_while(|c| c.is_ascii_digit())
                .count();
            out.push(Node {
                begin,
                end: begin + run,
                lid: opts.number_id,
                rid: opts.number_id,
                wcost: opts.number_cost,
                surface: chars[begin..begin + run].iter().collect(),
                source: NodeSource::Number,
            });
        }
        return out;
    }

    for m in dict.common_prefix_search(rest) {
        let key = &rest[..m.len];
        let end = begin + key.chars().count();
        for t in dict.tokens(key, m.first, m.count) {
            let penalty =
                if t.lid == opts.number_id && t.surface.bytes().any(|b| b.is_ascii_digit()) {
                    opts.arabic_entry_penalty
                } else {
                    0
                };
            out.push(Node {
                begin,
                end,
                lid: t.lid,
                rid: t.rid,
                wcost: i32::from(t.cost) + penalty + adjust(key, &t.surface),
                surface: t.surface.to_string(),
                source: NodeSource::Dictionary(t.index),
            });
        }
    }

    // A run of katakana or ASCII letters may be one unknown word (Mozc does the same).
    let script = |c: char| {
        if crate::kana::is_katakana(c) {
            1
        } else if c.is_ascii_alphabetic() {
            2
        } else {
            0
        }
    };
    let first_script = script(chars[begin]);
    if first_script != 0 {
        let run = chars[begin..]
            .iter()
            .take_while(|&&c| script(c) == first_script)
            .count();
        if run > 1 {
            let surface: String = chars[begin..begin + run].iter().collect();
            if !out
                .iter()
                .any(|n| n.end == begin + run && n.surface == surface)
            {
                out.push(Node {
                    begin,
                    end: begin + run,
                    lid: opts.unknown_id,
                    rid: opts.unknown_id,
                    wcost: opts.unknown_run_cost,
                    surface,
                    source: NodeSource::Unknown,
                });
            }
        }
    }

    // Always offer the character itself so every position stays reachable.
    let c = chars[begin].to_string();
    if !out.iter().any(|n| n.end == begin + 1 && n.surface == c) {
        out.push(Node {
            begin,
            end: begin + 1,
            lid: opts.unknown_id,
            rid: opts.unknown_id,
            wcost: opts.unknown_cost + adjust(&c, &c),
            surface: c,
            source: NodeSource::Unknown,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::subset_dictionary;

    fn no_adjust(_: &str, _: &str) -> i32 {
        0
    }

    #[test]
    fn boundary_penalties_apply_at_both_ends() {
        let dict = subset_dictionary();
        let mut opts = LatticeOptions::for_dictionary(&dict);
        let cost = |l: &Lattice, begin: usize, surface: &str| {
            l.nodes()
                .iter()
                .find(|n| n.begin == begin && n.surface == surface)
                .map(|n| n.wcost)
        };
        // は(助詞) 1000 at the start gets PREFIX 助詞 3000; 葉(名詞,一般) 5000 at the
        // end gets SUFFIX 名詞,一般 300.
        let start = build_lattice(&dict, "はきょう", &opts, &no_adjust, false);
        assert_eq!(cost(&start, 0, "は"), Some(4000));
        let end = build_lattice(&dict, "きょうは", &opts, &no_adjust, false);
        assert_eq!(cost(&end, 3, "は"), Some(1000));
        assert_eq!(cost(&end, 3, "葉"), Some(5300));
        opts.boundary_penalties = false;
        let off = build_lattice(&dict, "はきょう", &opts, &no_adjust, false);
        assert_eq!(cost(&off, 0, "は"), Some(1000));
    }

    #[test]
    fn builds_dictionary_and_unknown_nodes() {
        let dict = subset_dictionary();
        let opts = LatticeOptions::for_dictionary(&dict);
        let lattice = build_lattice(&dict, "きょうは", &opts, &no_adjust, true);
        assert_eq!(lattice.len(), 4);
        let at0: Vec<&str> = lattice
            .begin_nodes(0)
            .iter()
            .map(|&i| lattice.node(i).surface.as_str())
            .collect();
        assert!(at0.contains(&"今日"));
        assert!(at0.contains(&"京"));
        assert!(at0.contains(&"き"), "unknown fallback for the first char");
        // Every position has at least one node, so the lattice is connected.
        for pos in 0..lattice.len() {
            assert!(!lattice.begin_nodes(pos).is_empty(), "position {pos}");
        }
        let ha: Vec<&Node> = lattice
            .begin_nodes(3)
            .iter()
            .map(|&i| lattice.node(i))
            .collect();
        assert!(
            ha.iter()
                .any(|n| n.surface == "は" && n.source != NodeSource::Unknown)
        );
        assert!(
            !ha.iter()
                .any(|n| n.surface == "は" && n.source == NodeSource::Unknown),
            "no duplicate unknown node when the dictionary has the same surface"
        );
    }

    #[test]
    fn digit_runs_become_one_number_node() {
        let dict = subset_dictionary();
        let opts = LatticeOptions::for_dictionary(&dict);
        let lattice = build_lattice(&dict, "123えん", &opts, &no_adjust, true);
        let numbers: Vec<&Node> = lattice
            .nodes()
            .iter()
            .filter(|n| n.source == NodeSource::Number)
            .collect();
        assert_eq!(numbers.len(), 1);
        assert_eq!((numbers[0].begin, numbers[0].end), (0, 3));
        assert_eq!(numbers[0].surface, "123");
        assert_eq!(
            numbers[0].lid, 4,
            "test id.def has no アラビア数字, so 名詞,数 is used"
        );
        assert!(lattice.begin_nodes(1).is_empty());
    }

    #[test]
    fn adjustment_changes_word_cost() {
        let dict = subset_dictionary();
        let opts = LatticeOptions::for_dictionary(&dict);
        let adjust = |r: &str, s: &str| {
            if r == "きょう" && s == "京" {
                -3000
            } else {
                0
            }
        };
        let lattice = build_lattice(&dict, "きょう", &opts, &adjust, false);
        let kyo = lattice
            .nodes()
            .iter()
            .find(|n| n.surface == "京")
            .expect("京");
        assert_eq!(kyo.wcost, 2500);
    }

    #[test]
    fn katakana_run_is_one_unknown_node() {
        let dict = subset_dictionary();
        let opts = LatticeOptions::for_dictionary(&dict);
        let lattice = build_lattice(&dict, "テスト", &opts, &no_adjust, false);
        assert!(
            lattice
                .nodes()
                .iter()
                .any(|n| n.surface == "テスト" && (n.begin, n.end) == (0, 3))
        );
    }

    #[test]
    fn reading_slice_uses_char_positions() {
        let lattice = Lattice::from_nodes("きょうは", Vec::new());
        assert_eq!(lattice.reading_slice(1, 3), "ょう");
        assert_eq!(lattice.reading_slice(3, 9), "は");
    }
}
