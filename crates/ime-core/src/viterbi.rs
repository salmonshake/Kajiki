use ime_dict::connection::ConnectionView;
use rustc_hash::FxHashMap;

use crate::connector::Connector;
use crate::lattice::{FastLattice, Lattice};

/// Fast 4-ary max-heap over packed `u64` items with `replace_root` (fused push + pop).
#[derive(Default)]
struct Heap4 {
    data: Vec<u64>,
}

impl Heap4 {
    #[inline]
    fn clear(&mut self) {
        self.data.clear();
    }

    #[inline]
    fn peek(&self) -> Option<u64> {
        self.data.first().copied()
    }

    #[inline]
    fn push(&mut self, val: u64) {
        let mut idx = self.data.len();
        self.data.push(val);
        while idx > 0 {
            let parent = (idx - 1) >> 2;
            let pv = self.data[parent];
            if val <= pv {
                break;
            }
            self.data[idx] = pv;
            idx = parent;
        }
        self.data[idx] = val;
    }

    #[inline]
    fn sift_down(&mut self, mut idx: usize, val: u64) {
        let len = self.data.len();
        loop {
            let first = (idx << 2) + 1;
            if first >= len {
                break;
            }
            let last = (first + 4).min(len);
            let mut best = first;
            let mut best_val = self.data[first];
            for (i, &cv) in self.data[first + 1..last].iter().enumerate() {
                if cv > best_val {
                    best_val = cv;
                    best = first + 1 + i;
                }
            }
            if best_val <= val {
                break;
            }
            self.data[idx] = best_val;
            idx = best;
        }
        self.data[idx] = val;
    }

    #[inline]
    fn pop(&mut self) -> Option<u64> {
        let last = self.data.pop()?;
        if self.data.is_empty() {
            return Some(last);
        }
        let top = self.data[0];
        self.sift_down(0, last);
        Some(top)
    }

    /// Pops and returns the current maximum while inserting `val` in a single sift-down.
    /// Caller guarantees `!self.data.is_empty()`.
    #[inline]
    fn replace_root(&mut self, val: u64) -> u64 {
        let top = self.data[0];
        self.sift_down(0, val);
        top
    }
}

/// 到達不能を表すコスト。
pub const INF: i32 = i32::MAX / 4;
/// A* で取り出す状態数の上限（組み合わせ爆発の防止）。
pub const MAX_POPS: usize = 50_000;

/// 探索する範囲。文の全体なら begin = 0, end = lattice.len(), left_rid = 0, right_lid = 0（BOS/EOS の品詞 ID は 0）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub begin: usize,
    pub end: usize,
    /// 範囲の直前にある単語の rid（文頭なら 0）
    pub left_rid: u16,
    /// 範囲の直後にある単語の lid（文末なら 0）
    pub right_lid: u16,
}

impl Span {
    pub fn whole(lattice: &Lattice) -> Span {
        Span {
            begin: 0,
            end: lattice.len(),
            left_rid: 0,
            right_lid: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Path {
    /// 先頭から順のノード番号
    pub nodes: Vec<u32>,
    /// 単語コストと連接コスト（範囲の両端の文脈との連接を含む）の合計
    pub cost: i32,
}

impl Path {
    /// ノードの surface を連結した文字列
    pub fn surface(&self, lattice: &Lattice) -> String {
        let mut s = String::new();
        for &idx in &self.nodes {
            s.push_str(&lattice.node(idx).surface);
        }
        s
    }
}

#[inline]
fn sat_add(a: i32, b: i32) -> i32 {
    if a >= INF || b >= INF {
        INF
    } else {
        a.saturating_add(b).min(INF)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct NodeMeta {
    pub begin: usize,
    pub end: usize,
    pub lid: u16,
    pub wcost: i32,
}

pub(crate) trait LatticeView {
    fn node_count(&self) -> usize;
    fn max_pos(&self) -> usize;
    fn node_meta(&self, idx: u32) -> NodeMeta;
    fn node_wcost(&self, idx: u32) -> i32;
    fn next_homophone(&self, _idx: u32) -> Option<(u32, i32)> {
        None
    }
    fn visit_begin_nodes(&self, pos: usize, f: impl FnMut(u32, NodeMeta));
    fn visit_end_nodes(&self, pos: usize, f: impl FnMut(u32, u16));
}

impl LatticeView for Lattice {
    #[inline]
    fn node_count(&self) -> usize {
        self.nodes().len()
    }

    #[inline]
    fn max_pos(&self) -> usize {
        self.nodes()
            .iter()
            .map(|n| n.lid.max(n.rid) as usize + 1)
            .max()
            .unwrap_or(1)
    }

    #[inline]
    fn node_meta(&self, idx: u32) -> NodeMeta {
        let n = self.node(idx);
        NodeMeta {
            begin: n.begin,
            end: n.end,
            lid: n.lid,
            wcost: n.wcost,
        }
    }

    #[inline]
    fn node_wcost(&self, idx: u32) -> i32 {
        self.node(idx).wcost
    }

    #[inline]
    fn visit_begin_nodes(&self, pos: usize, mut f: impl FnMut(u32, NodeMeta)) {
        for &idx in self.begin_nodes(pos) {
            f(idx, self.node_meta(idx));
        }
    }

    #[inline]
    fn visit_end_nodes(&self, pos: usize, mut f: impl FnMut(u32, u16)) {
        for &idx in Lattice::end_nodes(self, pos) {
            f(idx, self.node(idx).rid);
        }
    }
}

impl LatticeView for FastLattice {
    #[inline]
    fn node_count(&self) -> usize {
        FastLattice::node_count(self)
    }

    #[inline]
    fn max_pos(&self) -> usize {
        FastLattice::max_pos(self)
    }

    #[inline(always)]
    fn node_meta(&self, idx: u32) -> NodeMeta {
        let n = self.node(idx);
        NodeMeta {
            begin: n.begin as usize,
            end: n.end as usize,
            lid: n.lid,
            wcost: n.wcost,
        }
    }

    #[inline(always)]
    fn node_wcost(&self, idx: u32) -> i32 {
        self.node(idx).wcost
    }

    #[inline(always)]
    fn next_homophone(&self, idx: u32) -> Option<(u32, i32)> {
        FastLattice::next_homophone(self, idx)
    }

    #[inline]
    fn visit_begin_nodes(&self, pos: usize, mut f: impl FnMut(u32, NodeMeta)) {
        let (start, slice) = self.begin_slice(pos);
        for (off, n) in slice.iter().enumerate() {
            f(
                start + off as u32,
                NodeMeta {
                    begin: n.begin as usize,
                    end: n.end as usize,
                    lid: n.lid,
                    wcost: n.wcost,
                },
            );
        }
    }

    #[inline]
    fn visit_end_nodes(&self, pos: usize, mut f: impl FnMut(u32, u16)) {
        let (ids, rids) = self.end_nodes_and_rids(pos);
        for (&idx, &rid) in ids.iter().zip(rids.iter()) {
            f(idx, rid);
        }
    }
}

pub(crate) trait ConnCost {
    fn cost(&mut self, rid: u16, lid: u16) -> i32;

    /// Computes `local_best[j] = min_{(rid, min_fwd) in unique_rids} sat_add(min_fwd, cost(rid, unique_lids[j]))`.
    /// Overwrites all elements of `local_best` (caller does not need to pre-fill with `INF`).
    #[inline]
    fn relax_rids_col(
        &mut self,
        unique_rids: &[(u16, i32)],
        unique_lids: &[u16],
        local_best: &mut [i32],
    ) {
        local_best.fill(INF);
        for &(rid, min_fwd) in unique_rids {
            for (&lid, best) in unique_lids.iter().zip(local_best.iter_mut()) {
                let c = sat_add(min_fwd, self.cost(rid, lid));
                if c < *best {
                    *best = c;
                }
            }
        }
    }
    /// Computes `local_best[i] = min_{(lid, min_bwd) in unique_lids} sat_add(cost(unique_rids[i], lid), min_bwd)`.
    /// Overwrites all elements of `local_best`.
    #[inline]
    fn relax_lids_row(
        &mut self,
        unique_rids: &[u16],
        unique_lids: &[(u16, i32)],
        local_best: &mut [i32],
    ) {
        for (&rid, best) in unique_rids.iter().zip(local_best.iter_mut()) {
            let mut b = INF;
            for &(lid, min_bwd) in unique_lids {
                let c = sat_add(self.cost(rid, lid), min_bwd);
                if c < b {
                    b = c;
                }
            }
            *best = b;
        }
    }
    /// Populates `out` with `RankedGroup`s for `groups[..]` connecting into `lid`,
    /// returning `(min0_idx, min1_idx)` (indices into `out` of the two smallest-key entries).
    #[inline]
    fn fill_ranked_groups(
        &mut self,
        groups: &[RidGroup],
        rg_start: u32,
        lid: u16,
        clamp_inf: bool,
        out: &mut Vec<RankedGroup>,
    ) -> (usize, usize) {
        let start = out.len();
        let mut min0_idx = start;
        let mut min1_idx = start;
        let mut min0_key = u64::MAX;
        let mut min1_key = u64::MAX;
        for (off, g) in groups.iter().enumerate() {
            let group_id = rg_start + off as u32;
            let c = if clamp_inf {
                self.cost(g.rid, lid).min(INF)
            } else {
                self.cost(g.rid, lid)
            };
            if c >= INF {
                continue;
            }
            let ord = if clamp_inf {
                let p = sat_add(g.min_fwd, c);
                if p >= INF {
                    continue;
                }
                p
            } else {
                g.min_fwd.saturating_add(c)
            };
            let entry = RankedGroup::new(ord, g.first_u, group_id, c);
            let idx = out.len();
            if entry.key < min0_key {
                min1_key = min0_key;
                min1_idx = min0_idx;
                min0_key = entry.key;
                min0_idx = idx;
            } else if entry.key < min1_key {
                min1_key = entry.key;
                min1_idx = idx;
            }
            out.push(entry);
        }
        (min0_idx, min1_idx)
    }
}

struct FnConn<'a, F>(&'a F);

impl<F: Fn(u16, u16) -> i32> ConnCost for FnConn<'_, F> {
    #[inline]
    fn cost(&mut self, rid: u16, lid: u16) -> i32 {
        (self.0)(rid, lid)
    }
}

/// Connection cost adapter that reads the compressed matrix directly (no row cache,
/// so no per-thread copy of the matrix).
pub(crate) struct FastConn<'a> {
    conn_view: &'a ConnectionView,
    bytes: &'a [u8],
    connector: &'a Connector,
}

impl<'a> FastConn<'a> {
    #[inline]
    pub fn new(dict: &'a ime_dict::Dictionary, connector: &'a Connector) -> Self {
        FastConn {
            conn_view: dict.connection_view(),
            bytes: dict.raw_bytes(),
            connector,
        }
    }
}

impl ConnCost for FastConn<'_> {
    #[inline]
    fn cost(&mut self, rid: u16, lid: u16) -> i32 {
        let cost = self.conn_view.cost(self.bytes, rid, lid);
        let bonus = self.connector.bonus();
        if bonus > 0 && self.connector.is_conjugating(lid) && self.connector.is_noun(rid) {
            (cost - bonus).max(0)
        } else {
            cost
        }
    }

    #[inline]
    fn relax_rids_col(
        &mut self,
        unique_rids: &[(u16, i32)],
        unique_lids: &[u16],
        local_best: &mut [i32],
    ) {
        local_best.fill(INF);
        let bonus = self.connector.bonus();
        let bytes = self.bytes;
        let cv = self.conn_view;
        let n_lids = unique_lids.len();
        let mut perm_buf = [u16::MAX; 256];
        let use_perm = n_lids <= 256
            && unique_lids.iter().enumerate().all(|(i, &lid)| {
                let p = cv.permute_col(bytes, lid);
                if p < u16::MAX as usize {
                    perm_buf[i] = p as u16;
                    true
                } else {
                    false
                }
            });
        if use_perm && cv.is_fast() {
            let perms = &perm_buf[..n_lids];
            let mut min0_idx = 0usize;
            let mut min1_idx = usize::MAX;
            if unique_rids.len() > 1 {
                let mut min0_c = unique_rids[0].1;
                let mut min1_c = i32::MAX;
                for (i, &(_, c)) in unique_rids.iter().enumerate().skip(1) {
                    if c < min0_c {
                        min1_c = min0_c;
                        min1_idx = min0_idx;
                        min0_c = c;
                        min0_idx = i;
                    } else if c < min1_c {
                        min1_c = c;
                        min1_idx = i;
                    }
                }
            }
            let mut max_best = INF;
            let mut relax_one = |rid: u16, r_cost: i32, max_b: &mut i32| {
                if r_cost >= *max_b {
                    return;
                }
                if let Some(row) = cv.row_fast(bytes, rid) {
                    let r_min = self.connector.row_min_with(cv, bytes, rid);
                    let r_floor = r_cost.saturating_add(r_min);
                    if r_floor >= *max_b {
                        return;
                    }
                    let mut new_max = i32::MIN;
                    if bonus > 0 && self.connector.is_noun(rid) {
                        for ((&lid, &nc), best) in
                            unique_lids.iter().zip(perms).zip(local_best.iter_mut())
                        {
                            let mut b = *best;
                            if r_floor < b {
                                let raw = row.cost_permuted(nc as usize);
                                let conn = if self.connector.is_conjugating(lid) {
                                    (raw - bonus).max(0)
                                } else {
                                    raw
                                };
                                let c = r_cost.saturating_add(conn);
                                if c < b {
                                    b = c;
                                    *best = b;
                                }
                            }
                            if b > new_max {
                                new_max = b;
                            }
                        }
                    } else {
                        for (&nc, best) in perms.iter().zip(local_best.iter_mut()) {
                            let mut b = *best;
                            if r_floor < b {
                                let c = r_cost.saturating_add(row.cost_permuted(nc as usize));
                                if c < b {
                                    b = c;
                                    *best = b;
                                }
                            }
                            if b > new_max {
                                new_max = b;
                            }
                        }
                    }
                    *max_b = new_max;
                } else {
                    let mut new_max = i32::MIN;
                    for (&lid, best) in unique_lids.iter().zip(local_best.iter_mut()) {
                        let raw = i16::MAX as i32;
                        let conn = if bonus > 0
                            && self.connector.is_noun(rid)
                            && self.connector.is_conjugating(lid)
                        {
                            (raw - bonus).max(0)
                        } else {
                            raw
                        };
                        let c = r_cost.saturating_add(conn);
                        let mut b = *best;
                        if c < b {
                            b = c;
                            *best = b;
                        }
                        if b > new_max {
                            new_max = b;
                        }
                    }
                    *max_b = new_max;
                }
            };
            if !unique_rids.is_empty() {
                let (rid0, rc0) = unique_rids[min0_idx];
                relax_one(rid0, rc0, &mut max_best);
                if min1_idx != usize::MAX {
                    let (rid1, rc1) = unique_rids[min1_idx];
                    relax_one(rid1, rc1, &mut max_best);
                }
                for (i, &(rid, r_cost)) in unique_rids.iter().enumerate() {
                    if i != min0_idx && i != min1_idx {
                        relax_one(rid, r_cost, &mut max_best);
                    }
                }
            }
            return;
        }
        for &(rid, r_cost) in unique_rids {
            if let Some(row) = cv.row(bytes, rid) {
                if use_perm && row.is_single_summary() {
                    let perms = &perm_buf[..n_lids];
                    if bonus > 0 && self.connector.is_noun(rid) {
                        for ((&lid, &nc), best) in
                            unique_lids.iter().zip(perms).zip(local_best.iter_mut())
                        {
                            let raw = row.cost_permuted_fast(nc as usize);
                            let conn = if self.connector.is_conjugating(lid) {
                                (raw - bonus).max(0)
                            } else {
                                raw
                            };
                            let c = r_cost.saturating_add(conn);
                            if c < *best {
                                *best = c;
                            }
                        }
                    } else {
                        for (&nc, best) in perms.iter().zip(local_best.iter_mut()) {
                            let c = r_cost.saturating_add(row.cost_permuted_fast(nc as usize));
                            if c < *best {
                                *best = c;
                            }
                        }
                    }
                } else if bonus > 0 && self.connector.is_noun(rid) {
                    for (&lid, best) in unique_lids.iter().zip(local_best.iter_mut()) {
                        let raw = row.cost(lid);
                        let conn = if self.connector.is_conjugating(lid) {
                            (raw - bonus).max(0)
                        } else {
                            raw
                        };
                        let c = r_cost.saturating_add(conn);
                        if c < *best {
                            *best = c;
                        }
                    }
                } else {
                    for (&lid, best) in unique_lids.iter().zip(local_best.iter_mut()) {
                        let c = r_cost.saturating_add(row.cost(lid));
                        if c < *best {
                            *best = c;
                        }
                    }
                }
            } else {
                for (&lid, best) in unique_lids.iter().zip(local_best.iter_mut()) {
                    let raw = i16::MAX as i32;
                    let conn = if bonus > 0
                        && self.connector.is_noun(rid)
                        && self.connector.is_conjugating(lid)
                    {
                        (raw - bonus).max(0)
                    } else {
                        raw
                    };
                    let c = r_cost.saturating_add(conn);
                    if c < *best {
                        *best = c;
                    }
                }
            }
        }
    }

    #[inline]
    fn relax_lids_row(
        &mut self,
        unique_rids: &[u16],
        unique_lids: &[(u16, i32)],
        local_best: &mut [i32],
    ) {
        local_best.fill(INF);
        let bonus = self.connector.bonus();
        let bytes = self.bytes;
        let cv = self.conn_view;
        let n_lids = unique_lids.len();
        let mut perm_buf = [u16::MAX; 256];
        let use_perm = n_lids <= 256
            && unique_lids.iter().enumerate().all(|(i, &(lid, _))| {
                let p = cv.permute_col(bytes, lid);
                if p < u16::MAX as usize {
                    perm_buf[i] = p as u16;
                    true
                } else {
                    false
                }
            });
        let fast = cv.is_fast();
        let min0_l = unique_lids
            .iter()
            .enumerate()
            .min_by_key(|&(_, &(_, min_bwd))| min_bwd)
            .map(|(i, _)| i)
            .unwrap_or(0);
        for (&rid, best) in unique_rids.iter().zip(local_best.iter_mut()) {
            let mut b = INF;
            let apply_bonus = bonus > 0 && self.connector.is_noun(rid);
            if !use_perm {
                // Fallback for >256 lids or lids outside the matrix.
                for &(lid, min_bwd) in unique_lids {
                    let c = sat_add(self.cost(rid, lid), min_bwd);
                    if c < b {
                        b = c;
                    }
                }
            } else if fast {
                if let Some(row) = cv.row_fast(bytes, rid) {
                    let r_min = self.connector.row_min_with(cv, bytes, rid);
                    if let Some(&(lid, min_bwd)) = unique_lids.get(min0_l) {
                        let raw = row.cost_permuted(perm_buf[min0_l] as usize);
                        let conn = if apply_bonus && self.connector.is_conjugating(lid) {
                            (raw - bonus).max(0)
                        } else {
                            raw
                        };
                        let c = sat_add(conn, min_bwd);
                        if c < b {
                            b = c;
                        }
                    }
                    for (i, &(lid, min_bwd)) in unique_lids.iter().enumerate() {
                        if i == min0_l {
                            continue;
                        }
                        if r_min.saturating_add(min_bwd) >= b {
                            continue;
                        }
                        let raw = row.cost_permuted(perm_buf[i] as usize);
                        let conn = if apply_bonus && self.connector.is_conjugating(lid) {
                            (raw - bonus).max(0)
                        } else {
                            raw
                        };
                        let c = sat_add(conn, min_bwd);
                        if c < b {
                            b = c;
                        }
                    }
                } else {
                    for &(lid, min_bwd) in unique_lids {
                        let raw = i16::MAX as i32;
                        let conn = if apply_bonus && self.connector.is_conjugating(lid) {
                            (raw - bonus).max(0)
                        } else {
                            raw
                        };
                        let c = sat_add(conn, min_bwd);
                        if c < b {
                            b = c;
                        }
                    }
                }
            } else if let Some(row) = cv.row(bytes, rid) {
                for (i, &(lid, min_bwd)) in unique_lids.iter().enumerate() {
                    let raw = row.cost_permuted(perm_buf[i] as usize);
                    let conn = if apply_bonus && self.connector.is_conjugating(lid) {
                        (raw - bonus).max(0)
                    } else {
                        raw
                    };
                    let c = sat_add(conn, min_bwd);
                    if c < b {
                        b = c;
                    }
                }
            } else {
                for &(lid, min_bwd) in unique_lids {
                    let raw = i16::MAX as i32;
                    let conn = if apply_bonus && self.connector.is_conjugating(lid) {
                        (raw - bonus).max(0)
                    } else {
                        raw
                    };
                    let c = sat_add(conn, min_bwd);
                    if c < b {
                        b = c;
                    }
                }
            }
            *best = b;
        }
    }

    #[inline]
    fn fill_ranked_groups(
        &mut self,
        groups: &[RidGroup],
        rg_start: u32,
        lid: u16,
        clamp_inf: bool,
        out: &mut Vec<RankedGroup>,
    ) -> (usize, usize) {
        let start = out.len();
        let mut min0_idx = start;
        let mut min1_idx = start;
        let mut min0_key = u64::MAX;
        let mut min1_key = u64::MAX;
        let bonus = self.connector.bonus();
        let apply_bonus = bonus > 0 && self.connector.is_conjugating(lid);
        let bytes = self.bytes;
        let cv = self.conn_view;
        let nc = cv.permute_col(bytes, lid);
        let slices = cv.fast_slices(bytes);
        for (off, g) in groups.iter().enumerate() {
            let group_id = rg_start + off as u32;
            let raw = if let Some(slices) = &slices {
                slices.cost_permuted(g.rid, nc)
            } else {
                cv.cost_with_permuted_col(bytes, g.rid, nc)
            };
            let conn = if apply_bonus && self.connector.is_noun(g.rid) {
                (raw - bonus).max(0)
            } else {
                raw
            };
            let c = if clamp_inf { conn.min(INF) } else { conn };
            if c >= INF {
                continue;
            }
            let ord = if clamp_inf {
                let p = sat_add(g.min_fwd, c);
                if p >= INF {
                    continue;
                }
                p
            } else {
                g.min_fwd.saturating_add(c)
            };
            let entry = RankedGroup::new(ord, g.first_u, group_id, c);
            let idx = out.len();
            if entry.key < min0_key {
                min1_key = min0_key;
                min1_idx = min0_idx;
                min0_key = entry.key;
                min0_idx = idx;
            } else if entry.key < min1_key {
                min1_key = entry.key;
                min1_idx = idx;
            }
            out.push(entry);
        }
        (min0_idx, min1_idx)
    }
}

/// One valid predecessor node inside a `RidGroup`, keyed by `(fwd_cost, u_idx)`.
#[derive(Clone, Copy)]
pub(crate) struct GroupMember {
    /// High 32 bits: order-preserving `fwd_cost`; low 32 bits: `u_idx`.
    key: u64,
}

impl GroupMember {
    #[inline]
    fn new(fwd_cost: i32, u_idx: u32) -> Self {
        let key = (u64::from((fwd_cost as u32) ^ 0x8000_0000) << 32) | u64::from(u_idx);
        GroupMember { key }
    }

    #[inline]
    fn u_idx(self) -> u32 {
        self.key as u32
    }

    #[inline]
    fn fwd_cost(self) -> i32 {
        (((self.key >> 32) as u32) ^ 0x8000_0000) as i32
    }
}

/// All valid ending nodes at a position `pos` sharing the same `rid`.
#[derive(Clone, Copy)]
pub(crate) struct RidGroup {
    rid: u16,
    start: u32,
    end: u32,
    sorted_end: u32,
    min_fwd: i32,
    first_u: u32,
}

/// One `RidGroup` ranked for a specific `(pos, lid)` pair.
#[derive(Clone, Copy)]
pub(crate) struct RankedGroup {
    /// High 32 bits: order-preserving `min_fwd + conn`; low 32 bits: `first_u_idx`.
    key: u64,
    group_id: u32,
    conn: i32,
}

impl RankedGroup {
    #[inline]
    fn new(ord: i32, first_u: u32, group_id: u32, conn: i32) -> Self {
        let key = (u64::from((ord as u32) ^ 0x8000_0000) << 32) | u64::from(first_u);
        RankedGroup {
            key,
            group_id,
            conn,
        }
    }
}

#[inline]
fn pack_heap_item(prio: i32, state_idx: u32) -> u64 {
    let p_inv = !((prio as u32) ^ 0x8000_0000);
    let s_inv = !state_idx;
    (u64::from(p_inv) << 32) | u64::from(s_inv)
}

#[inline]
fn unpack_heap_item(item: u64) -> (i32, u32) {
    let prio = (((!(item >> 32)) as u32) ^ 0x8000_0000) as i32;
    let state_idx = !(item as u32);
    (prio, state_idx)
}

/// Metadata for a `(pos, lid)` ranked list inside `ranked_pool`, lazily sorted beyond top-2.
#[derive(Clone, Copy)]
struct RankedList {
    start: u32,
    end: u32,
    sorted_end: u32,
}

#[derive(Clone, Copy)]
struct AStarState {
    node: u32,
    /// `sat_add(g, node.wcost)` — every consumer of `g` adds `node.wcost` immediately.
    g_plus_wcost: i32,
    /// `u32::MAX` denotes the end of the span (no successor state).
    next: u32,
    /// Index of this state's `RankedList` in `ranked_lists`.
    ranked_list_id: u32,
    /// Position of this state's `RankedGroup` inside `ranked_pool`.
    ranked_pos: u32,
    /// Position of this state's `GroupMember` inside `group_members`.
    member_pos: u32,
}

/// Reusable workspace for forward Viterbi and 2-level `rid`-grouped lazy A* N-best search.
#[derive(Default)]
pub(crate) struct ViterbiScratch {
    /// Per-node `(stamp, fwd_cost)`. Valid iff `stamp == cur_fwd_stamp`.
    fwd: Vec<(u32, i32)>,
    cur_fwd_stamp: u32,
    /// Per-node `(stamp, bwd_after_cost)` excluding the node's own `wcost`.
    bwd_after: Vec<(u32, i32)>,
    cur_bwd_stamp: u32,
    /// Distinct `(lid, min_bwd)` starting at the current position during the backward pass.
    bwd_unique_lids: Vec<(u16, i32)>,
    /// Distinct `rid`s ending at the current position with a valid forward cost.
    bwd_unique_rids: Vec<u16>,
    /// Best row-relaxed backward cost parallel to `bwd_unique_rids`.
    local_rid_best: Vec<i32>,
    /// Generation-stamped table indexed by `rid`.
    rid_stamp: Vec<u32>,
    rid_val: Vec<i32>,
    cur_rid_stamp: u32,
    /// Distinct `(rid, min_fwd)` ending at the current position during `compute_forward`.
    unique_rids: Vec<(u16, i32)>,
    /// Distinct `lid`s starting at the current position.
    unique_lids: Vec<u16>,
    /// Contiguous best-incoming costs parallel to `unique_lids` (L1-resident).
    local_lid_best: Vec<i32>,
    /// Generation-stamped table indexed by `lid`.
    lid_stamp: Vec<u32>,
    lid_best: Vec<i32>,
    cur_lid_stamp: u32,
    /// A* states and packed `u64` 4-ary priority queue.
    states: Vec<AStarState>,
    heap: Heap4,
    /// Per-position `RidGroup` cache (populated during `compute_forward` and reused by A*).
    pos_groups_stamp: Vec<u32>,
    pos_groups_range: Vec<(u32, u32)>,
    cur_pos_groups_stamp: u32,
    /// Scratch for bucketing valid end nodes into `RidGroup`s.
    tmp_rid_counts: Vec<(u16, u32)>,
    tmp_valid_groups: Vec<u16>,
    tmp_valid_members: Vec<GroupMember>,
    /// Flat pool of `RidGroup`s and their `GroupMember`s (high-water buffer avoids zero-fill).
    rid_groups: Vec<RidGroup>,
    group_members: Vec<GroupMember>,
    group_members_len: usize,
    /// Flat pool of lazily sorted `RankedGroup`s per `(pos, lid)`.
    ranked_pool: Vec<RankedGroup>,
    ranked_lists: Vec<RankedList>,
    /// Maps `((pos as u64) << 16) | (lid as u64)` -> index into `ranked_lists`.
    pred_cache: FxHashMap<u64, u32>,
    pops: usize,
}

impl ViterbiScratch {
    #[inline]
    fn next_fwd_stamp(&mut self, node_count: usize) -> u32 {
        if self.fwd.len() < node_count {
            self.fwd.resize(node_count, (0, INF));
        }
        self.cur_fwd_stamp = self.cur_fwd_stamp.wrapping_add(1);
        if self.cur_fwd_stamp == 0 {
            self.fwd.fill((0, INF));
            self.cur_fwd_stamp = 1;
        }
        self.cur_fwd_stamp
    }

    #[inline]
    fn next_bwd_stamp(&mut self, node_count: usize) -> u32 {
        if self.bwd_after.len() < node_count {
            self.bwd_after.resize(node_count, (0, INF));
        }
        self.cur_bwd_stamp = self.cur_bwd_stamp.wrapping_add(1);
        if self.cur_bwd_stamp == 0 {
            self.bwd_after.fill((0, INF));
            self.cur_bwd_stamp = 1;
        }
        self.cur_bwd_stamp
    }

    #[inline]
    fn next_rid_stamp(&mut self) -> u32 {
        self.cur_rid_stamp = self.cur_rid_stamp.wrapping_add(1);
        if self.cur_rid_stamp == 0 {
            self.rid_stamp.fill(0);
            self.cur_rid_stamp = 1;
        }
        self.cur_rid_stamp
    }

    #[inline]
    fn next_lid_stamp(&mut self) -> u32 {
        self.cur_lid_stamp = self.cur_lid_stamp.wrapping_add(1);
        if self.cur_lid_stamp == 0 {
            self.lid_stamp.fill(0);
            self.cur_lid_stamp = 1;
        }
        self.cur_lid_stamp
    }

    #[inline]
    fn next_pos_groups_stamp(&mut self) -> u32 {
        self.cur_pos_groups_stamp = self.cur_pos_groups_stamp.wrapping_add(1);
        if self.cur_pos_groups_stamp == 0 {
            self.pos_groups_stamp.fill(0);
            self.cur_pos_groups_stamp = 1;
        }
        self.cur_pos_groups_stamp
    }

    #[inline]
    fn ensure_rid_cap(&mut self, id: usize) {
        if id >= self.rid_stamp.len() {
            self.grow_rid_cap(id);
        }
    }

    #[cold]
    #[inline(never)]
    fn grow_rid_cap(&mut self, id: usize) {
        let new_len = (id + 1).max(2700);
        self.rid_stamp.resize(new_len, 0);
        self.rid_val.resize(new_len, 0);
    }

    #[inline]
    fn ensure_lid_cap(&mut self, id: usize) {
        if id >= self.lid_stamp.len() {
            self.grow_lid_cap(id);
        }
    }

    #[cold]
    #[inline(never)]
    fn grow_lid_cap(&mut self, id: usize) {
        let new_len = (id + 1).max(2700);
        self.lid_stamp.resize(new_len, 0);
        self.lid_best.resize(new_len, INF);
    }

    #[inline]
    fn ensure_pos_cap(&mut self, pos: usize) {
        if pos >= self.pos_groups_stamp.len() {
            self.grow_pos_cap(pos);
        }
    }

    #[cold]
    #[inline(never)]
    fn grow_pos_cap(&mut self, pos: usize) {
        let new_len = (pos + 1).max(64);
        self.pos_groups_stamp.resize(new_len, 0);
        self.pos_groups_range.resize(new_len, (0, 0));
    }

    /// Runs the grouped forward Viterbi pass over `span`, simultaneously building
    /// per-position `RidGroup`s so A* reuses them without rescanning `end_nodes`.
    pub fn compute_forward<L: LatticeView, C: ConnCost>(
        &mut self,
        lattice: &L,
        span: Span,
        conn: &mut C,
    ) {
        let stamp = self.next_fwd_stamp(lattice.node_count());
        let max_pos = lattice
            .max_pos()
            .max(span.left_rid as usize + 1)
            .max(span.right_lid as usize + 1);
        self.ensure_rid_cap(max_pos);
        self.ensure_lid_cap(max_pos);
        self.ensure_pos_cap(span.end);
        self.rid_groups.clear();
        self.group_members_len = 0;
        self.ranked_pool.clear();
        self.ranked_lists.clear();
        self.pred_cache.clear();
        self.next_pos_groups_stamp();

        // Position `span.begin`: connect directly from `span.left_rid`.
        {
            let l_stamp = self.next_lid_stamp();
            let lid_stamp = &mut self.lid_stamp[..];
            let lid_best = &mut self.lid_best[..];
            let fwd = &mut self.fwd[..];
            lattice.visit_begin_nodes(span.begin, |v_idx, v| {
                if v.end > span.end {
                    return;
                }
                let lid = v.lid as usize;
                let best = if lid_stamp[lid] == l_stamp {
                    lid_best[lid]
                } else {
                    let c = conn.cost(span.left_rid, v.lid).min(INF);
                    lid_stamp[lid] = l_stamp;
                    lid_best[lid] = c;
                    c
                };
                if best < INF {
                    fwd[v_idx as usize] = (stamp, sat_add(best, v.wcost));
                }
            });
        }

        // Interior positions `span.begin + 1 .. span.end`:
        // collect `(rid, min_fwd)` in one lightweight pass; `RidGroup`s are built
        // lazily only for positions actually expanded by A*.
        for pos in (span.begin + 1)..span.end {
            let r_stamp = self.next_rid_stamp();
            self.unique_rids.clear();
            {
                let fwd = &self.fwd[..];
                let rid_stamp = &mut self.rid_stamp[..];
                let rid_val = &mut self.rid_val[..];
                let unique_rids = &mut self.unique_rids;
                lattice.visit_end_nodes(pos, |u_idx, u_rid| {
                    let (u_st, u_cost) = fwd[u_idx as usize];
                    if u_st != stamp || u_cost >= INF {
                        return;
                    }
                    let r = u_rid as usize;
                    if rid_stamp[r] == r_stamp {
                        let slot = rid_val[r] as usize;
                        if u_cost < unique_rids[slot].1 {
                            unique_rids[slot].1 = u_cost;
                        }
                    } else {
                        rid_stamp[r] = r_stamp;
                        rid_val[r] = unique_rids.len() as i32;
                        unique_rids.push((u_rid, u_cost));
                    }
                });
            }
            if self.unique_rids.is_empty() {
                continue;
            }

            let l_stamp = self.next_lid_stamp();
            self.unique_lids.clear();
            {
                let lid_stamp = &mut self.lid_stamp[..];
                let unique_lids = &mut self.unique_lids;
                lattice.visit_begin_nodes(pos, |_v_idx, v| {
                    if v.end > span.end {
                        return;
                    }
                    let lid = v.lid as usize;
                    if lid_stamp[lid] != l_stamp {
                        lid_stamp[lid] = l_stamp;
                        unique_lids.push(v.lid);
                    }
                });
            }
            let num_lids = self.unique_lids.len();
            if num_lids == 0 {
                continue;
            }

            if self.local_lid_best.len() < num_lids {
                self.local_lid_best.resize(num_lids, INF);
            }
            conn.relax_rids_col(
                &self.unique_rids,
                &self.unique_lids,
                &mut self.local_lid_best[..num_lids],
            );
            let lid_best = &mut self.lid_best[..];
            for (&lid, &best) in self
                .unique_lids
                .iter()
                .zip(&self.local_lid_best[..num_lids])
            {
                lid_best[lid as usize] = best.min(INF);
            }

            let fwd = &mut self.fwd[..];
            lattice.visit_begin_nodes(pos, |v_idx, v| {
                if v.end > span.end {
                    return;
                }
                let best = lid_best[v.lid as usize];
                if best < INF {
                    fwd[v_idx as usize] = (stamp, sat_add(best, v.wcost));
                }
            });
        }
    }

    #[inline]
    pub(crate) fn fwd_cost(&self, node_idx: u32) -> i32 {
        match self.fwd.get(node_idx as usize) {
            Some(&(st, c)) if st == self.cur_fwd_stamp && c < INF => c,
            _ => INF,
        }
    }

    #[inline]
    pub(crate) fn bwd_after_cost(&self, node_idx: u32) -> i32 {
        match self.bwd_after.get(node_idx as usize) {
            Some(&(st, c)) if st == self.cur_bwd_stamp && c < INF => c,
            _ => INF,
        }
    }

    /// `compute_forward(lattice, span, conn)` の直後に呼ぶ。
    /// `fwd[u] + bwd_after[u] <= best_total + margin` を満たす全ノードについて
    /// 厳密な `bwd_after[u]` を計算し、`Some(best_total)` を返す（到達不能なら `None`）。
    pub(crate) fn compute_backward_pruned<L: LatticeView, C: ConnCost>(
        &mut self,
        lattice: &L,
        span: Span,
        conn: &mut C,
        margin: i32,
    ) -> Option<i32> {
        if span.begin >= span.end {
            return None;
        }
        let bwd_stamp = self.next_bwd_stamp(lattice.node_count());
        let fwd_stamp = self.cur_fwd_stamp;
        let max_pos = lattice
            .max_pos()
            .max(span.left_rid as usize + 1)
            .max(span.right_lid as usize + 1);
        self.ensure_rid_cap(max_pos);
        self.ensure_lid_cap(max_pos);

        // Terminal position: `bwd_after[u] = cost(u.rid, span.right_lid)`.
        let mut best_total = INF;
        {
            let r_stamp = self.next_rid_stamp();
            let fwd = &self.fwd[..];
            let bwd_after = &mut self.bwd_after[..];
            let rid_stamp = &mut self.rid_stamp[..];
            let rid_val = &mut self.rid_val[..];
            lattice.visit_end_nodes(span.end, |u_idx, u_rid| {
                let (st, fwd_c) = fwd[u_idx as usize];
                let r = u_rid as usize;
                let c = if rid_stamp[r] == r_stamp {
                    rid_val[r]
                } else {
                    let c = conn.cost(u_rid, span.right_lid).min(INF);
                    rid_stamp[r] = r_stamp;
                    rid_val[r] = c;
                    c
                };
                if st == fwd_stamp && fwd_c < INF && c < INF {
                    bwd_after[u_idx as usize] = (bwd_stamp, c);
                    best_total = best_total.min(sat_add(fwd_c, c));
                }
            });
        }
        if best_total >= INF {
            return None;
        }
        let threshold = sat_add(best_total, margin.max(0));

        for pos in ((span.begin + 1)..span.end).rev() {
            let l_stamp = self.next_lid_stamp();
            self.bwd_unique_lids.clear();
            {
                let fwd = &self.fwd[..];
                let bwd_after = &self.bwd_after[..];
                let lid_stamp = &mut self.lid_stamp[..];
                let lid_best = &mut self.lid_best[..];
                let bwd_unique_lids = &mut self.bwd_unique_lids;
                lattice.visit_begin_nodes(pos, |v_idx, v| {
                    if v.end > span.end {
                        return;
                    }
                    let (f_st, fwd_c) = fwd[v_idx as usize];
                    let (b_st, bwd_c) = bwd_after[v_idx as usize];
                    if f_st != fwd_stamp || fwd_c >= INF || b_st != bwd_stamp || bwd_c >= INF {
                        return;
                    }
                    if sat_add(fwd_c, bwd_c) > threshold {
                        return;
                    }
                    let v_bwd = sat_add(v.wcost, bwd_c);
                    let lid = v.lid as usize;
                    if lid_stamp[lid] == l_stamp {
                        let slot = lid_best[lid] as usize;
                        if v_bwd < bwd_unique_lids[slot].1 {
                            bwd_unique_lids[slot].1 = v_bwd;
                        }
                    } else {
                        lid_stamp[lid] = l_stamp;
                        lid_best[lid] = bwd_unique_lids.len() as i32;
                        bwd_unique_lids.push((v.lid, v_bwd));
                    }
                });
            }
            if self.bwd_unique_lids.is_empty() {
                continue;
            }

            let r_stamp = self.next_rid_stamp();
            self.bwd_unique_rids.clear();
            {
                let fwd = &self.fwd[..];
                let rid_stamp = &mut self.rid_stamp[..];
                let rid_val = &mut self.rid_val[..];
                let bwd_unique_rids = &mut self.bwd_unique_rids;
                lattice.visit_end_nodes(pos, |u_idx, u_rid| {
                    let (st, fwd_c) = fwd[u_idx as usize];
                    if st != fwd_stamp || fwd_c >= INF {
                        return;
                    }
                    let r = u_rid as usize;
                    if rid_stamp[r] != r_stamp {
                        rid_stamp[r] = r_stamp;
                        rid_val[r] = bwd_unique_rids.len() as i32;
                        bwd_unique_rids.push(u_rid);
                    }
                });
            }
            if self.bwd_unique_rids.is_empty() {
                continue;
            }

            let num_rids = self.bwd_unique_rids.len();
            if self.local_rid_best.len() < num_rids {
                self.local_rid_best.resize(num_rids, INF);
            }
            conn.relax_lids_row(
                &self.bwd_unique_rids,
                &self.bwd_unique_lids,
                &mut self.local_rid_best[..num_rids],
            );
            {
                let rid_val = &mut self.rid_val[..];
                for (&rid, &best) in self
                    .bwd_unique_rids
                    .iter()
                    .zip(&self.local_rid_best[..num_rids])
                {
                    rid_val[rid as usize] = best.min(INF);
                }
                let fwd = &self.fwd[..];
                let bwd_after = &mut self.bwd_after[..];
                lattice.visit_end_nodes(pos, |u_idx, u_rid| {
                    let (st, fwd_c) = fwd[u_idx as usize];
                    if st != fwd_stamp || fwd_c >= INF {
                        return;
                    }
                    let best = rid_val[u_rid as usize];
                    if best < INF {
                        bwd_after[u_idx as usize] = (bwd_stamp, best);
                    }
                });
            }
        }

        Some(best_total)
    }

    /// Best total cost over `span` using the `fwd` table left by the last
    /// [`Self::compute_forward`] call, without building any A* state.
    pub(crate) fn best_total_cost<L: LatticeView, C: ConnCost>(
        &mut self,
        lattice: &L,
        span: Span,
        conn: &mut C,
    ) -> Option<i32> {
        if span.begin >= span.end {
            return None;
        }
        let max_pos = lattice
            .max_pos()
            .max(span.left_rid as usize + 1)
            .max(span.right_lid as usize + 1);
        self.ensure_rid_cap(max_pos);
        let fwd_stamp = self.cur_fwd_stamp;
        let r_stamp = self.next_rid_stamp();
        let mut best = INF;
        {
            let fwd = &self.fwd[..];
            let rid_stamp = &mut self.rid_stamp[..];
            let rid_val = &mut self.rid_val[..];
            lattice.visit_end_nodes(span.end, |u_idx, u_rid| {
                let (st, fwd_c) = fwd[u_idx as usize];
                if st != fwd_stamp || fwd_c >= INF {
                    return;
                }
                let r = u_rid as usize;
                let c = if rid_stamp[r] == r_stamp {
                    rid_val[r]
                } else {
                    let c = conn.cost(u_rid, span.right_lid).min(INF);
                    rid_stamp[r] = r_stamp;
                    rid_val[r] = c;
                    c
                };
                if c < INF {
                    best = best.min(sat_add(fwd_c, c));
                }
            });
        }
        (best < INF).then_some(best)
    }

    /// Best total cost and its node path over `span`, using the `fwd` table left
    /// by the last [`Self::compute_forward`] call without building any A* state.
    /// Ties on `fwd + conn` are broken by the smaller node index, matching the
    /// `GroupMember`/`RankedGroup` order used by the A* search.
    pub(crate) fn best_path_1best<L: LatticeView, C: ConnCost>(
        &mut self,
        lattice: &L,
        span: Span,
        conn: &mut C,
        out_nodes: &mut Vec<u32>,
    ) -> Option<i32> {
        out_nodes.clear();
        if span.begin >= span.end {
            return None;
        }
        let max_pos = lattice
            .max_pos()
            .max(span.left_rid as usize + 1)
            .max(span.right_lid as usize + 1);
        self.ensure_rid_cap(max_pos);
        let fwd_stamp = self.cur_fwd_stamp;

        let mut best_total = INF;
        let mut best_u = u32::MAX;
        {
            let r_stamp = self.next_rid_stamp();
            let fwd = &self.fwd[..];
            let rid_stamp = &mut self.rid_stamp[..];
            let rid_val = &mut self.rid_val[..];
            lattice.visit_end_nodes(span.end, |u_idx, u_rid| {
                let (st, fwd_c) = fwd[u_idx as usize];
                if st != fwd_stamp || fwd_c >= INF {
                    return;
                }
                let r = u_rid as usize;
                let c = if rid_stamp[r] == r_stamp {
                    rid_val[r]
                } else {
                    let c = conn.cost(u_rid, span.right_lid).min(INF);
                    rid_stamp[r] = r_stamp;
                    rid_val[r] = c;
                    c
                };
                if c >= INF {
                    return;
                }
                let total = sat_add(fwd_c, c);
                if total < INF && (total < best_total || (total == best_total && u_idx < best_u)) {
                    best_total = total;
                    best_u = u_idx;
                }
            });
        }
        if best_total >= INF {
            return None;
        }

        let mut cur = best_u;
        loop {
            out_nodes.push(cur);
            let meta = lattice.node_meta(cur);
            if meta.begin == span.begin {
                break;
            }
            let r_stamp = self.next_rid_stamp();
            let mut best_prev = INF;
            let mut best_prev_u = u32::MAX;
            {
                let fwd = &self.fwd[..];
                let rid_stamp = &mut self.rid_stamp[..];
                let rid_val = &mut self.rid_val[..];
                lattice.visit_end_nodes(meta.begin, |u_idx, u_rid| {
                    let (st, fwd_c) = fwd[u_idx as usize];
                    if st != fwd_stamp || fwd_c >= INF {
                        return;
                    }
                    let r = u_rid as usize;
                    let c = if rid_stamp[r] == r_stamp {
                        rid_val[r]
                    } else {
                        let c = conn.cost(u_rid, meta.lid).min(INF);
                        rid_stamp[r] = r_stamp;
                        rid_val[r] = c;
                        c
                    };
                    if c >= INF {
                        return;
                    }
                    let total = sat_add(fwd_c, c);
                    if total < INF
                        && (total < best_prev || (total == best_prev && u_idx < best_prev_u))
                    {
                        best_prev = total;
                        best_prev_u = u_idx;
                    }
                });
            }
            if best_prev_u == u32::MAX {
                out_nodes.clear();
                return None;
            }
            cur = best_prev_u;
        }
        out_nodes.reverse();
        Some(best_total)
    }

    #[inline]
    fn ensure_group_sorted_at(&mut self, group_id: u32, member_pos: u32) {
        let g = &mut self.rid_groups[group_id as usize];
        if member_pos < g.sorted_end {
            return;
        }
        self.sort_group_chunk(group_id);
    }

    #[cold]
    #[inline(never)]
    fn sort_group_chunk(&mut self, group_id: u32) {
        let g = &mut self.rid_groups[group_id as usize];
        let slice = &mut self.group_members[g.sorted_end as usize..g.end as usize];
        if slice.len() <= 2 {
            if slice.len() == 2 && slice[1].key < slice[0].key {
                slice.swap(0, 1);
            }
            g.sorted_end = g.end;
            return;
        }
        // First lazy pull after min0: extract next 2 mins in one linear scan (avoid pdqselect).
        if g.sorted_end == g.start + 1 {
            let mut m0 = 0usize;
            let mut m1 = 1usize;
            if slice[1].key < slice[0].key {
                m0 = 1;
                m1 = 0;
            }
            let mut k0 = slice[m0].key;
            let mut k1 = slice[m1].key;
            for (i, e) in slice.iter().enumerate().skip(2) {
                if e.key < k0 {
                    k1 = k0;
                    m1 = m0;
                    k0 = e.key;
                    m0 = i;
                } else if e.key < k1 {
                    k1 = e.key;
                    m1 = i;
                }
            }
            if m0 != 0 {
                slice.swap(0, m0);
                if m1 == 0 {
                    m1 = m0;
                }
            }
            if m1 != 1 {
                slice.swap(1, m1);
            }
            g.sorted_end += 2;
            return;
        }
        const CHUNK: usize = 6;
        if slice.len() > CHUNK + 4 {
            let (head, _, _) = slice.select_nth_unstable_by_key(CHUNK, |m| m.key);
            head.sort_unstable_by_key(|m| m.key);
            g.sorted_end += (CHUNK + 1) as u32;
        } else {
            slice.sort_unstable_by_key(|m| m.key);
            g.sorted_end = g.end;
        }
    }

    #[inline]
    fn ensure_ranked_sorted_at(&mut self, list_id: u32, ranked_pos: u32) {
        let list = &mut self.ranked_lists[list_id as usize];
        if ranked_pos < list.sorted_end {
            return;
        }
        self.sort_ranked_chunk(list_id);
    }

    #[cold]
    #[inline(never)]
    fn sort_ranked_chunk(&mut self, list_id: u32) {
        let list = &mut self.ranked_lists[list_id as usize];
        let slice = &mut self.ranked_pool[list.sorted_end as usize..list.end as usize];
        if slice.len() <= 2 {
            if slice.len() == 2 && slice[1].key < slice[0].key {
                slice.swap(0, 1);
            }
            list.sorted_end = list.end;
            return;
        }
        // First lazy pull after top-2: extract next 2 mins in one linear scan (avoid pdqselect).
        if list.sorted_end == list.start + 2 {
            let mut m0 = 0usize;
            let mut m1 = 1usize;
            if slice[1].key < slice[0].key {
                m0 = 1;
                m1 = 0;
            }
            let mut k0 = slice[m0].key;
            let mut k1 = slice[m1].key;
            for (i, e) in slice.iter().enumerate().skip(2) {
                if e.key < k0 {
                    k1 = k0;
                    m1 = m0;
                    k0 = e.key;
                    m0 = i;
                } else if e.key < k1 {
                    k1 = e.key;
                    m1 = i;
                }
            }
            if m0 != 0 {
                slice.swap(0, m0);
                if m1 == 0 {
                    m1 = m0;
                }
            }
            if m1 != 1 {
                slice.swap(1, m1);
            }
            list.sorted_end += 2;
            return;
        }
        const CHUNK: usize = 6;
        if slice.len() > CHUNK + 4 {
            let (head, _, _) = slice.select_nth_unstable_by_key(CHUNK, |e| e.key);
            head.sort_unstable_by_key(|e| e.key);
            list.sorted_end += (CHUNK + 1) as u32;
        } else {
            slice.sort_unstable_by_key(|e| e.key);
            list.sorted_end = list.end;
        }
    }

    /// Lazily partitions valid `end_nodes(pos)` by `rid` ONCE per `pos`, placing each group's
    /// top 2 lowest-`fwd` members first.
    fn get_or_build_pos_groups<L: LatticeView>(&mut self, lattice: &L, pos: usize) -> (u32, u32) {
        self.ensure_pos_cap(pos);
        if self.pos_groups_stamp[pos] == self.cur_pos_groups_stamp {
            return self.pos_groups_range[pos];
        }
        let fwd_stamp = self.cur_fwd_stamp;
        let r_stamp = self.next_rid_stamp();
        self.tmp_rid_counts.clear();
        self.tmp_valid_groups.clear();
        self.tmp_valid_members.clear();

        {
            let fwd = &self.fwd[..];
            let rid_stamp = &mut self.rid_stamp[..];
            let rid_val = &mut self.rid_val[..];
            let tmp_rid_counts = &mut self.tmp_rid_counts;
            let tmp_valid_groups = &mut self.tmp_valid_groups;
            let tmp_valid_members = &mut self.tmp_valid_members;
            lattice.visit_end_nodes(pos, |u_idx, u_rid| {
                let (u_st, u_cost) = fwd[u_idx as usize];
                if u_st != fwd_stamp || u_cost >= INF {
                    return;
                }
                let r = u_rid as usize;
                let local_g = if rid_stamp[r] == r_stamp {
                    let slot = rid_val[r] as usize;
                    tmp_rid_counts[slot].1 += 1;
                    slot as u16
                } else {
                    let slot = tmp_rid_counts.len();
                    rid_stamp[r] = r_stamp;
                    rid_val[r] = slot as i32;
                    tmp_rid_counts.push((u_rid, 1));
                    slot as u16
                };
                tmp_valid_groups.push(local_g);
                tmp_valid_members.push(GroupMember::new(u_cost, u_idx));
            });
        }

        let rg_start = self.rid_groups.len() as u32;
        if !self.tmp_valid_members.is_empty() {
            let mem_base = self.group_members_len;
            let mem_needed = mem_base + self.tmp_valid_members.len();
            if self.group_members.len() < mem_needed {
                self.group_members
                    .resize(mem_needed, GroupMember { key: u64::MAX });
            }
            self.group_members_len = mem_needed;

            // Prefix-sum counts into group write cursors.
            let mut cursor = mem_base as u32;
            self.rid_groups.reserve(self.tmp_rid_counts.len());
            for &(rid, count) in &self.tmp_rid_counts {
                self.rid_groups.push(RidGroup {
                    rid,
                    start: cursor,
                    end: cursor + count,
                    sorted_end: cursor,
                    min_fwd: INF,
                    first_u: 0,
                });
                cursor += count;
            }
            let rg_end = self.rid_groups.len() as u32;

            // Scatter members into their contiguous `RidGroup` slices, keeping the minimum
            // member at `g.start` on the fly (zero extra scan over groups).
            let rgs = &mut self.rid_groups[rg_start as usize..rg_end as usize];
            let members = &mut self.group_members[..mem_needed];
            for (&local_g, &member) in self
                .tmp_valid_groups
                .iter()
                .zip(self.tmp_valid_members.iter())
            {
                let g = &mut rgs[local_g as usize];
                let dst = g.sorted_end as usize;
                g.sorted_end = (dst + 1) as u32;
                let s = g.start as usize;
                if dst == s {
                    members[s] = member;
                    g.min_fwd = member.fwd_cost();
                    g.first_u = member.u_idx();
                } else if member.key < members[s].key {
                    members[dst] = members[s];
                    members[s] = member;
                    g.min_fwd = member.fwd_cost();
                    g.first_u = member.u_idx();
                } else {
                    members[dst] = member;
                }
            }

            // Only the minimum element at `g.start` is sorted so far; remaining members
            // are sorted lazily only if a group's 1st member is actually popped by A*.
            for g in rgs {
                g.sorted_end = g.start + 1;
            }

            self.pos_groups_stamp[pos] = self.cur_pos_groups_stamp;
            self.pos_groups_range[pos] = (rg_start, rg_end);
            (rg_start, rg_end)
        } else {
            self.pos_groups_stamp[pos] = self.cur_pos_groups_stamp;
            self.pos_groups_range[pos] = (rg_start, rg_start);
            (rg_start, rg_start)
        }
    }

    fn build_ranked_list<L: LatticeView, C: ConnCost>(
        &mut self,
        lattice: &L,
        pos: usize,
        lid: u16,
        conn: &mut C,
        clamp_inf: bool,
    ) -> u32 {
        let (rg_start, rg_end) = self.get_or_build_pos_groups(lattice, pos);
        let start = self.ranked_pool.len();
        self.ranked_pool.reserve((rg_end - rg_start) as usize);
        let (min0_idx, mut min1_idx) = conn.fill_ranked_groups(
            &self.rid_groups[rg_start as usize..rg_end as usize],
            rg_start,
            lid,
            clamp_inf,
            &mut self.ranked_pool,
        );

        let end = self.ranked_pool.len();
        let len = end - start;
        let sorted_end = if len <= 1 {
            end as u32
        } else {
            if min0_idx != start {
                self.ranked_pool.swap(start, min0_idx);
                if min1_idx == start {
                    min1_idx = min0_idx;
                }
            }
            if min1_idx != start + 1 {
                self.ranked_pool.swap(start + 1, min1_idx);
            }
            (start + 2) as u32
        };

        let list_id = self.ranked_lists.len() as u32;
        self.ranked_lists.push(RankedList {
            start: start as u32,
            end: end as u32,
            sorted_end,
        });
        list_id
    }

    /// Initializes the lazy backward A* search over `span` using the current `fwd` table
    /// and the `RidGroup`s already populated by [`Self::compute_forward`].
    pub fn init_astar<L: LatticeView, C: ConnCost>(
        &mut self,
        lattice: &L,
        span: Span,
        conn: &mut C,
    ) {
        self.states.clear();
        self.heap.clear();
        self.pops = 0;

        let list_id = self.build_ranked_list(lattice, span.end, span.right_lid, conn, true);
        let list = self.ranked_lists[list_id as usize];

        if list.start < list.end {
            let rg0 = self.ranked_pool[list.start as usize];
            let g0 = self.rid_groups[rg0.group_id as usize];
            let m0 = self.group_members[g0.start as usize];
            let u0 = m0.u_idx();
            let prio0 = sat_add(m0.fwd_cost(), rg0.conn);
            self.states.push(AStarState {
                node: u0,
                g_plus_wcost: sat_add(rg0.conn, lattice.node_wcost(u0)),
                next: u32::MAX,
                ranked_list_id: list_id,
                ranked_pos: list.start,
                member_pos: g0.start,
            });
            self.heap.push(pack_heap_item(prio0, 0));
        }
    }

    #[inline]
    fn get_or_build_preds<L: LatticeView, C: ConnCost>(
        &mut self,
        lattice: &L,
        pos: usize,
        lid: u16,
        conn: &mut C,
    ) -> u32 {
        let key = ((pos as u64) << 16) | u64::from(lid);
        if let Some(&list_id) = self.pred_cache.get(&key) {
            return list_id;
        }
        let list_id = self.build_ranked_list(lattice, pos, lid, conn, false);
        self.pred_cache.insert(key, list_id);
        list_id
    }

    /// Pops the next cheapest path, writing its node indices into `out_nodes` and returning its cost.
    pub fn next_path_into<L: LatticeView, C: ConnCost>(
        &mut self,
        lattice: &L,
        span: Span,
        conn: &mut C,
        out_nodes: &mut Vec<u32>,
    ) -> Option<i32> {
        let first_item = self.heap.pop()?;
        let (mut priority, mut s_idx) = unpack_heap_item(first_item);
        loop {
            self.pops += 1;
            if self.pops > MAX_POPS {
                return None;
            }
            let s = self.states[s_idx as usize];
            let v_idx = s.node;
            let base_g = s.g_plus_wcost;

            // 0. Lazily push the next homophone sharing `(begin, end, lid, rid)` with `v_idx`.
            if let Some((next_h, delta)) = lattice.next_homophone(v_idx) {
                let sib_prio = sat_add(priority, delta);
                if sib_prio < INF {
                    let new_idx = self.states.len() as u32;
                    self.states.push(AStarState {
                        node: next_h,
                        g_plus_wcost: sat_add(base_g, delta),
                        next: s.next,
                        ranked_list_id: u32::MAX,
                        ranked_pos: 0,
                        member_pos: 0,
                    });
                    self.heap.push(pack_heap_item(sib_prio, new_idx));
                }
            }

            if s.ranked_list_id != u32::MAX {
                let rg = self.ranked_pool[s.ranked_pos as usize];
                let group = self.rid_groups[rg.group_id as usize];
                let parent_base_g = if s.next == u32::MAX {
                    0
                } else {
                    self.states[s.next as usize].g_plus_wcost
                };

                // 1. Lazily push the next member within the same `RidGroup`.
                let next_member = s.member_pos + 1;
                if next_member < group.end {
                    self.ensure_group_sorted_at(rg.group_id, next_member);
                    let m = self.group_members[next_member as usize];
                    let sib_g = if s.next == u32::MAX {
                        rg.conn
                    } else {
                        sat_add(parent_base_g, rg.conn)
                    };
                    if sib_g < INF {
                        let sib_prio = sat_add(m.fwd_cost(), sib_g);
                        if sib_prio < INF {
                            let sib_u = m.u_idx();
                            let new_idx = self.states.len() as u32;
                            self.states.push(AStarState {
                                node: sib_u,
                                g_plus_wcost: sat_add(sib_g, lattice.node_wcost(sib_u)),
                                next: s.next,
                                ranked_list_id: s.ranked_list_id,
                                ranked_pos: s.ranked_pos,
                                member_pos: next_member,
                            });
                            self.heap.push(pack_heap_item(sib_prio, new_idx));
                        }
                    }
                }

                // 2. If `s` was the first member of its `RidGroup`, lazily push the first
                //    member of the next valid `RidGroup` in this `(pos, lid)` ranked list.
                if s.member_pos == group.start {
                    let ranked_end = self.ranked_lists[s.ranked_list_id as usize].end;
                    let mut next_rp = s.ranked_pos + 1;
                    while next_rp < ranked_end {
                        self.ensure_ranked_sorted_at(s.ranked_list_id, next_rp);
                        let nrg = self.ranked_pool[next_rp as usize];
                        let sib_g = if s.next == u32::MAX {
                            nrg.conn
                        } else {
                            sat_add(parent_base_g, nrg.conn)
                        };
                        if sib_g < INF {
                            let ng = self.rid_groups[nrg.group_id as usize];
                            let m0 = self.group_members[ng.start as usize];
                            let sib_prio = sat_add(m0.fwd_cost(), sib_g);
                            if sib_prio < INF {
                                let sib_u = m0.u_idx();
                                let new_idx = self.states.len() as u32;
                                self.states.push(AStarState {
                                    node: sib_u,
                                    g_plus_wcost: sat_add(sib_g, lattice.node_wcost(sib_u)),
                                    next: s.next,
                                    ranked_list_id: s.ranked_list_id,
                                    ranked_pos: next_rp,
                                    member_pos: ng.start,
                                });
                                self.heap.push(pack_heap_item(sib_prio, new_idx));
                                break;
                            }
                        }
                        next_rp += 1;
                    }
                }
            }

            // 3. Check if we reached the beginning of `span`.
            let v = lattice.node_meta(v_idx);
            if v.begin == span.begin {
                out_nodes.clear();
                let mut cur = s_idx;
                while cur != u32::MAX {
                    let st = self.states[cur as usize];
                    out_nodes.push(st.node);
                    cur = st.next;
                }
                return Some(priority);
            }

            // 4. Expand `v` backwards into the first valid `RidGroup` for `(v.begin, v.lid)`.
            //    Because exact forward DP gives `prio2 == priority` for the best predecessor,
            //    if the child strictly beats the heap top we bypass `heap.push` + `heap.pop`.
            if base_g < INF {
                let list_id = self.get_or_build_preds(lattice, v.begin, v.lid, conn);
                let list = self.ranked_lists[list_id as usize];
                let mut rp = list.start;
                let mut bypassed = false;
                while rp < list.end {
                    self.ensure_ranked_sorted_at(list_id, rp);
                    let nrg = self.ranked_pool[rp as usize];
                    let g2 = sat_add(base_g, nrg.conn);
                    if g2 < INF {
                        let ng = self.rid_groups[nrg.group_id as usize];
                        let m0 = self.group_members[ng.start as usize];
                        let prio2 = sat_add(m0.fwd_cost(), g2);
                        if prio2 < INF {
                            let pred_u = m0.u_idx();
                            let new_idx = self.states.len() as u32;
                            self.states.push(AStarState {
                                node: pred_u,
                                g_plus_wcost: sat_add(g2, lattice.node_wcost(pred_u)),
                                next: s_idx,
                                ranked_list_id: list_id,
                                ranked_pos: rp,
                                member_pos: ng.start,
                            });
                            let child_item = pack_heap_item(prio2, new_idx);
                            if self.heap.peek().is_none_or(|top| child_item > top) {
                                priority = prio2;
                                s_idx = new_idx;
                                bypassed = true;
                            } else {
                                // `child_item <= top`, so fuse `heap.push(child_item)` + `heap.pop()`.
                                let next_item = self.heap.replace_root(child_item);
                                let (p, idx) = unpack_heap_item(next_item);
                                priority = p;
                                s_idx = idx;
                                bypassed = true;
                            }
                            break;
                        }
                    }
                    rp += 1;
                }
                if bypassed {
                    continue;
                }
            }

            let next_item = self.heap.pop()?;
            let (p, idx) = unpack_heap_item(next_item);
            priority = p;
            s_idx = idx;
        }
    }
}

/// コストの小さい順に最大 n 本の経路を返す。範囲が空（begin >= end）や到達不能なら空の Vec。
/// conn(rid, lid) は「前の単語の rid」と「次の単語の lid」の連接コスト。
pub fn nbest<F: Fn(u16, u16) -> i32>(
    lattice: &Lattice,
    span: Span,
    n: usize,
    conn: &F,
) -> Vec<Path> {
    if n == 0 || span.begin >= span.end || span.end > lattice.len() {
        return Vec::new();
    }

    let mut scratch = ViterbiScratch::default();
    let mut conn_wrapper = FnConn(conn);
    scratch.compute_forward(lattice, span, &mut conn_wrapper);
    scratch.init_astar(lattice, span, &mut conn_wrapper);

    let mut results = Vec::with_capacity(n.min(64));
    let mut nodes_buf = Vec::new();
    while results.len() < n {
        let Some(cost) = scratch.next_path_into(lattice, span, &mut conn_wrapper, &mut nodes_buf)
        else {
            break;
        };
        results.push(Path {
            nodes: nodes_buf.clone(),
            cost,
        });
    }
    results
}

/// nbest(lattice, span, 1, conn) の先頭。無ければ None。
pub fn best_path<F: Fn(u16, u16) -> i32>(lattice: &Lattice, span: Span, conn: &F) -> Option<Path> {
    nbest(lattice, span, 1, conn).into_iter().next()
}

/// Pass-1 pruning support: runs the forward pass and the pruned backward pass over
/// `span`, returning `(best_total, through)` where `through[i]` is
/// `fwd_cost(i) + bwd_after_cost(i)` (`INF` when node `i` is pruned or unreachable).
pub fn pruned_through_costs<F: Fn(u16, u16) -> i32>(
    lattice: &Lattice,
    span: Span,
    conn: &F,
    margin: i32,
) -> Option<(i32, Vec<i32>)> {
    let mut scratch = ViterbiScratch::default();
    let mut conn_wrapper = FnConn(conn);
    scratch.compute_forward(lattice, span, &mut conn_wrapper);
    let best_total = scratch.compute_backward_pruned(lattice, span, &mut conn_wrapper, margin)?;
    let through = (0..lattice.node_count() as u32)
        .map(|idx| sat_add(scratch.fwd_cost(idx), scratch.bwd_after_cost(idx)))
        .collect();
    Some((best_total, through))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lattice::{Node, NodeSource};

    fn node(begin: usize, end: usize, lid: u16, rid: u16, wcost: i32, surface: &str) -> Node {
        Node {
            begin,
            end,
            lid,
            rid,
            wcost,
            surface: surface.to_string(),
            source: NodeSource::Unknown,
        }
    }

    fn base_lattice() -> Lattice {
        let nodes = vec![
            node(0, 1, 1, 1, 10, "あ"),
            node(1, 3, 1, 1, 10, "いう"),
            node(1, 2, 1, 1, 6, "い"),
            node(2, 3, 1, 1, 5, "う"),
            node(0, 3, 1, 1, 40, "あいう"),
        ];
        Lattice::from_nodes("あいう", nodes)
    }

    #[test]
    fn nbest_orders_by_cost() {
        let l = base_lattice();
        let conn = |_, _| 0;
        let paths = nbest(&l, Span::whole(&l), 10, &conn);
        assert_eq!(paths.len(), 3);
        assert_eq!(paths[0].nodes, vec![0, 1]);
        assert_eq!(paths[0].cost, 20);
        assert_eq!(paths[0].surface(&l), "あいう");
        assert_eq!(paths[1].nodes, vec![0, 2, 3]);
        assert_eq!(paths[1].cost, 21);
        assert_eq!(paths[1].surface(&l), "あいう");
        assert_eq!(paths[2].nodes, vec![4]);
        assert_eq!(paths[2].cost, 40);
        assert_eq!(paths[2].surface(&l), "あいう");
    }

    #[test]
    fn connection_cost_changes_order() {
        let nodes = vec![
            node(0, 1, 1, 1, 10, "あ"),
            node(1, 3, 1, 1, 10, "いう"),
            node(1, 2, 1, 1, 6, "い"),
            node(2, 3, 2, 1, 5, "う"),
            node(0, 3, 1, 1, 40, "あいう"),
        ];
        let l = Lattice::from_nodes("あいう", nodes);
        let conn = |r, l| if r == 1 && l == 2 { 100 } else { 0 };
        let paths = nbest(&l, Span::whole(&l), 10, &conn);
        let costs: Vec<i32> = paths.iter().map(|p| p.cost).collect();
        assert_eq!(costs, vec![20, 40, 121]);
    }

    #[test]
    fn span_with_context() {
        let l = base_lattice();
        let conn = |r, l| {
            if r == 7 {
                1000
            } else if l == 9 {
                500
            } else {
                0
            }
        };
        let span = Span {
            begin: 1,
            end: 3,
            left_rid: 7,
            right_lid: 9,
        };
        let paths = nbest(&l, span, 10, &conn);
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0].nodes, vec![1]);
        assert_eq!(paths[0].cost, 1510);
        assert_eq!(paths[1].nodes, vec![2, 3]);
        assert_eq!(paths[1].cost, 1511);
    }

    #[test]
    fn n_limits_results() {
        let l = base_lattice();
        let conn = |_, _| 0;
        let paths = nbest(&l, Span::whole(&l), 2, &conn);
        assert_eq!(paths.len(), 2);
        let empty = nbest(&l, Span::whole(&l), 0, &conn);
        assert!(empty.is_empty());
    }

    #[test]
    fn best_path_matches_first() {
        let l = base_lattice();
        let conn = |_, _| 0;
        let best = best_path(&l, Span::whole(&l), &conn);
        assert_eq!(
            best,
            Some(Path {
                nodes: vec![0, 1],
                cost: 20,
            })
        );
    }

    #[test]
    fn unreachable_returns_empty() {
        let nodes = vec![node(0, 1, 1, 1, 10, "あ"), node(2, 3, 1, 1, 5, "う")];
        let l = Lattice::from_nodes("あいう", nodes);
        let conn = |_, _| 0;
        assert!(nbest(&l, Span::whole(&l), 10, &conn).is_empty());
        assert!(best_path(&l, Span::whole(&l), &conn).is_none());
    }

    #[test]
    fn empty_span_returns_empty() {
        let l = base_lattice();
        let conn = |_, _| 0;
        let span = Span {
            begin: 2,
            end: 2,
            left_rid: 0,
            right_lid: 0,
        };
        assert!(nbest(&l, span, 10, &conn).is_empty());
    }

    #[test]
    fn path_surface() {
        let l = base_lattice();
        let conn = |_, _| 0;
        let best = best_path(&l, Span::whole(&l), &conn).expect("best path should exist");
        assert_eq!(best.surface(&l), "あいう");
    }

    #[test]
    fn many_paths_terminate() {
        let reading = "ああああああああああああああああああああ";
        assert_eq!(reading.chars().count(), 20);
        let mut nodes = Vec::with_capacity(40);
        for i in 0..20 {
            nodes.push(node(i, i + 1, 1, 1, 10, "あ"));
            nodes.push(node(i, i + 1, 1, 1, 11, "ア"));
        }
        let l = Lattice::from_nodes(reading, nodes);
        let conn = |_, _| 0;
        let paths = nbest(&l, Span::whole(&l), 50, &conn);
        assert_eq!(paths.len(), 50);
        assert_eq!(paths[0].cost, 200);
        for w in paths.windows(2) {
            assert!(w[0].cost <= w[1].cost);
        }
    }

    /// Enumerates every complete path over `span` and records, for each node, the
    /// minimum total cost of a complete path that contains it (`INF` if none).
    struct PathEnumerator<'a, F> {
        lattice: &'a Lattice,
        span: Span,
        conn: &'a F,
        through: Vec<i32>,
        best: i32,
    }

    impl<'a, F: Fn(u16, u16) -> i32> PathEnumerator<'a, F> {
        fn new(lattice: &'a Lattice, span: Span, conn: &'a F) -> Self {
            PathEnumerator {
                lattice,
                span,
                conn,
                through: vec![INF; lattice.node_count()],
                best: INF,
            }
        }

        fn dfs(&mut self, pos: usize, cur_rid: u16, cost: i32, path: &mut Vec<u32>) {
            for &idx in self.lattice.begin_nodes(pos) {
                let n = self.lattice.node(idx);
                let (end, lid, rid, wcost) = (n.end, n.lid, n.rid, n.wcost);
                if end > self.span.end {
                    continue;
                }
                let prefix = sat_add(sat_add(cost, (self.conn)(cur_rid, lid)), wcost);
                path.push(idx);
                if end == self.span.end {
                    let total = sat_add(prefix, (self.conn)(rid, self.span.right_lid));
                    if total < self.best {
                        self.best = total;
                    }
                    for &path_idx in path.iter() {
                        let slot = &mut self.through[path_idx as usize];
                        if total < *slot {
                            *slot = total;
                        }
                    }
                } else {
                    self.dfs(end, rid, prefix, path);
                }
                path.pop();
            }
        }

        fn run(mut self) -> (i32, Vec<i32>) {
            let mut path = Vec::new();
            self.dfs(self.span.begin, self.span.left_rid, 0, &mut path);
            (self.best, self.through)
        }
    }

    fn check_pruned_backward<F: Fn(u16, u16) -> i32>(
        lattice: &Lattice,
        span: Span,
        conn: &F,
        margins: &[i32],
    ) {
        let (best_true, through) = PathEnumerator::new(lattice, span, conn).run();
        let expected_best = (best_true < INF).then_some(best_true);
        for &margin in margins {
            let mut scratch = ViterbiScratch::default();
            let mut conn_wrapper = FnConn(conn);
            scratch.compute_forward(lattice, span, &mut conn_wrapper);
            let best = scratch.compute_backward_pruned(lattice, span, &mut conn_wrapper, margin);
            assert_eq!(best, expected_best, "margin={margin}");
            let Some(best) = best else {
                continue;
            };
            let threshold = sat_add(best, margin.max(0));
            for idx in 0..lattice.node_count() as u32 {
                let expected = through[idx as usize];
                if expected < INF && expected <= threshold {
                    let actual = sat_add(scratch.fwd_cost(idx), scratch.bwd_after_cost(idx));
                    assert_eq!(
                        actual, expected,
                        "node {idx} margin {margin} fwd+bwd should equal true through cost"
                    );
                }
            }
        }
    }

    fn branching_lattice() -> Lattice {
        let nodes = vec![
            node(0, 2, 1, 1, 20, "あい"),
            node(0, 3, 2, 2, 18, "あいう"),
            node(0, 5, 1, 1, 90, "あいうえお"),
            node(1, 2, 2, 3, 5, "い"),
            node(1, 4, 1, 1, 3, "いうえ"),
            node(2, 3, 2, 1, 6, "う"),
            node(2, 4, 1, 2, 7, "うえ"),
            node(2, 5, 2, 3, 11, "うえお"),
            node(3, 4, 1, 1, 4, "え"),
            node(3, 5, 2, 2, 8, "えお"),
            node(4, 5, 1, 3, 9, "お"),
            node(0, 2, 2, 2, 25, "あい"),
            node(3, 4, 2, 3, 2, "え"),
            node(2, 3, 1, 2, 3, "う"),
            node(4, 5, 1, 1, 1, "お"),
        ];
        Lattice::from_nodes("あいうえお", nodes)
    }

    #[test]
    fn backward_pruned_matches_enumerated_paths() {
        let l = branching_lattice();
        let conn = |rid: u16, lid: u16| -> i32 {
            (i32::from(rid) * 13 + i32::from(lid) * 7) % 17 + if rid == lid { 3 } else { 0 }
        };
        let (best, through) = PathEnumerator::new(&l, Span::whole(&l), &conn).run();
        assert!(best < INF);
        // Nodes starting at position 1 have no predecessor, so they are unreachable.
        assert_eq!(through[3], INF);
        assert_eq!(through[4], INF);
        check_pruned_backward(&l, Span::whole(&l), &conn, &[0, 10, 1000]);
    }

    #[test]
    fn backward_pruned_negative_and_partial_span() {
        let conn = |rid: u16, lid: u16| -> i32 {
            match (rid, lid) {
                (0, 0) => -5,
                (1, 2) => -15,
                (2, 1) => -8,
                (3, 3) => -20,
                _ => (i32::from(rid) * 5 + i32::from(lid) * 3) % 7 - 3,
            }
        };

        let l = branching_lattice();
        check_pruned_backward(&l, Span::whole(&l), &conn, &[0, 10, 1000]);

        let nodes = vec![
            node(0, 1, 1, 1, 10, "あ"),
            node(1, 2, 2, 1, 6, "い"),
            node(1, 3, 1, 2, 7, "いう"),
            node(2, 3, 2, 3, 5, "う"),
            node(3, 4, 1, 2, 8, "え"),
            node(2, 4, 2, 1, 9, "うえ"),
            node(3, 5, 1, 1, 4, "えお"),
            node(4, 5, 2, 2, 3, "お"),
        ];
        let partial = Lattice::from_nodes("あいうえお", nodes);
        let span = Span {
            begin: 1,
            end: 4,
            left_rid: 7,
            right_lid: 9,
        };
        check_pruned_backward(&partial, span, &conn, &[0, 10, 1000]);
    }

    /// `best_total_cost` / `best_path_1best` must agree with the first result of
    /// the lazy A* search, both in cost and in the node column.
    fn check_1best_matches_astar<F: Fn(u16, u16) -> i32>(lattice: &Lattice, span: Span, conn: &F) {
        let mut astar_scratch = ViterbiScratch::default();
        let mut astar_conn = FnConn(conn);
        astar_scratch.compute_forward(lattice, span, &mut astar_conn);
        astar_scratch.init_astar(lattice, span, &mut astar_conn);
        let mut expected_nodes = Vec::new();
        let expected =
            astar_scratch.next_path_into(lattice, span, &mut astar_conn, &mut expected_nodes);

        let mut scratch = ViterbiScratch::default();
        let mut conn_wrapper = FnConn(conn);
        scratch.compute_forward(lattice, span, &mut conn_wrapper);
        let total = scratch.best_total_cost(lattice, span, &mut conn_wrapper);
        let mut nodes = Vec::new();
        let path = scratch.best_path_1best(lattice, span, &mut conn_wrapper, &mut nodes);

        assert_eq!(total, expected);
        assert_eq!(path, expected);
        if expected.is_some() {
            assert_eq!(nodes, expected_nodes);
        } else {
            assert!(nodes.is_empty());
        }
    }

    #[test]
    fn best_1best_matches_astar_single_node() {
        let nodes = vec![node(0, 2, 1, 1, 10, "あい")];
        let l = Lattice::from_nodes("あい", nodes);
        check_1best_matches_astar(&l, Span::whole(&l), &|_, _| 0);
        check_1best_matches_astar(&l, Span::whole(&l), &|rid, lid| {
            i32::from(rid) * 3 + i32::from(lid) * 5 - 7
        });
    }

    #[test]
    fn best_1best_matches_astar_multiple_nodes() {
        let l = base_lattice();
        check_1best_matches_astar(&l, Span::whole(&l), &|_, _| 0);
        check_1best_matches_astar(&l, Span::whole(&l), &|rid, lid| {
            if rid == 1 && lid == 2 { 100 } else { 0 }
        });
        let branching = branching_lattice();
        check_1best_matches_astar(&branching, Span::whole(&branching), &|rid, lid| {
            (i32::from(rid) * 13 + i32::from(lid) * 7) % 17 + if rid == lid { 3 } else { 0 }
        });
    }

    #[test]
    fn best_1best_matches_astar_cost_ties() {
        // Two whole-span nodes with the same total cost: the smaller node index
        // must win.
        let nodes = vec![node(0, 2, 1, 1, 10, "あい"), node(0, 2, 2, 2, 10, "あい")];
        let l = Lattice::from_nodes("あい", nodes);
        check_1best_matches_astar(&l, Span::whole(&l), &|_, _| 0);

        // Two nodes ending at the same position with the same rid and cost: the
        // smaller node index must win.
        let nodes = vec![
            node(0, 1, 1, 1, 10, "あ"),
            node(0, 1, 1, 1, 10, "あ"),
            node(1, 2, 1, 1, 5, "い"),
        ];
        let l = Lattice::from_nodes("あい", nodes);
        check_1best_matches_astar(&l, Span::whole(&l), &|_, _| 0);
    }

    #[test]
    fn best_1best_matches_astar_unreachable_and_empty() {
        let nodes = vec![node(0, 1, 1, 1, 10, "あ"), node(2, 3, 1, 1, 5, "う")];
        let l = Lattice::from_nodes("あいう", nodes);
        check_1best_matches_astar(&l, Span::whole(&l), &|_, _| 0);

        let empty = Span {
            begin: 2,
            end: 2,
            left_rid: 0,
            right_lid: 0,
        };
        let mut scratch = ViterbiScratch::default();
        let zero = |_: u16, _: u16| 0;
        let mut conn = FnConn(&zero);
        scratch.compute_forward(&l, Span::whole(&l), &mut conn);
        assert_eq!(scratch.best_total_cost(&l, empty, &mut conn), None);
        let mut out = Vec::new();
        assert_eq!(
            scratch.best_path_1best(&l, empty, &mut conn, &mut out),
            None
        );
        assert!(out.is_empty());
    }

    #[test]
    fn best_1best_matches_astar_partial_span() {
        let nodes = vec![
            node(0, 1, 1, 1, 10, "あ"),
            node(1, 2, 2, 1, 6, "い"),
            node(1, 3, 1, 2, 7, "いう"),
            node(2, 3, 2, 3, 5, "う"),
            node(3, 4, 1, 2, 8, "え"),
            node(2, 4, 2, 1, 9, "うえ"),
            node(3, 5, 1, 1, 4, "えお"),
            node(4, 5, 2, 2, 3, "お"),
        ];
        let l = Lattice::from_nodes("あいうえお", nodes);
        let span = Span {
            begin: 1,
            end: 4,
            left_rid: 7,
            right_lid: 9,
        };
        check_1best_matches_astar(&l, span, &|rid, lid| {
            (i32::from(rid) * 5 + i32::from(lid) * 3) % 7 - 3
        });
    }
}

#[cfg(test)]
mod fast_conn_tests {
    use super::*;
    use crate::lattice::{Node, NodeSource};

    fn node(begin: usize, end: usize, lid: u16, rid: u16, wcost: i32, surface: &str) -> Node {
        Node {
            begin,
            end,
            lid,
            rid,
            wcost,
            surface: surface.to_string(),
            source: NodeSource::Unknown,
        }
    }

    /// Multipliers chosen so each row's `cost - row_min` deltas are distinct across
    /// rows (primes larger than the row count), yielding >4096 distinct deltas while
    /// keeping per-word packing (the `is_fast` layout).
    const FAST_ROW_PRIMES: [i16; 44] = [
        97, 101, 103, 107, 109, 113, 127, 131, 137, 139, 149, 151, 157, 163, 167, 173, 179, 181,
        191, 193, 197, 199, 211, 223, 227, 229, 233, 239, 241, 251, 257, 263, 269, 271, 277, 281,
        283, 293, 307, 311, 313, 317, 331, 337,
    ];

    fn negative_fast_dictionary() -> ime_dict::Dictionary {
        let n = 96usize;
        let mut costs = vec![0i16; n * n];
        for r in 0..n {
            let m = FAST_ROW_PRIMES[r % FAST_ROW_PRIMES.len()] as i32;
            for c in 0..n {
                costs[r * n + c] = (-16000 + c as i32 * m) as i16;
            }
        }
        let mut pos_names: Vec<String> = (0..n).map(|i| format!("名詞,一般,*,*,*,*,{i}")).collect();
        pos_names[0] = "BOS/EOS,*,*,*,*,*,*".to_string();
        pos_names[1] = "名詞,一般,*,*,*,*,1".to_string();
        pos_names[2] = "動詞,自立,*,*,五段・カ行促音便,基本形,*".to_string();
        pos_names[3] = "動詞,自立,*,*,一段,連用形,*".to_string();
        pos_names[4] = "助詞,格助詞,*,*,*,*,*".to_string();
        pos_names[5] = "名詞,固有名詞,*,*,*,*,*".to_string();
        pos_names[6] = "形容詞,自立,*,*,形容詞・イイ,基本形,*".to_string();
        pos_names[7] = "名詞,代名詞,*,*,*,*,*".to_string();

        let mut b = ime_dict::DictionaryBuilder::new();
        b.add_entries(vec![ime_dict::RawEntry {
            reading: "あ".to_string(),
            lid: 1,
            rid: 1,
            cost: 100,
            surface: "あ".to_string(),
        }]);
        b.set_connection(ime_dict::ConnectionMatrix { size: n, costs });
        b.set_pos_names(pos_names);
        ime_dict::Dictionary::from_bytes(b.build().expect("build test dict"))
            .expect("load test dict")
    }

    #[test]
    fn fast_conn_matches_connector() {
        let dict = crate::testutil::subset_dictionary();
        let connector = Connector::new(&dict, 1000);
        let mut fast = FastConn::new(&dict, &connector);
        let n = dict.connection_size() as u16;
        let lids: Vec<u16> = (0..n).collect();
        let mut best = vec![0; lids.len()];
        for rid in 0..n {
            for lid in 0..n {
                assert_eq!(
                    fast.cost(rid, lid),
                    connector.cost(&dict, rid, lid),
                    "rid={rid} lid={lid}"
                );
            }
            fast.relax_rids_col(&[(rid, 5)], &lids, &mut best);
            for (&lid, &b) in lids.iter().zip(&best) {
                assert_eq!(
                    b,
                    sat_add(5, connector.cost(&dict, rid, lid)),
                    "rid={rid} lid={lid}"
                );
            }
        }
    }

    #[test]
    fn fast_conn_relax_lids_row_matches_fn_conn() {
        let dict = crate::testutil::subset_dictionary();
        let connector = Connector::new(&dict, 1000);
        let mut fast = FastConn::new(&dict, &connector);
        let fn_cost = |rid: u16, lid: u16| connector.cost(&dict, rid, lid);
        let mut fn_conn = FnConn(&fn_cost);
        let n = dict.connection_size() as u16;

        let mut lids: Vec<(u16, i32)> = (0..n)
            .map(|lid| (lid, (i32::from(lid) * 7) % 23 - 11))
            .collect();
        lids.push((1, -1000));
        lids.push((0, INF));
        let rids: Vec<u16> = (0..n).collect();
        let mut fast_best = vec![12345; rids.len()];
        let mut fn_best = vec![12345; rids.len()];
        fast.relax_lids_row(&rids, &lids, &mut fast_best);
        fn_conn.relax_lids_row(&rids, &lids, &mut fn_best);
        assert_eq!(fast_best, fn_best);
    }

    #[test]
    fn fast_conn_backward_pruned_matches_fn_conn() {
        let dict = crate::testutil::subset_dictionary();
        let connector = Connector::new(&dict, 1000);
        let nodes = vec![
            node(0, 1, 1, 1, 10, "あ"),
            node(0, 2, 9, 1, 20, "あい"),
            node(1, 2, 9, 2, 7, "い"),
            node(1, 3, 1, 11, 6, "いう"),
            node(2, 3, 2, 1, 5, "う"),
            node(2, 3, 9, 12, 4, "う"),
            node(1, 3, 2, 2, 30, "いう"),
            node(0, 3, 1, 1, 50, "あいう"),
        ];
        let l = Lattice::from_nodes("あいう", nodes);
        let span = Span::whole(&l);

        let mut fast = FastConn::new(&dict, &connector);
        let fn_cost = |rid: u16, lid: u16| connector.cost(&dict, rid, lid);
        let mut fn_conn = FnConn(&fn_cost);

        let mut fast_scratch = ViterbiScratch::default();
        fast_scratch.compute_forward(&l, span, &mut fast);
        let fast_best = fast_scratch.compute_backward_pruned(&l, span, &mut fast, 10);

        let mut fn_scratch = ViterbiScratch::default();
        fn_scratch.compute_forward(&l, span, &mut fn_conn);
        let fn_best = fn_scratch.compute_backward_pruned(&l, span, &mut fn_conn, 10);

        assert_eq!(fast_best, fn_best);
        for idx in 0..l.node_count() as u32 {
            assert_eq!(
                fast_scratch.fwd_cost(idx),
                fn_scratch.fwd_cost(idx),
                "fwd {idx}"
            );
            assert_eq!(
                fast_scratch.bwd_after_cost(idx),
                fn_scratch.bwd_after_cost(idx),
                "bwd {idx}"
            );
        }
    }

    #[test]
    fn fast_conn_negative_matrix_matches_fn_conn() {
        let dict = negative_fast_dictionary();
        let view = dict.connection_view();
        assert!(!view.is_non_negative());
        assert!(view.is_fast(), "test dictionary must use the fast layout");

        let connector = Connector::new(&dict, 1000);
        // The cached row lower bound must never exceed an actual transition cost.
        let bytes = dict.raw_bytes();
        for rid in 0..view.size() as u16 {
            let bound = connector.row_min_with(view, bytes, rid);
            for lid in 0..view.size() as u16 {
                assert!(
                    bound <= connector.cost(&dict, rid, lid),
                    "row {rid} bound {bound} lid {lid}"
                );
            }
        }

        let nodes = vec![
            node(0, 2, 1, 1, 20, "あい"),
            node(0, 3, 2, 5, 18, "あいう"),
            node(0, 5, 1, 1, 90, "あいうえお"),
            node(1, 2, 2, 3, 5, "い"),
            node(1, 4, 1, 1, 3, "いうえ"),
            node(2, 3, 2, 1, 6, "う"),
            node(2, 4, 1, 7, 7, "うえ"),
            node(2, 5, 2, 3, 11, "うえお"),
            node(3, 4, 1, 1, 4, "え"),
            node(3, 5, 2, 5, 8, "えお"),
            node(4, 5, 1, 3, 9, "お"),
            node(0, 2, 2, 5, 25, "あい"),
            node(3, 4, 2, 1, 2, "え"),
            node(2, 3, 1, 7, 3, "う"),
            node(4, 5, 1, 5, 1, "お"),
        ];
        let lattice = Lattice::from_nodes("あいうえお", nodes);
        let span = Span::whole(&lattice);

        let mut fast = FastConn::new(&dict, &connector);
        let fn_cost = |rid: u16, lid: u16| connector.cost(&dict, rid, lid);
        let mut fn_conn = FnConn(&fn_cost);

        let mut fast_scratch = ViterbiScratch::default();
        let mut fn_scratch = ViterbiScratch::default();
        fast_scratch.compute_forward(&lattice, span, &mut fast);
        fn_scratch.compute_forward(&lattice, span, &mut fn_conn);
        for idx in 0..lattice.node_count() as u32 {
            assert_eq!(
                fast_scratch.fwd_cost(idx),
                fn_scratch.fwd_cost(idx),
                "fwd {idx}"
            );
        }

        let fast_best = fast_scratch.compute_backward_pruned(&lattice, span, &mut fast, 1000);
        let fn_best = fn_scratch.compute_backward_pruned(&lattice, span, &mut fn_conn, 1000);
        assert_eq!(fast_best, fn_best);
        for idx in 0..lattice.node_count() as u32 {
            assert_eq!(
                fast_scratch.bwd_after_cost(idx),
                fn_scratch.bwd_after_cost(idx),
                "bwd {idx}"
            );
        }

        fast_scratch.init_astar(&lattice, span, &mut fast);
        fn_scratch.init_astar(&lattice, span, &mut fn_conn);
        for rank in 0..40 {
            let mut fast_nodes = Vec::new();
            let mut fn_nodes = Vec::new();
            let fast_path = fast_scratch.next_path_into(&lattice, span, &mut fast, &mut fast_nodes);
            let fn_path = fn_scratch.next_path_into(&lattice, span, &mut fn_conn, &mut fn_nodes);
            assert_eq!(fast_path, fn_path, "n-best {rank}");
            assert_eq!(fast_nodes, fn_nodes, "n-best nodes {rank}");
            if fast_path.is_none() {
                break;
            }
        }
    }
}
