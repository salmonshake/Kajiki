//! Word lattice over a kana reading.
//!
//! Positions are character indices into the reading. BOS/EOS are not stored as nodes:
//! a search runs over a [`Span`](crate::viterbi::Span) whose ends carry the context POS ids.

use ime_dict::Dictionary;
use rayon::prelude::*;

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
    /// Word cost, including learning adjustments.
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
            let run = chars[begin..].iter().take_while(|c| c.is_ascii_digit()).count();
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
            let penalty = if t.lid == opts.number_id && t.surface.bytes().any(|b| b.is_ascii_digit()) {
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
        let run = chars[begin..].iter().take_while(|&&c| script(c) == first_script).count();
        if run > 1 {
            let surface: String = chars[begin..begin + run].iter().collect();
            if !out.iter().any(|n| n.end == begin + run && n.surface == surface) {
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
        let ha: Vec<&Node> = lattice.begin_nodes(3).iter().map(|&i| lattice.node(i)).collect();
        assert!(ha.iter().any(|n| n.surface == "は" && n.source != NodeSource::Unknown));
        assert!(
            !ha.iter().any(|n| n.surface == "は" && n.source == NodeSource::Unknown),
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
        assert_eq!(numbers[0].lid, 4, "test id.def has no アラビア数字, so 名詞,数 is used");
        assert!(lattice.begin_nodes(1).is_empty());
    }

    #[test]
    fn adjustment_changes_word_cost() {
        let dict = subset_dictionary();
        let opts = LatticeOptions::for_dictionary(&dict);
        let adjust = |r: &str, s: &str| if r == "きょう" && s == "京" { -3000 } else { 0 };
        let lattice = build_lattice(&dict, "きょう", &opts, &adjust, false);
        let kyo = lattice.nodes().iter().find(|n| n.surface == "京").expect("京");
        assert_eq!(kyo.wcost, 2500);
    }

    #[test]
    fn katakana_run_is_one_unknown_node() {
        let dict = subset_dictionary();
        let opts = LatticeOptions::for_dictionary(&dict);
        let lattice = build_lattice(&dict, "テスト", &opts, &no_adjust, false);
        assert!(lattice.nodes().iter().any(|n| n.surface == "テスト" && (n.begin, n.end) == (0, 3)));
    }

    #[test]
    fn reading_slice_uses_char_positions() {
        let lattice = Lattice::from_nodes("きょうは", Vec::new());
        assert_eq!(lattice.reading_slice(1, 3), "ょう");
        assert_eq!(lattice.reading_slice(3, 9), "は");
    }
}
