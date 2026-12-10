use std::cmp::Reverse;
use std::collections::BinaryHeap;

use crate::lattice::{Lattice, Node};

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

fn sat_add(a: i32, b: i32) -> i32 {
    if a >= INF || b >= INF {
        INF
    } else {
        a.saturating_add(b).min(INF)
    }
}

fn is_eligible(node: &Node, span: Span) -> bool {
    node.begin >= span.begin && node.end <= span.end
}

struct AStarState {
    node: u32,
    g: i32,
    next: Option<usize>,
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

    let mut fwd = vec![INF; lattice.nodes().len()];

    for pos in span.begin..span.end {
        for &v_idx in lattice.begin_nodes(pos) {
            let v = lattice.node(v_idx);
            if !is_eligible(v, span) {
                continue;
            }
            let best = if pos == span.begin {
                conn(span.left_rid, v.lid).min(INF)
            } else {
                let mut min_cost = INF;
                for &u_idx in lattice.end_nodes(pos) {
                    let u_cost = fwd[u_idx as usize];
                    if u_cost >= INF {
                        continue;
                    }
                    let u = lattice.node(u_idx);
                    if !is_eligible(u, span) {
                        continue;
                    }
                    let c = sat_add(u_cost, conn(u.rid, v.lid));
                    if c < min_cost {
                        min_cost = c;
                    }
                }
                min_cost
            };

            if best < INF {
                fwd[v_idx as usize] = sat_add(best, v.wcost);
            }
        }
    }

    let mut states: Vec<AStarState> = Vec::new();
    let mut heap: BinaryHeap<Reverse<(i32, usize, usize)>> = BinaryHeap::new();
    let mut seq: usize = 0;

    for &u_idx in lattice.end_nodes(span.end) {
        let u_cost = fwd[u_idx as usize];
        if u_cost >= INF {
            continue;
        }
        let u = lattice.node(u_idx);
        if !is_eligible(u, span) {
            continue;
        }
        let g = conn(u.rid, span.right_lid).min(INF);
        if g >= INF {
            continue;
        }
        let priority = sat_add(u_cost, g);
        if priority >= INF {
            continue;
        }
        let state_idx = states.len();
        states.push(AStarState {
            node: u_idx,
            g,
            next: None,
        });
        heap.push(Reverse((priority, seq, state_idx)));
        seq += 1;
    }

    let mut results = Vec::new();
    let mut pops: usize = 0;

    while let Some(Reverse((priority, _, s_idx))) = heap.pop() {
        pops += 1;
        if pops > MAX_POPS {
            break;
        }

        let v_idx = states[s_idx].node;
        let v_g = states[s_idx].g;
        let v = lattice.node(v_idx);

        if v.begin == span.begin {
            let mut nodes = Vec::new();
            let mut cur = Some(s_idx);
            while let Some(idx) = cur {
                nodes.push(states[idx].node);
                cur = states[idx].next;
            }
            results.push(Path {
                nodes,
                cost: priority,
            });
            if results.len() >= n {
                break;
            }
        } else {
            for &u_idx in lattice.end_nodes(v.begin) {
                let u_cost = fwd[u_idx as usize];
                if u_cost >= INF {
                    continue;
                }
                let u = lattice.node(u_idx);
                if !is_eligible(u, span) {
                    continue;
                }
                let g2 = sat_add(sat_add(v_g, v.wcost), conn(u.rid, v.lid));
                if g2 >= INF {
                    continue;
                }
                let prio2 = sat_add(u_cost, g2);
                if prio2 >= INF {
                    continue;
                }
                let next_state_idx = states.len();
                states.push(AStarState {
                    node: u_idx,
                    g: g2,
                    next: Some(s_idx),
                });
                heap.push(Reverse((prio2, seq, next_state_idx)));
                seq += 1;
            }
        }
    }

    results
}

/// nbest(lattice, span, 1, conn) の先頭。無ければ None。
pub fn best_path<F: Fn(u16, u16) -> i32>(
    lattice: &Lattice,
    span: Span,
    conn: &F,
) -> Option<Path> {
    nbest(lattice, span, 1, conn).into_iter().next()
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
}
