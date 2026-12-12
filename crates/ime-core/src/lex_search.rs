//! Pass-2 pruned context-aware Viterbi and exact backward A* N-best search.
//!
//! Pass 1 (`ViterbiScratch`) produces forward costs and a pruned backward cost for
//! every lattice node. This module re-runs a small Viterbi DP over only the pruned
//! nodes, folding in coarse lexical-stem bigram costs (`LEXB`), adverb skipping, and
//! user-history protection, then enumerates the N-best paths with an exact backward
//! A* over the resulting state graph.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use ime_dict::lex::{
    LEX_TAG_ADV, LEX_TAG_IGNORE, lex_pair_hash, lex_pair_hash_from_prefix, lex_stem,
    lex_stem_prefix_hash,
};
use ime_dict::{Dictionary, Kana2Cache};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::connector::Connector;
use crate::history::UserHistory;
use crate::lattice::{FastLattice, FastNode, LatticeOptions, NodeSurfCache};
use crate::viterbi::{ConnCost, FastConn, Span, ViterbiScratch, INF};

/// Extra cost margin (on top of the Pass-1 best total) for keeping a node in the
/// Pass-2 subgraph.
pub(crate) const PRUNE_MARGIN: i32 = 3200;
/// Maximum number of homophones kept per `(end, lid, rid)` group in the subgraph.
pub(crate) const MAX_PRUNED_HOMOPHONES: usize = 12;
/// Maximum number of DP states kept per position before beam pruning.
pub(crate) const MAX_STATES_PER_POS: usize = 24;
/// Safety cap on the number of backward A* pops.
const MAX_LEX_POPS: usize = 10_000;

// History-protection flags on `PrunedNode`.
const HIST_SELF: u8 = 1 << 0;
const HIST_SPAN: u8 = 1 << 1;
// Protection/suppression bits carried by `LexState::state_hist`.
const PREV_PROTECTED: u8 = 1 << 0;
const PREV_SUPPRESSED: u8 = 1 << 1;
const NON_ADV_PROTECTED: u8 = 1 << 2;
const NON_ADV_SUPPRESSED: u8 = 1 << 3;

/// Engine id for the train workspace's `Kana2Cache` (a single fixed id suffices:
/// the workspace is used with one dictionary at a time).
const TRAIN_ENGINE_ID: u64 = 0;

#[inline]
fn sat_add(a: i32, b: i32) -> i32 {
    if a >= INF || b >= INF {
        INF
    } else {
        a.saturating_add(b).min(INF)
    }
}

/// Lookup of a precomputed `lex_pair_hash` value to an i32 cost delta.
pub trait LexScorer {
    fn score_hash(&self, hash: u64) -> i32;
}

impl LexScorer for Dictionary {
    #[inline]
    fn score_hash(&self, hash: u64) -> i32 {
        self.lex_bigram_cost_by_hash(hash)
    }
}

/// One pruned lattice node of the Pass-2 subgraph.
#[derive(Debug, Clone, Copy)]
struct PrunedNode {
    lattice_idx: u32,
    begin: u16,
    end: u16,
    lid: u16,
    rid: u16,
    wcost: i32,
    bwd_after: i32,
    lex_tag: u8,
    stem_id: u16,
    history_flags: u8,
}

/// A sentence-local interned stem. `stem_id == 0` means "no stem (BOS)"; ids `1..`
/// index `local_stems[id - 1]`.
#[derive(Debug, Clone, Copy)]
struct LocalStem {
    tag: u8,
    start: u32,
    len: u32,
    prefix_hash: u64,
}

#[derive(Debug, Clone, Copy)]
struct LexState {
    rid: u16,
    prev_stem: u16,
    prev_non_adv: u16,
    state_hist: u8,
    fwd_cost: i32,
    beam_score: i32,
    edge_head: u32,
}

#[derive(Debug, Clone, Copy)]
struct LexEdge {
    prev_state: u32,
    lattice_idx: u32,
    edge_cost: i32,
    next_edge: u32,
}

#[derive(Debug, Clone, Copy)]
struct LexAStarState {
    state: u32,
    lattice_idx: u32,
    g: i32,
    next: u32,
}

#[inline]
fn pack_state_key(rid: u16, prev_stem: u16, prev_non_adv: u16, state_hist: u8) -> u64 {
    (u64::from(rid) << 40)
        | (u64::from(prev_stem) << 24)
        | (u64::from(prev_non_adv) << 8)
        | u64::from(state_hist)
}

#[inline]
fn apply_hist_guard(
    raw: i32,
    src_prot: bool,
    src_supp: bool,
    dst_prot: bool,
    dst_supp: bool,
) -> i32 {
    if src_supp || dst_supp {
        raw.max(0) // no bonus for a non-learned competitor
    } else if src_prot || dst_prot {
        raw.min(0) // no penalty on a learned word
    } else {
        raw
    }
}

/// Reusable Pass-2 workspace (thread-local in the inference engine, owned by
/// `LexTrainWorkspace` in the trainer).
#[derive(Default)]
pub(crate) struct LexSearchScratch {
    pnodes: Vec<PrunedNode>,
    pnode_offsets: Vec<u32>,
    stem_arena: String,
    local_stems: Vec<LocalStem>,
    stem_buckets: FxHashMap<u64, Vec<u16>>,
    lex_pair_cache: FxHashMap<u32, i32>,
    states: Vec<LexState>,
    pos_states: Vec<Vec<u32>>,
    state_maps: Vec<FxHashMap<u64, u32>>,
    edges: Vec<LexEdge>,
    astar_states: Vec<LexAStarState>,
    heap: BinaryHeap<Reverse<(i32, u32)>>,
    pops: usize,
    // Scratch buffers reused across positions.
    tmp_states: Vec<u32>,
    tmp_cands: Vec<(usize, u32, i32, FastNode)>,
    tmp_group_map: FxHashMap<u64, usize>,
    tmp_group_keys: Vec<u64>,
    tmp_ends: Vec<u16>,
}

impl LexSearchScratch {
    fn clear(&mut self, span: Span) {
        self.pnodes.clear();
        self.pnode_offsets.clear();
        self.stem_arena.clear();
        self.local_stems.clear();
        self.stem_buckets.clear();
        self.lex_pair_cache.clear();
        self.states.clear();
        self.edges.clear();
        self.astar_states.clear();
        self.heap = BinaryHeap::new();
        self.pops = 0;
        self.tmp_states.clear();
        self.tmp_cands.clear();
        self.tmp_group_map.clear();
        self.tmp_group_keys.clear();
        self.tmp_ends.clear();

        let n = span.end + 1;
        if self.pnode_offsets.len() < n {
            self.pnode_offsets.resize(n, 0);
        }
        if self.pos_states.len() < n {
            self.pos_states.resize(n, Vec::new());
        }
        for v in &mut self.pos_states[..n] {
            v.clear();
        }
        if self.state_maps.len() < n {
            self.state_maps.resize(n, FxHashMap::default());
        }
        for m in &mut self.state_maps[..n] {
            m.clear();
        }
    }

    /// Interns `(tag, stem)` into `local_stems`, returning its unique `u16` id
    /// (or `0` when the arena is full).
    fn intern_stem(&mut self, tag: u8, stem: &str) -> u16 {
        if self.local_stems.len() >= u16::MAX as usize {
            return 0;
        }
        let prefix_hash = lex_stem_prefix_hash(tag, stem);
        if let Some(bucket) = self.stem_buckets.get(&prefix_hash) {
            for &id in bucket {
                let s = self.local_stems[(id - 1) as usize];
                if s.tag == tag
                    && &self.stem_arena[s.start as usize..(s.start + s.len) as usize] == stem
                {
                    return id;
                }
            }
        }
        let start = self.stem_arena.len() as u32;
        self.stem_arena.push_str(stem);
        let id = (self.local_stems.len() + 1) as u16;
        self.local_stems.push(LocalStem {
            tag,
            start,
            len: stem.len() as u32,
            prefix_hash,
        });
        self.stem_buckets.entry(prefix_hash).or_default().push(id);
        id
    }

    #[inline]
    fn lookup_pair<S: LexScorer>(&mut self, id1: u16, id2: u16, scorer: &S) -> i32 {
        let key = (u32::from(id1) << 16) | u32::from(id2);
        if let Some(&c) = self.lex_pair_cache.get(&key) {
            return c;
        }
        let s1 = self.local_stems[(id1 - 1) as usize];
        let s2 = self.local_stems[(id2 - 1) as usize];
        let s2_str = &self.stem_arena[s2.start as usize..(s2.start + s2.len) as usize];
        let hash = lex_pair_hash_from_prefix(s1.prefix_hash, s2.tag, s2_str);
        let c = scorer.score_hash(hash);
        self.lex_pair_cache.insert(key, c);
        c
    }

    #[allow(clippy::too_many_arguments)]
    fn push_pruned_node(
        &mut self,
        dict: &Dictionary,
        lattice: &FastLattice,
        reading: &str,
        node_idx: u32,
        node: FastNode,
        bwd_after: i32,
        lex_tags: &[u8],
        surf_cache: &mut NodeSurfCache,
    ) {
        let lex_tag = lex_tags.get(node.lid as usize).copied().unwrap_or(LEX_TAG_IGNORE);
        let mut stem_id = 0u16;
        if lex_tag != LEX_TAG_IGNORE {
            let surf = surf_cache.get_or_decode(dict, lattice, reading, node_idx, node);
            let stem = lex_stem(lex_tag, surf);
            stem_id = self.intern_stem(lex_tag, stem);
        }
        self.pnodes.push(PrunedNode {
            lattice_idx: node_idx,
            begin: node.begin,
            end: node.end,
            lid: node.lid,
            rid: node.rid,
            wcost: node.wcost,
            bwd_after,
            lex_tag,
            stem_id,
            history_flags: 0,
        });
    }

    /// Sets `HIST_SELF` / `HIST_SPAN` on the pruned nodes appended for one begin
    /// position (all sharing `begin == pos`).
    fn apply_history_flags(
        &mut self,
        dict: &Dictionary,
        lattice: &FastLattice,
        reading: &str,
        start: usize,
        history: &UserHistory,
        surf_cache: &mut NodeSurfCache,
    ) {
        for i in start..self.pnodes.len() {
            let pn = self.pnodes[i];
            let node = lattice.node(pn.lattice_idx);
            let r_slice = lattice.reading_slice(reading, pn.begin as usize, pn.end as usize);
            let hit = if node.is_reading_surface() {
                history.get(r_slice, r_slice).is_some()
            } else {
                let surf = surf_cache.get_or_decode(dict, lattice, reading, pn.lattice_idx, node);
                history.get(r_slice, surf).is_some()
            };
            if hit {
                self.pnodes[i].history_flags |= HIST_SELF;
            }
        }
        self.tmp_ends.clear();
        for i in start..self.pnodes.len() {
            if self.pnodes[i].history_flags & HIST_SELF != 0 {
                let e = self.pnodes[i].end;
                if !self.tmp_ends.contains(&e) {
                    self.tmp_ends.push(e);
                }
            }
        }
        if self.tmp_ends.is_empty() {
            return;
        }
        for i in start..self.pnodes.len() {
            if self.tmp_ends.contains(&self.pnodes[i].end) {
                self.pnodes[i].history_flags |= HIST_SPAN;
            }
        }
    }

    /// Builds the pruned subgraph and forward DP, initializing the backward A*.
    /// Returns `false` when Pass 2 cannot improve on Pass 1 (fewer than two
    /// content words, or no reachable path).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run<C: ConnCost, S: LexScorer>(
        &mut self,
        dict: &Dictionary,
        lattice: &FastLattice,
        reading: &str,
        span: Span,
        viterbi: &ViterbiScratch,
        best_p1_cost: i32,
        conn: &mut C,
        lex_tags: &[u8],
        history: &UserHistory,
        surf_cache: &mut NodeSurfCache,
        scorer: &S,
    ) -> bool {
        self.clear(span);
        let threshold = sat_add(best_p1_cost, PRUNE_MARGIN);
        let has_history = !history.is_empty();

        // ---- Step 1: prune + extract content words ----
        for pos in span.begin..span.end {
            self.pnode_offsets[pos] = self.pnodes.len() as u32;
            let start = self.pnodes.len();
            let (b_start, slice) = lattice.begin_slice(pos);

            if lattice.homophone_count() > 0 {
                // Sequential build: representative nodes + their homophone chains.
                for (off, u) in slice.iter().enumerate() {
                    let u_idx = b_start + off as u32;
                    if u.end as usize > span.end {
                        continue;
                    }
                    let fwd = viterbi.fwd_cost(u_idx);
                    let bwd = viterbi.bwd_after_cost(u_idx);
                    let min_path = sat_add(fwd, bwd);
                    if min_path > threshold {
                        continue;
                    }
                    self.push_pruned_node(
                        dict, lattice, reading, u_idx, *u, bwd, lex_tags, surf_cache,
                    );
                    let mut idx = u_idx;
                    let mut cum_delta = 0i32;
                    let mut count = 1usize;
                    while count < MAX_PRUNED_HOMOPHONES {
                        match lattice.next_homophone(idx) {
                            Some((next, delta)) => {
                                cum_delta = cum_delta.saturating_add(delta);
                                if sat_add(min_path, cum_delta) > threshold {
                                    break;
                                }
                                let hnode = lattice.node(next);
                                self.push_pruned_node(
                                    dict, lattice, reading, next, hnode, bwd, lex_tags, surf_cache,
                                );
                                count += 1;
                                idx = next;
                            }
                            None => break,
                        }
                    }
                }
            } else {
                // Parallel build: all nodes are flat; group by `(end, lid, rid)` and
                // keep the same set/order as the sequential collapse (wcost ascending,
                // stable, capped at `MAX_PRUNED_HOMOPHONES`).
                self.tmp_cands.clear();
                self.tmp_group_map.clear();
                self.tmp_group_keys.clear();
                for (off, u) in slice.iter().enumerate() {
                    let u_idx = b_start + off as u32;
                    if u.end as usize > span.end {
                        continue;
                    }
                    let fwd = viterbi.fwd_cost(u_idx);
                    let bwd = viterbi.bwd_after_cost(u_idx);
                    if sat_add(fwd, bwd) > threshold {
                        continue;
                    }
                    let key = (u64::from(u.end) << 32) | (u64::from(u.lid) << 16) | u64::from(u.rid);
                    let g = if let Some(&g) = self.tmp_group_map.get(&key) {
                        g
                    } else {
                        let g = self.tmp_group_keys.len();
                        self.tmp_group_map.insert(key, g);
                        self.tmp_group_keys.push(key);
                        g
                    };
                    self.tmp_cands.push((g, u_idx, bwd, *u));
                }
                self.tmp_cands.sort_by_key(|&(g, _, _, n)| (g, n.wcost));
                let cands = std::mem::take(&mut self.tmp_cands);
                let mut cur_group = usize::MAX;
                let mut count = 0usize;
                for &(g, u_idx, bwd, node) in &cands {
                    if g != cur_group {
                        cur_group = g;
                        count = 0;
                    }
                    if count >= MAX_PRUNED_HOMOPHONES {
                        continue;
                    }
                    count += 1;
                    self.push_pruned_node(
                        dict, lattice, reading, u_idx, node, bwd, lex_tags, surf_cache,
                    );
                }
                self.tmp_cands = cands;
            }

            if has_history {
                self.apply_history_flags(dict, lattice, reading, start, history, surf_cache);
            }
        }
        self.pnode_offsets[span.end] = self.pnodes.len() as u32;

        // Early exit: a content-word 2-gram needs at least two distinct content
        // spans; otherwise defer to Pass 1.
        {
            let mut spans: FxHashSet<u32> = FxHashSet::default();
            for pn in &self.pnodes {
                if pn.lex_tag != LEX_TAG_IGNORE {
                    spans.insert((u32::from(pn.begin) << 16) | u32::from(pn.end));
                }
            }
            if spans.len() < 2 {
                return false;
            }
        }

        // ---- Step 2: forward DP over the pruned subgraph ----
        self.states.push(LexState {
            rid: span.left_rid,
            prev_stem: 0,
            prev_non_adv: 0,
            state_hist: 0,
            fwd_cost: 0,
            beam_score: best_p1_cost,
            edge_head: u32::MAX,
        });
        self.pos_states[span.begin].push(0);

        for pos in span.begin..span.end {
            {
                let st_list = &mut self.pos_states[pos];
                if st_list.is_empty() {
                    continue;
                }
                if st_list.len() > MAX_STATES_PER_POS {
                    let states = &self.states;
                    st_list.sort_by(|&a, &b| {
                        let sa = states[a as usize];
                        let sb = states[b as usize];
                        (
                            sa.beam_score,
                            sa.fwd_cost,
                            sa.rid,
                            sa.prev_stem,
                            sa.prev_non_adv,
                            sa.state_hist,
                        )
                            .cmp(&(
                                sb.beam_score,
                                sb.fwd_cost,
                                sb.rid,
                                sb.prev_stem,
                                sb.prev_non_adv,
                                sb.state_hist,
                            ))
                    });
                    st_list.truncate(MAX_STATES_PER_POS);
                }
            }

            let p_start = self.pnode_offsets[pos] as usize;
            let p_end = self.pnode_offsets[pos + 1] as usize;
            if p_start == p_end {
                continue;
            }
            self.tmp_states.clear();
            self.tmp_states.extend_from_slice(&self.pos_states[pos]);
            let st_list = std::mem::take(&mut self.tmp_states);

            for v_idx in p_start..p_end {
                let v = self.pnodes[v_idx];
                let v_prot = (v.history_flags & HIST_SELF) != 0;
                let v_supp = (v.history_flags & HIST_SPAN) != 0 && !v_prot;
                let v_is_adv = v.lex_tag == LEX_TAG_ADV;

                for &st_idx in &st_list {
                    let st = self.states[st_idx as usize];

                    let c_conn = conn.cost(st.rid, v.lid);
                    if c_conn >= INF {
                        continue;
                    }

                    let (next_prev, next_non_adv, next_hist, lex_delta) =
                        if v.lex_tag == LEX_TAG_IGNORE {
                            (st.prev_stem, st.prev_non_adv, st.state_hist, 0)
                        } else {
                            let d1 = if st.prev_stem != 0 {
                                apply_hist_guard(
                                    self.lookup_pair(st.prev_stem, v.stem_id, scorer),
                                    st.state_hist & PREV_PROTECTED != 0,
                                    st.state_hist & PREV_SUPPRESSED != 0,
                                    v_prot,
                                    v_supp,
                                )
                            } else {
                                0
                            };
                            let prev_is_adv = st.prev_stem != 0
                                && self.local_stems[(st.prev_stem - 1) as usize].tag == LEX_TAG_ADV;
                            let d2 = if prev_is_adv && st.prev_non_adv != 0 {
                                apply_hist_guard(
                                    self.lookup_pair(st.prev_non_adv, v.stem_id, scorer),
                                    st.state_hist & NON_ADV_PROTECTED != 0,
                                    st.state_hist & NON_ADV_SUPPRESSED != 0,
                                    v_prot,
                                    v_supp,
                                )
                            } else {
                                0
                            };
                            let lex_delta = d1.saturating_add(d2);
                            let v_self_bits = if v_prot {
                                PREV_PROTECTED
                            } else if v_supp {
                                PREV_SUPPRESSED
                            } else {
                                0
                            };
                            let (np, nna, nh) = if v_is_adv {
                                let next_prev = v.stem_id;
                                let next_non_adv =
                                    if prev_is_adv { st.prev_non_adv } else { st.prev_stem };
                                let non_adv_bits = if prev_is_adv {
                                    st.state_hist & (NON_ADV_PROTECTED | NON_ADV_SUPPRESSED)
                                } else {
                                    (st.state_hist & (PREV_PROTECTED | PREV_SUPPRESSED)) << 2
                                };
                                (next_prev, next_non_adv, v_self_bits | non_adv_bits)
                            } else {
                                (v.stem_id, 0, v_self_bits)
                            };
                            (np, nna, nh, lex_delta)
                        };

                    let edge_cost = c_conn
                        .saturating_add(v.wcost)
                        .saturating_add(lex_delta)
                        .min(INF);
                    let cand_fwd = st.fwd_cost.saturating_add(edge_cost).min(INF);

                    let end_pos = v.end as usize;
                    let key = pack_state_key(v.rid, next_prev, next_non_adv, next_hist);
                    let beam = sat_add(cand_fwd, v.bwd_after);

                    if let Some(&tgt_idx) = self.state_maps[end_pos].get(&key) {
                        let old_head = self.states[tgt_idx as usize].edge_head;
                        let edge_idx = self.edges.len() as u32;
                        self.edges.push(LexEdge {
                            prev_state: st_idx,
                            lattice_idx: v.lattice_idx,
                            edge_cost,
                            next_edge: old_head,
                        });
                        let tgt = &mut self.states[tgt_idx as usize];
                        tgt.edge_head = edge_idx;
                        if cand_fwd < tgt.fwd_cost {
                            tgt.fwd_cost = cand_fwd;
                            tgt.beam_score = beam;
                        }
                    } else {
                        let tgt_idx = self.states.len() as u32;
                        let edge_idx = self.edges.len() as u32;
                        self.edges.push(LexEdge {
                            prev_state: st_idx,
                            lattice_idx: v.lattice_idx,
                            edge_cost,
                            next_edge: u32::MAX,
                        });
                        self.states.push(LexState {
                            rid: v.rid,
                            prev_stem: next_prev,
                            prev_non_adv: next_non_adv,
                            state_hist: next_hist,
                            fwd_cost: cand_fwd,
                            beam_score: beam,
                            edge_head: edge_idx,
                        });
                        self.state_maps[end_pos].insert(key, tgt_idx);
                        self.pos_states[end_pos].push(tgt_idx);
                    }
                }
            }
            self.tmp_states = st_list;
        }

        // ---- Step 3: initialize backward A* ----
        for &s_idx in &self.pos_states[span.end] {
            let s = self.states[s_idx as usize];
            let c_end = conn.cost(s.rid, span.right_lid);
            if c_end >= INF {
                continue;
            }
            let prio = sat_add(s.fwd_cost, c_end);
            if prio >= INF {
                continue;
            }
            let ast_idx = self.astar_states.len() as u32;
            self.astar_states.push(LexAStarState {
                state: s_idx,
                lattice_idx: u32::MAX,
                g: c_end,
                next: u32::MAX,
            });
            self.heap.push(Reverse((prio, ast_idx)));
        }

        !self.heap.is_empty()
    }

    /// Pops the next cheapest path (ascending total cost, then ascending
    /// insertion order for determinism) into `out_nodes`.
    pub(crate) fn next_path_into(&mut self, out_nodes: &mut Vec<u32>) -> Option<i32> {
        loop {
            let Reverse((prio, ast_idx)) = self.heap.pop()?;
            self.pops += 1;
            if self.pops > MAX_LEX_POPS {
                return None;
            }
            let ast = self.astar_states[ast_idx as usize];
            if ast.state == 0 {
                out_nodes.clear();
                let mut cur = ast_idx;
                while cur != u32::MAX {
                    let st = self.astar_states[cur as usize];
                    if st.lattice_idx != u32::MAX {
                        out_nodes.push(st.lattice_idx);
                    }
                    cur = st.next;
                }
                return Some(prio);
            }
            let edge_head = self.states[ast.state as usize].edge_head;
            let mut e = edge_head;
            while e != u32::MAX {
                let edge = self.edges[e as usize];
                let g2 = ast.g.saturating_add(edge.edge_cost).min(INF);
                let prev_fwd = self.states[edge.prev_state as usize].fwd_cost;
                let prio2 = prev_fwd.saturating_add(g2).min(INF);
                if prio2 < INF {
                    let new_idx = self.astar_states.len() as u32;
                    self.astar_states.push(LexAStarState {
                        state: edge.prev_state,
                        lattice_idx: edge.lattice_idx,
                        g: g2,
                        next: ast_idx,
                    });
                    self.heap.push(Reverse((prio2, new_idx)));
                }
                e = edge.next_edge;
            }
        }
    }
}

/// A content word of a path, with its Pass-2 protection status.
#[derive(Debug, Clone, Default)]
pub(crate) struct StemCtx {
    pub tag: u8,
    pub stem: String,
    pub protected: bool,
    pub suppressed: bool,
}

/// Lexical context around one bunsetsu (segment) of the best path.
///
/// Wired into `engine.rs` by the next task; `node_start`/`node_end` are read there.
#[derive(Debug, Clone, Default)]
#[allow(dead_code)]
pub(crate) struct SegmentLexContext {
    /// Slice range of this segment's nodes inside `best_nodes`.
    pub node_start: usize,
    pub node_end: usize,
    pub left_count: u8,
    /// `[prev_non_adv, prev]`, or `[prev]` only.
    pub left: [Option<StemCtx>; 2],
    pub right_count: u8,
    /// `[next, next_non_adv]`, or `[next]` only.
    pub right: [Option<StemCtx>; 2],
}

/// Extracts per-segment lexical context (up to two content words on each side)
/// for the multi-segment reranker.
///
/// Wired into `engine.rs` by the next task; kept `pub(crate)` and marked
/// `#[allow(dead_code)]` until then.
#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn extract_segment_contexts(
    dict: &Dictionary,
    lattice: &FastLattice,
    reading: &str,
    best_nodes: &[u32],
    spans: &[Span],
    lex_tags: &[u8],
    history: &UserHistory,
    surf_cache: &mut NodeSurfCache,
) -> Vec<SegmentLexContext> {
    let has_history = !history.is_empty();

    // Collect the content words of the best path, tagged with their node ordinal.
    struct Cw {
        node_ord: usize,
        tag: u8,
        stem: String,
        protected: bool,
        suppressed: bool,
    }
    let mut words: Vec<Cw> = Vec::new();
    for (ord, &idx) in best_nodes.iter().enumerate() {
        let node = lattice.node(idx);
        let tag = lex_tags.get(node.lid as usize).copied().unwrap_or(LEX_TAG_IGNORE);
        if tag == LEX_TAG_IGNORE {
            continue;
        }
        let surf = surf_cache.get_or_decode(dict, lattice, reading, idx, node);
        let stem = lex_stem(tag, surf).to_string();
        let mut protected = false;
        let mut suppressed = false;
        if has_history {
            let r_slice = lattice.reading_slice(reading, node.begin as usize, node.end as usize);
            protected = history.get(r_slice, surf).is_some();
            if !protected {
                suppressed = span_has_history(
                    dict,
                    lattice,
                    reading,
                    node.begin as usize,
                    node.end as usize,
                    history,
                    surf_cache,
                );
            }
        }
        words.push(Cw {
            node_ord: ord,
            tag,
            stem,
            protected,
            suppressed,
        });
    }

    let mut out = Vec::with_capacity(spans.len());
    let mut node_idx = 0usize;
    for &span in spans {
        let node_start = node_idx;
        while node_idx < best_nodes.len()
            && (lattice.node(best_nodes[node_idx]).begin as usize) < span.end
        {
            node_idx += 1;
        }
        let node_end = node_idx;

        // Left: last content words with `node_ord < node_start`.
        let mut left = [None, None];
        let mut left_count = 0u8;
        {
            let before: Vec<&Cw> = words.iter().filter(|w| w.node_ord < node_start).collect();
            let to_ctx = |w: &Cw| StemCtx {
                tag: w.tag,
                stem: w.stem.clone(),
                protected: w.protected,
                suppressed: w.suppressed,
            };
            if let Some(&prev) = before.last() {
                if prev.tag == LEX_TAG_ADV {
                    // Skip back over consecutive adverbs to the previous non-adverb.
                    let pna = before[..before.len() - 1]
                        .iter()
                        .rev()
                        .find(|w| w.tag != LEX_TAG_ADV)
                        .copied();
                    if let Some(pna) = pna {
                        left[0] = Some(to_ctx(pna));
                        left[1] = Some(to_ctx(prev));
                        left_count = 2;
                    } else {
                        left[0] = Some(to_ctx(prev));
                        left_count = 1;
                    }
                } else {
                    left[0] = Some(to_ctx(prev));
                    left_count = 1;
                }
            }
        }

        // Right: first content words with `node_ord >= node_end`.
        let mut right = [None, None];
        let mut right_count = 0u8;
        {
            let after: Vec<&Cw> = words.iter().filter(|w| w.node_ord >= node_end).collect();
            let to_ctx = |w: &Cw| StemCtx {
                tag: w.tag,
                stem: w.stem.clone(),
                protected: w.protected,
                suppressed: w.suppressed,
            };
            if let Some(&next) = after.first() {
                right[0] = Some(to_ctx(next));
                right_count = 1;
                if next.tag == LEX_TAG_ADV {
                    // Skip forward over consecutive adverbs to the next non-adverb.
                    let nna = after[1..]
                        .iter()
                        .find(|w| w.tag != LEX_TAG_ADV)
                        .copied();
                    if let Some(nna) = nna {
                        right[1] = Some(to_ctx(nna));
                        right_count = 2;
                    }
                }
            }
        }

        out.push(SegmentLexContext {
            node_start,
            node_end,
            left_count,
            left,
            right_count,
            right,
        });
    }
    out
}

/// Returns `true` when some lattice node sharing `(begin, end)` is in `history`.
#[allow(dead_code)]
fn span_has_history(
    dict: &Dictionary,
    lattice: &FastLattice,
    reading: &str,
    begin: usize,
    end: usize,
    history: &UserHistory,
    surf_cache: &mut NodeSurfCache,
) -> bool {
    if history.is_empty() {
        return false;
    }
    let (start, slice) = lattice.begin_slice(begin);
    for (off, u) in slice.iter().enumerate() {
        if u.end as usize != end {
            continue;
        }
        let u_idx = start + off as u32;
        let mut idx = u_idx;
        let mut node = *u;
        loop {
            let r_slice = lattice.reading_slice(reading, begin, end);
            let hit = if node.is_reading_surface() {
                history.get(r_slice, r_slice).is_some()
            } else {
                let surf = surf_cache.get_or_decode(dict, lattice, reading, idx, node);
                history.get(r_slice, surf).is_some()
            };
            if hit {
                return true;
            }
            match lattice.next_homophone(idx) {
                Some((next, _)) => {
                    idx = next;
                    node = lattice.node(next);
                }
                None => break,
            }
        }
    }
    false
}

/// Scores a candidate segment (`seg_nodes`) against its left/right lexical context
/// using exactly the Pass-2 2-gram + adverb-skip + history-protection rules.
///
/// Wired into `engine.rs` by the next task.
#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn segment_lex_bonus(
    dict: &Dictionary,
    lattice: &FastLattice,
    reading: &str,
    seg_nodes: &[u32],
    ctx: &SegmentLexContext,
    lex_tags: &[u8],
    history: &UserHistory,
    surf_cache: &mut NodeSurfCache,
) -> i32 {
    struct Entry {
        tag: u8,
        stem: String,
        protected: bool,
        suppressed: bool,
        /// 0 = left, 1 = segment, 2 = right.
        region: u8,
    }

    let mut entries: Vec<Entry> = Vec::new();
    // Left context, in order ([prev_non_adv?, prev?]).
    if ctx.left_count == 2
        && let Some(ref s) = ctx.left[0]
    {
        entries.push(Entry {
            tag: s.tag,
            stem: s.stem.clone(),
            protected: s.protected,
            suppressed: s.suppressed,
            region: 0,
        });
    }
    if let Some(ref s) = ctx.left[if ctx.left_count == 2 { 1 } else { 0 }] {
        entries.push(Entry {
            tag: s.tag,
            stem: s.stem.clone(),
            protected: s.protected,
            suppressed: s.suppressed,
            region: 0,
        });
    }

    // Segment content words, in order.
    for &idx in seg_nodes {
        let node = lattice.node(idx);
        let tag = lex_tags.get(node.lid as usize).copied().unwrap_or(LEX_TAG_IGNORE);
        if tag == LEX_TAG_IGNORE {
            continue;
        }
        let surf = surf_cache.get_or_decode(dict, lattice, reading, idx, node);
        let stem = lex_stem(tag, surf).to_string();
        let mut protected = false;
        let mut suppressed = false;
        if !history.is_empty() {
            let r_slice = lattice.reading_slice(reading, node.begin as usize, node.end as usize);
            protected = history.get(r_slice, surf).is_some();
            if !protected {
                suppressed = span_has_history(
                    dict,
                    lattice,
                    reading,
                    node.begin as usize,
                    node.end as usize,
                    history,
                    surf_cache,
                );
            }
        }
        entries.push(Entry {
            tag,
            stem,
            protected,
            suppressed,
            region: 1,
        });
    }

    // Right context, in order ([next, next_non_adv]).
    if ctx.right_count >= 1
        && let Some(ref s) = ctx.right[0]
    {
        entries.push(Entry {
            tag: s.tag,
            stem: s.stem.clone(),
            protected: s.protected,
            suppressed: s.suppressed,
            region: 2,
        });
    }
    if ctx.right_count == 2
        && let Some(ref s) = ctx.right[1]
    {
        entries.push(Entry {
            tag: s.tag,
            stem: s.stem.clone(),
            protected: s.protected,
            suppressed: s.suppressed,
            region: 2,
        });
    }

    // Run the Pass-2 pair rules over the concatenated sequence, keeping only the
    // pairs that touch the segment (or skip over a segment-internal adverb).
    let mut total = 0i32;
    let mut prev: Option<&Entry> = None;
    let mut prev_non_adv: Option<&Entry> = None;
    for cur in &entries {
        if let Some(p) = prev {
            let d1 = apply_hist_guard(
                dict.lex_bigram_cost_by_hash(lex_pair_hash(p.tag, &p.stem, cur.tag, &cur.stem)),
                p.protected,
                p.suppressed,
                cur.protected,
                cur.suppressed,
            );
            if p.region == 1 || cur.region == 1 {
                total = total.saturating_add(d1);
            }
            if p.tag == LEX_TAG_ADV
                && let Some(pna) = prev_non_adv
            {
                let d2 = apply_hist_guard(
                    dict.lex_bigram_cost_by_hash(lex_pair_hash(
                        pna.tag,
                        &pna.stem,
                        cur.tag,
                        &cur.stem,
                    )),
                    pna.protected,
                    pna.suppressed,
                    cur.protected,
                    cur.suppressed,
                );
                if pna.region == 1 || cur.region == 1 || p.region == 1 {
                    total = total.saturating_add(d2);
                }
            }
        }
        if prev.is_none_or(|p| p.tag != LEX_TAG_ADV) {
            prev_non_adv = prev;
        }
        prev = Some(cur);
    }
    total
}

/// A decoded lattice node of an N-best path (public API for the trainer).
#[derive(Debug, Clone, Copy)]
pub struct DecodedNode {
    pub begin: usize,
    pub end: usize,
    pub lid: u16,
    pub rid: u16,
    pub wcost: i32,
    /// Byte range into `LexTrainWorkspace::surface_of`.
    pub surf_off: u32,
    pub surf_len: u32,
}

/// Standalone decoder used by the lexical-bigram trainer: it runs the exact same
/// lattice build + Pass-1 + Pass-2 pipeline as the inference engine, with an empty
/// user history.
#[derive(Default)]
pub struct LexTrainWorkspace {
    lattice: FastLattice,
    kana2_cache: Kana2Cache,
    viterbi: ViterbiScratch,
    lex: LexSearchScratch,
    surf_cache: NodeSurfCache,
    surf_buf: String,
}

impl LexTrainWorkspace {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn surface_of(&self, node: &DecodedNode) -> &str {
        let start = node.surf_off as usize;
        let end = (node.surf_off + node.surf_len) as usize;
        &self.surf_buf[start..end]
    }

    /// Runs the full decoder with a caller-supplied `LexScorer` and writes the best
    /// path (and its total cost, base + lex) into `out`.
    #[allow(clippy::too_many_arguments)]
    pub fn best_path_with_scorer<S: LexScorer>(
        &mut self,
        dict: &Dictionary,
        connector: &Connector,
        lattice_opts: &LatticeOptions,
        lex_tags: &[u8],
        reading: &str,
        scorer: &S,
        out: &mut Vec<DecodedNode>,
    ) -> Option<i32> {
        out.clear();
        self.surf_buf.clear();

        let empty_history = UserHistory::default();
        self.kana2_cache.prepare(TRAIN_ENGINE_ID);
        self.lattice.build(
            dict,
            reading,
            lattice_opts,
            &empty_history,
            &mut self.kana2_cache,
            usize::MAX,
        );
        let len = self.lattice.len();
        if len == 0 {
            return None;
        }
        self.surf_cache
            .reset(self.lattice.node_count(), self.lattice.homophone_count());

        let mut conn = FastConn::new(dict, connector);
        let whole = Span {
            begin: 0,
            end: len,
            left_rid: 0,
            right_lid: 0,
        };

        self.viterbi.compute_forward(&self.lattice, whole, &mut conn);
        let best_p1 =
            self.viterbi
                .compute_backward_pruned(&self.lattice, whole, &mut conn, PRUNE_MARGIN)?;

        let mut nodes: Vec<u32> = Vec::new();
        let mut total_cost: Option<i32> = None;
        if len >= 4 {
            let ok = self.lex.run(
                dict,
                &self.lattice,
                reading,
                whole,
                &self.viterbi,
                best_p1,
                &mut conn,
                lex_tags,
                &empty_history,
                &mut self.surf_cache,
                scorer,
            );
            if ok {
                total_cost = self.lex.next_path_into(&mut nodes);
            }
        }
        if total_cost.is_none() {
            self.viterbi.init_astar(&self.lattice, whole, &mut conn);
            total_cost =
                self.viterbi
                    .next_path_into(&self.lattice, whole, &mut conn, &mut nodes);
        }
        let total_cost = total_cost?;

        for &idx in &nodes {
            let node = self.lattice.node(idx);
            let surf_off = self.surf_buf.len() as u32;
            let surf = self
                .surf_cache
                .get_or_decode(dict, &self.lattice, reading, idx, node);
            self.surf_buf.push_str(surf);
            let surf_len = self.surf_buf.len() as u32 - surf_off;
            out.push(DecodedNode {
                begin: node.begin as usize,
                end: node.end as usize,
                lid: node.lid,
                rid: node.rid,
                wcost: node.wcost,
                surf_off,
                surf_len,
            });
        }
        Some(total_cost)
    }

    /// Forced alignment of `gold_surface` over the lattice built by the most recent
    /// [`Self::best_path_with_scorer`] call, minimizing the base cost
    /// (`wcost + conn`, no lex bigrams). Writes the aligned nodes to `out`.
    pub fn forced_align(
        &mut self,
        dict: &Dictionary,
        connector: &Connector,
        reading: &str,
        gold_surface: &str,
        out: &mut Vec<DecodedNode>,
    ) -> Option<i32> {
        out.clear();
        self.surf_buf.clear();
        let len = self.lattice.len();
        if len == 0 {
            return None;
        }

        #[derive(Clone, Copy)]
        struct AlignState {
            cost: i32,
            prev_node: u32,
            prev_surf_off: u32,
            prev_rid: u16,
        }

        let mut conn = FastConn::new(dict, connector);
        let mut align: Vec<FxHashMap<(u32, u16), AlignState>> =
            (0..=len).map(|_| FxHashMap::default()).collect();
        align[0].insert(
            (0, 0),
            AlignState {
                cost: 0,
                prev_node: u32::MAX,
                prev_surf_off: 0,
                prev_rid: 0,
            },
        );

        let gold_bytes = gold_surface.as_bytes();
        let gold_len = gold_bytes.len() as u32;

        for pos in 0..len {
            let cur: Vec<((u32, u16), AlignState)> =
                align[pos].iter().map(|(k, v)| (*k, *v)).collect();
            if cur.is_empty() {
                continue;
            }
            let (b_start, slice) = self.lattice.begin_slice(pos);
            for (off, node0) in slice.iter().enumerate() {
                let mut idx = b_start + off as u32;
                let mut node = *node0;
                loop {
                    let surf =
                        self.surf_cache
                            .get_or_decode(dict, &self.lattice, reading, idx, node);
                    let sbytes = surf.as_bytes();
                    let slen = sbytes.len() as u32;
                    for &((surf_off, prev_rid), st) in &cur {
                        let end_off = surf_off + slen;
                        if end_off > gold_len {
                            continue;
                        }
                        if &gold_bytes[surf_off as usize..end_off as usize] != sbytes {
                            continue;
                        }
                        let c_conn = conn.cost(prev_rid, node.lid);
                        if c_conn >= INF {
                            continue;
                        }
                        let new_cost = st
                            .cost
                            .saturating_add(c_conn)
                            .saturating_add(node.wcost)
                            .min(INF);
                        let entry = align[node.end as usize]
                            .entry((end_off, node.rid))
                            .or_insert(AlignState {
                                cost: INF,
                                prev_node: u32::MAX,
                                prev_surf_off: 0,
                                prev_rid: 0,
                            });
                        if new_cost < entry.cost {
                            entry.cost = new_cost;
                            entry.prev_node = idx;
                            entry.prev_surf_off = surf_off;
                            entry.prev_rid = prev_rid;
                        }
                    }
                    match self.lattice.next_homophone(idx) {
                        Some((next, _)) => {
                            idx = next;
                            node = self.lattice.node(next);
                        }
                        None => break,
                    }
                }
            }
        }

        let mut best: Option<(i32, u32, u32, u16)> = None;
        for (&(surf_off, rid), st) in &align[len] {
            if surf_off != gold_len {
                continue;
            }
            let c_end = conn.cost(rid, 0);
            if c_end >= INF {
                continue;
            }
            let total = sat_add(st.cost, c_end);
            if best.is_none_or(|(b, _, _, _)| total < b) {
                best = Some((total, st.prev_node, st.prev_surf_off, st.prev_rid));
            }
        }
        let (base_cost, mut node_cur, mut surf_cur, mut rid_cur) = best?;

        let mut rev_nodes: Vec<u32> = Vec::new();
        while node_cur != u32::MAX {
            rev_nodes.push(node_cur);
            let node = self.lattice.node(node_cur);
            let st = align[node.begin as usize]
                .get(&(surf_cur, rid_cur))
                .copied()?;
            node_cur = st.prev_node;
            surf_cur = st.prev_surf_off;
            rid_cur = st.prev_rid;
        }

        for &idx in rev_nodes.iter().rev() {
            let node = self.lattice.node(idx);
            let surf_off = self.surf_buf.len() as u32;
            let surf = self
                .surf_cache
                .get_or_decode(dict, &self.lattice, reading, idx, node);
            self.surf_buf.push_str(surf);
            let surf_len = self.surf_buf.len() as u32 - surf_off;
            out.push(DecodedNode {
                begin: node.begin as usize,
                end: node.end as usize,
                lid: node.lid,
                rid: node.rid,
                wcost: node.wcost,
                surf_off,
                surf_len,
            });
        }
        Some(base_cost)
    }

    /// Lex bigram total (2-gram + adverb skip, no history protection) over a
    /// decoded path, matching Pass 2 exactly for an empty history.
    pub fn path_lex_bonus<S: LexScorer>(&self, nodes: &[DecodedNode], lex_tags: &[u8], scorer: &S) -> i32 {
        let mut total = 0i32;
        let mut prev: Option<(u8, &str)> = None;
        let mut prev_non_adv: Option<(u8, &str)> = None;
        for node in nodes {
            let tag = lex_tags.get(node.lid as usize).copied().unwrap_or(LEX_TAG_IGNORE);
            if tag == LEX_TAG_IGNORE {
                continue;
            }
            let stem = lex_stem(tag, self.surface_of(node));
            if let Some((ptag, pstem)) = prev {
                total = total.saturating_add(scorer.score_hash(lex_pair_hash(
                    ptag, pstem, tag, stem,
                )));
                if ptag == LEX_TAG_ADV
                    && let Some((natag, nastem)) = prev_non_adv
                {
                    total = total.saturating_add(scorer.score_hash(lex_pair_hash(
                        natag, nastem, tag, stem,
                    )));
                }
            }
            if prev.is_none_or(|(pt, _)| pt != LEX_TAG_ADV) {
                prev_non_adv = prev;
            }
            prev = Some((tag, stem));
        }
        total
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_dict::lex::{LEX_TAG_NOUN, LEX_TAG_VERB, lex_pos_tag};
    use ime_dict::{ConnectionMatrix, DictionaryBuilder, RawEntry};

    type PathDesc = Vec<(usize, usize, u16, u16, String)>;

    fn e(reading: &str, lid: u16, rid: u16, cost: i32, surface: &str) -> RawEntry {
        RawEntry {
            reading: reading.to_string(),
            lid,
            rid,
            cost: cost as i16,
            surface: surface.to_string(),
        }
    }

    fn pos_names() -> Vec<String> {
        vec![
            "BOS/EOS,*,*,*,*,*,*".to_string(),
            "名詞,一般,*,*,*,*,*".to_string(),
            "副詞,一般,*,*,*,*,*".to_string(),
            "動詞,自立,*,*,五段・カ行促音便,基本形,*".to_string(),
            "助詞,格助詞,一般,*,*,*,*".to_string(),
        ]
    }

    fn make_dict(entries: Vec<RawEntry>, lex: Vec<(u64, i32)>) -> Dictionary {
        let mut b = DictionaryBuilder::new();
        b.add_entries(entries);
        b.set_connection(ConnectionMatrix {
            size: 5,
            costs: vec![0; 25],
        });
        b.set_pos_names(pos_names());
        b.set_lex_bigrams(lex, 16);
        Dictionary::from_bytes(b.build().expect("build test dict")).expect("load test dict")
    }

    fn lex_tags_for(dict: &Dictionary) -> Vec<u8> {
        let mut tags = vec![LEX_TAG_IGNORE; dict.pos_count()];
        dict.for_each_pos_name(|id, name| {
            tags[id as usize] = lex_pos_tag(dict.pos_class(id), name);
        });
        tags
    }

    fn opts(dict: &Dictionary) -> LatticeOptions {
        let mut o = LatticeOptions::for_dictionary(dict);
        o.boundary_penalties = false;
        o
    }

    fn build_lattice(
        dict: &Dictionary,
        reading: &str,
        history: &UserHistory,
        parallel: bool,
    ) -> FastLattice {
        let o = opts(dict);
        if parallel {
            FastLattice::build_parallel(dict, reading, &o, history)
        } else {
            let mut lattice = FastLattice::default();
            let mut kana = Kana2Cache::default();
            kana.prepare(0);
            lattice.build(dict, reading, &o, history, &mut kana, usize::MAX);
            lattice
        }
    }

    /// Runs Pass 1 and returns the best total cost.
    fn pass1(
        lattice: &FastLattice,
        whole: Span,
        viterbi: &mut ViterbiScratch,
        conn: &mut FastConn<'_>,
    ) -> i32 {
        viterbi.compute_forward(lattice, whole, conn);
        viterbi
            .compute_backward_pruned(lattice, whole, conn, PRUNE_MARGIN)
            .expect("reachable")
    }

    /// Runs Pass 2 over a prepared Pass 1 and returns all paths in pop order.
    #[allow(clippy::too_many_arguments)]
    fn pass2_all(
        dict: &Dictionary,
        lattice: &FastLattice,
        reading: &str,
        whole: Span,
        viterbi: &ViterbiScratch,
        best_p1: i32,
        conn: &mut FastConn<'_>,
        lex_tags: &[u8],
        history: &UserHistory,
        surf_cache: &mut NodeSurfCache,
    ) -> Vec<(Vec<u32>, i32)> {
        let mut lex = LexSearchScratch::default();
        assert!(
            lex.run(
                dict,
                lattice,
                reading,
                whole,
                viterbi,
                best_p1,
                conn,
                lex_tags,
                history,
                surf_cache,
                dict,
            ),
            "pass2 run"
        );
        let mut out = Vec::new();
        let mut nodes = Vec::new();
        while let Some(cost) = lex.next_path_into(&mut nodes) {
            out.push((nodes.clone(), cost));
        }
        out
    }

    /// Brute-force enumeration of every path through the Pass-2 pruned node set,
    /// with the exact base + lex cost.
    #[allow(clippy::too_many_arguments)]
    fn brute_paths(
        dict: &Dictionary,
        lattice: &FastLattice,
        reading: &str,
        whole: Span,
        viterbi: &ViterbiScratch,
        best_p1: i32,
        conn: &mut FastConn<'_>,
        lex_tags: &[u8],
    ) -> Vec<(Vec<u32>, i32)> {
        let threshold = sat_add(best_p1, PRUNE_MARGIN);
        let mut by_begin: Vec<Vec<(u32, FastNode, i32)>> = vec![Vec::new(); whole.end];
        for (pos, bucket) in by_begin.iter_mut().enumerate() {
            let (start, slice) = lattice.begin_slice(pos);
            for (off, u) in slice.iter().enumerate() {
                let u_idx = start + off as u32;
                if u.end as usize > whole.end {
                    continue;
                }
                let fwd = viterbi.fwd_cost(u_idx);
                let bwd = viterbi.bwd_after_cost(u_idx);
                let mp = sat_add(fwd, bwd);
                if mp <= threshold {
                    bucket.push((u_idx, *u, bwd));
                    let mut idx = u_idx;
                    let mut cum = 0i32;
                    let mut cnt = 1usize;
                    while cnt < MAX_PRUNED_HOMOPHONES {
                        match lattice.next_homophone(idx) {
                            Some((next, delta)) => {
                                cum = cum.saturating_add(delta);
                                if sat_add(mp, cum) > threshold {
                                    break;
                                }
                                bucket.push((next, lattice.node(next), bwd));
                                cnt += 1;
                                idx = next;
                            }
                            None => break,
                        }
                    }
                }
            }
        }

        let mut results = Vec::new();
        let mut surf_cache = NodeSurfCache::default();
        surf_cache.reset(lattice.node_count(), lattice.homophone_count());
        let mut path = Vec::new();
        dfs(
            dict,
            lattice,
            reading,
            conn,
            lex_tags,
            &mut surf_cache,
            &by_begin,
            whole,
            whole.begin,
            whole.left_rid,
            0,
            None,
            None,
            0,
            &mut path,
            &mut results,
        );
        results
    }

    #[allow(clippy::too_many_arguments)]
    fn dfs(
        dict: &Dictionary,
        lattice: &FastLattice,
        reading: &str,
        conn: &mut FastConn<'_>,
        lex_tags: &[u8],
        surf_cache: &mut NodeSurfCache,
        by_begin: &[Vec<(u32, FastNode, i32)>],
        whole: Span,
        pos: usize,
        prev_rid: u16,
        base: i32,
        prev: Option<(u8, String)>,
        prev_non_adv: Option<(u8, String)>,
        lex_total: i32,
        path: &mut Vec<u32>,
        results: &mut Vec<(Vec<u32>, i32)>,
    ) {
        if pos == whole.end {
            let c_end = conn.cost(prev_rid, whole.right_lid);
            if c_end < INF {
                let total = base
                    .saturating_add(c_end)
                    .saturating_add(lex_total)
                    .min(INF);
                results.push((path.clone(), total));
            }
            return;
        }
        for &(idx, node, _bwd) in &by_begin[pos] {
            let c_conn = conn.cost(prev_rid, node.lid);
            if c_conn >= INF {
                continue;
            }
            let new_base = base
                .saturating_add(c_conn)
                .saturating_add(node.wcost)
                .min(INF);
            let tag = lex_tags.get(node.lid as usize).copied().unwrap_or(LEX_TAG_IGNORE);
            let mut new_prev = prev.clone();
            let mut new_prev_non_adv = prev_non_adv.clone();
            let mut new_lex = lex_total;
            if tag != LEX_TAG_IGNORE {
                let surf = surf_cache.get_or_decode(dict, lattice, reading, idx, node);
                let stem = lex_stem(tag, surf).to_string();
                if let Some((ptag, pstem)) = &prev {
                    new_lex = new_lex.saturating_add(dict.score_hash(lex_pair_hash(
                        *ptag, pstem, tag, &stem,
                    )));
                    if *ptag == LEX_TAG_ADV
                        && let Some((natag, nastem)) = &prev_non_adv
                    {
                        new_lex = new_lex.saturating_add(dict.score_hash(lex_pair_hash(
                            *natag, nastem, tag, &stem,
                        )));
                    }
                }
                if prev.as_ref().is_none_or(|(pt, _)| *pt != LEX_TAG_ADV) {
                    new_prev_non_adv = prev.clone();
                }
                new_prev = Some((tag, stem));
            }
            path.push(idx);
            dfs(
                dict,
                lattice,
                reading,
                conn,
                lex_tags,
                surf_cache,
                by_begin,
                whole,
                node.end as usize,
                node.rid,
                new_base,
                new_prev,
                new_prev_non_adv,
                new_lex,
                path,
                results,
            );
            path.pop();
        }
    }

    fn sorted(mut v: Vec<(Vec<u32>, i32)>) -> Vec<(Vec<u32>, i32)> {
        v.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        v
    }

    fn describe(
        dict: &Dictionary,
        lattice: &FastLattice,
        reading: &str,
        nodes: &[u32],
        surf_cache: &mut NodeSurfCache,
    ) -> Vec<(usize, usize, u16, u16, String)> {
        nodes
            .iter()
            .map(|&idx| {
                let n = lattice.node(idx);
                let surf = surf_cache
                    .get_or_decode(dict, lattice, reading, idx, n)
                    .to_string();
                (n.begin as usize, n.end as usize, n.lid, n.rid, surf)
            })
            .collect()
    }

    fn surface_of_path(
        dict: &Dictionary,
        lattice: &FastLattice,
        reading: &str,
        nodes: &[u32],
        surf_cache: &mut NodeSurfCache,
    ) -> String {
        let mut s = String::new();
        for &idx in nodes {
            let n = lattice.node(idx);
            s.push_str(surf_cache.get_or_decode(dict, lattice, reading, idx, n));
        }
        s
    }

    fn enumeration_entries() -> Vec<RawEntry> {
        vec![
            e("あめ", 1, 1, 1000, "雨"),
            e("あめ", 1, 1, 2000, "飴"),
            e("あめ", 1, 1, 500, "アメ"),
            e("ひどく", 2, 2, 1000, "酷く"),
            e("ふる", 3, 3, 1000, "降る"),
            e("ふる", 3, 3, 2500, "振る"),
        ]
    }

    fn enumeration_lex() -> Vec<(u64, i32)> {
        vec![
            (lex_pair_hash(LEX_TAG_NOUN, "雨", LEX_TAG_ADV, "酷く"), -100),
            (lex_pair_hash(LEX_TAG_NOUN, "飴", LEX_TAG_ADV, "酷く"), 50),
            (lex_pair_hash(LEX_TAG_NOUN, "アメ", LEX_TAG_ADV, "酷く"), 60),
            (lex_pair_hash(LEX_TAG_ADV, "酷く", LEX_TAG_VERB, "降"), -200),
            (lex_pair_hash(LEX_TAG_ADV, "酷く", LEX_TAG_VERB, "振"), 80),
            (lex_pair_hash(LEX_TAG_NOUN, "雨", LEX_TAG_VERB, "降"), -1000),
            (lex_pair_hash(LEX_TAG_NOUN, "飴", LEX_TAG_VERB, "降"), 500),
            (lex_pair_hash(LEX_TAG_NOUN, "アメ", LEX_TAG_VERB, "降"), 300),
            (lex_pair_hash(LEX_TAG_NOUN, "雨", LEX_TAG_VERB, "振"), -300),
            (lex_pair_hash(LEX_TAG_NOUN, "飴", LEX_TAG_VERB, "振"), 100),
            (lex_pair_hash(LEX_TAG_NOUN, "アメ", LEX_TAG_VERB, "振"), 200),
        ]
    }

    #[test]
    fn pass2_matches_brute_force_enumeration() {
        let dict = make_dict(enumeration_entries(), enumeration_lex());
        let lex_tags = lex_tags_for(&dict);
        let reading = "あめひどくふる";
        let history = UserHistory::default();
        let lattice = build_lattice(&dict, reading, &history, false);
        let whole = Span {
            begin: 0,
            end: lattice.len(),
            left_rid: 0,
            right_lid: 0,
        };
        let connector = Connector::new(&dict, 0);
        let mut conn = FastConn::new(&dict, &connector);
        let mut viterbi = ViterbiScratch::default();
        let best_p1 = pass1(&lattice, whole, &mut viterbi, &mut conn);
        let mut surf_cache = NodeSurfCache::default();
        surf_cache.reset(lattice.node_count(), lattice.homophone_count());

        let got = pass2_all(
            &dict,
            &lattice,
            reading,
            whole,
            &viterbi,
            best_p1,
            &mut conn,
            &lex_tags,
            &history,
            &mut surf_cache,
        );
        let want = brute_paths(
            &dict,
            &lattice,
            reading,
            whole,
            &viterbi,
            best_p1,
            &mut conn,
            &lex_tags,
        );

        // Costs must come out in non-decreasing order.
        for w in got.windows(2) {
            assert!(w[0].1 <= w[1].1, "non-decreasing costs: {:?}", got);
        }
        // The full set of (path, cost) must match exactly.
        let want_sorted = sorted(want);
        assert_eq!(sorted(got), want_sorted);
        assert_eq!(want_sorted.len(), 6);
    }

    #[test]
    fn sequential_and_parallel_builds_agree() {
        let dict = make_dict(enumeration_entries(), enumeration_lex());
        let lex_tags = lex_tags_for(&dict);
        let reading = "あめひどくふる";
        let history = UserHistory::default();
        let connector = Connector::new(&dict, 0);

        let run = |lattice: &FastLattice| -> Vec<(i32, PathDesc)> {
            let whole = Span {
                begin: 0,
                end: lattice.len(),
                left_rid: 0,
                right_lid: 0,
            };
            let mut conn = FastConn::new(&dict, &connector);
            let mut viterbi = ViterbiScratch::default();
            let best_p1 = pass1(lattice, whole, &mut viterbi, &mut conn);
            let mut surf_cache = NodeSurfCache::default();
            surf_cache.reset(lattice.node_count(), lattice.homophone_count());
            let paths = pass2_all(
                &dict,
                lattice,
                reading,
                whole,
                &viterbi,
                best_p1,
                &mut conn,
                &lex_tags,
                &history,
                &mut surf_cache,
            );
            paths
                .iter()
                .map(|(nodes, cost)| {
                    (
                        *cost,
                        describe(&dict, lattice, reading, nodes, &mut surf_cache),
                    )
                })
                .collect()
        };

        let seq_lattice = build_lattice(&dict, reading, &history, false);
        let par_lattice = build_lattice(&dict, reading, &history, true);
        assert_eq!(run(&seq_lattice), run(&par_lattice));
    }

    #[test]
    fn history_protection_left_and_right() {
        // Learned word on the LEFT of the pair (飴 protected, 雨 suppressed).
        let dict = make_dict(
            vec![
                e("あめ", 1, 1, 1000, "雨"),
                e("あめ", 1, 1, 2000, "飴"),
                e("ふる", 3, 3, 1000, "降る"),
                e("ふる", 3, 3, 2500, "振る"),
            ],
            vec![
                (lex_pair_hash(LEX_TAG_NOUN, "雨", LEX_TAG_VERB, "降"), -2000),
                (lex_pair_hash(LEX_TAG_NOUN, "飴", LEX_TAG_VERB, "降"), 1000),
            ],
        );
        let lex_tags = lex_tags_for(&dict);
        let reading = "あめふる";
        let connector = Connector::new(&dict, 0);

        let mut history = UserHistory::default();
        history.record("あめ", "飴");

        let lattice = build_lattice(&dict, reading, &history, false);
        let whole = Span {
            begin: 0,
            end: lattice.len(),
            left_rid: 0,
            right_lid: 0,
        };

        let winner = |h: &UserHistory| -> String {
            let mut conn = FastConn::new(&dict, &connector);
            let mut viterbi = ViterbiScratch::default();
            let best_p1 = pass1(&lattice, whole, &mut viterbi, &mut conn);
            let mut surf_cache = NodeSurfCache::default();
            surf_cache.reset(lattice.node_count(), lattice.homophone_count());
            let mut lex = LexSearchScratch::default();
            assert!(lex.run(
                &dict,
                &lattice,
                reading,
                whole,
                &viterbi,
                best_p1,
                &mut conn,
                &lex_tags,
                h,
                &mut surf_cache,
                &dict,
            ));
            let mut nodes = Vec::new();
            let _ = lex.next_path_into(&mut nodes).unwrap();
            surface_of_path(&dict, &lattice, reading, &nodes, &mut surf_cache)
        };

        // Without protection, the -2000 competitor bonus beats the learned word.
        assert_eq!(winner(&UserHistory::default()), "雨降る");
        // With protection, the learned word wins.
        assert_eq!(winner(&history), "飴降る");

        // Learned word on the RIGHT of the pair (降る protected, 振る suppressed).
        let dict2 = make_dict(
            vec![
                e("あめ", 1, 1, 1000, "雨"),
                e("あめ", 1, 1, 2000, "飴"),
                e("ふる", 3, 3, 1000, "降る"),
                e("ふる", 3, 3, 2500, "振る"),
            ],
            vec![
                (lex_pair_hash(LEX_TAG_NOUN, "雨", LEX_TAG_VERB, "降"), 1000),
                (lex_pair_hash(LEX_TAG_NOUN, "雨", LEX_TAG_VERB, "振"), -2100),
            ],
        );
        let lex_tags2 = lex_tags_for(&dict2);
        let mut history2 = UserHistory::default();
        history2.record("ふる", "降る");
        let lattice2 = build_lattice(&dict2, reading, &history2, false);
        let whole2 = Span {
            begin: 0,
            end: lattice2.len(),
            left_rid: 0,
            right_lid: 0,
        };
        let winner2 = |h: &UserHistory| -> String {
            let mut conn = FastConn::new(&dict2, &connector);
            let mut viterbi = ViterbiScratch::default();
            let best_p1 = pass1(&lattice2, whole2, &mut viterbi, &mut conn);
            let mut surf_cache = NodeSurfCache::default();
            surf_cache.reset(lattice2.node_count(), lattice2.homophone_count());
            let mut lex = LexSearchScratch::default();
            assert!(lex.run(
                &dict2,
                &lattice2,
                reading,
                whole2,
                &viterbi,
                best_p1,
                &mut conn,
                &lex_tags2,
                h,
                &mut surf_cache,
                &dict2,
            ));
            let mut nodes = Vec::new();
            let _ = lex.next_path_into(&mut nodes).unwrap();
            surface_of_path(&dict2, &lattice2, reading, &nodes, &mut surf_cache)
        };
        assert_eq!(winner2(&UserHistory::default()), "雨振る");
        assert_eq!(winner2(&history2), "雨降る");
    }

    #[test]
    fn train_workspace_consistency() {
        let dict = make_dict(enumeration_entries(), enumeration_lex());
        let lex_tags = lex_tags_for(&dict);
        let reading = "あめひどくふる";
        let connector = Connector::new(&dict, 0);
        let lattice_opts = opts(&dict);

        let mut ws = LexTrainWorkspace::new();
        let mut best = Vec::new();
        let total = ws
            .best_path_with_scorer(
                &dict,
                &connector,
                &lattice_opts,
                &lex_tags,
                reading,
                &dict,
                &mut best,
            )
            .expect("best path");

        let bonus = ws.path_lex_bonus(&best, &lex_tags, &dict);
        let base = total - bonus;

        // The best path must be the minimum base+lex combination found by Pass 2.
        let surface: String = best.iter().map(|n| ws.surface_of(n)).collect();

        let mut aligned = Vec::new();
        let base2 = ws
            .forced_align(&dict, &connector, reading, &surface, &mut aligned)
            .expect("align");
        assert_eq!(base2, base, "forced_align base cost matches Pass-2 base");
        assert_eq!(aligned.len(), best.len());
        for (a, b) in aligned.iter().zip(best.iter()) {
            assert_eq!((a.begin, a.end, a.lid, a.rid), (b.begin, b.end, b.lid, b.rid));
            assert_eq!(ws.surface_of(a), ws.surface_of(b));
        }

        // total = base + lex bonus (exactly), so path_lex_bonus agrees with Pass 2.
        assert_eq!(total, base + bonus);

        // Sanity: the surfaces concatenate back to the best surface.
        let aligned_surface: String = aligned.iter().map(|n| ws.surface_of(n)).collect();
        assert_eq!(aligned_surface, surface);
    }
}
