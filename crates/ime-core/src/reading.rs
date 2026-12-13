//! Japanese prose extraction and dictionary-based reading assignment.
//!
//! [`extract_clean_sentences`] carves clean Japanese prose sentences out of raw
//! Wikipedia-like text. [`ReverseDict`] indexes every dictionary surface by its
//! surface form, and [`ReverseDict::assign_reading`] finds the minimum-cost
//! reading of a surface with a forward/backward Viterbi pair, also computing the
//! exact cost gap to the cheapest full path that yields a different reading.

use ime_dict::Dictionary;
use ime_dict::lex::is_kanji;
use rustc_hash::FxHashMap;

use crate::connector::{Connector, PARTICLE_OMISSION_BONUS};

/// Longest surface (in characters) a [`ReverseDict`] considers when matching.
const MAX_SURFACE_CHARS: usize = 24;
/// Practical infinity for cost accumulations. Kept well below `i64::MAX` so
/// that unreachable decisions never overflow when combined.
const INF: i64 = i64::MAX / 4;

#[derive(Debug, Clone)]
pub struct CleanOptions {
    pub min_chars: usize,
    pub max_chars: usize,
    pub max_commas: usize,
    pub max_paren_chars: usize,
}

impl Default for CleanOptions {
    fn default() -> Self {
        CleanOptions {
            min_chars: 10,
            max_chars: 80,
            max_commas: 6,
            max_paren_chars: 120,
        }
    }
}

/// Splits `text` into cleaned Japanese prose sentences (without trailing `。`) and
/// pushes them to `out`.
pub fn extract_clean_sentences(text: &str, opts: &CleanOptions, out: &mut Vec<String>) {
    for paragraph in text.split(['\n', '\r']) {
        for candidate in paragraph.split('。') {
            let trimmed = candidate.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Some(cleaned) = strip_parentheticals(trimmed, opts.max_paren_chars) else {
                continue;
            };
            let cleaned = cleaned.trim();
            if cleaned.is_empty() {
                continue;
            }
            if cleaned.contains("、、") || cleaned.starts_with('、') || cleaned.ends_with('、')
            {
                continue;
            }
            if !cleaned.chars().all(is_allowed_char) {
                continue;
            }
            let char_len = cleaned.chars().count();
            if char_len < opts.min_chars || char_len > opts.max_chars {
                continue;
            }
            let mut has_kanji = false;
            let mut has_hiragana = false;
            let mut last_is_hiragana = false;
            let mut comma_count = 0usize;
            for c in cleaned.chars() {
                if is_kanji(c) {
                    has_kanji = true;
                }
                if is_hiragana(c) {
                    has_hiragana = true;
                }
                if c == '、' {
                    comma_count += 1;
                }
                last_is_hiragana = is_hiragana(c);
            }
            if !has_kanji || !has_hiragana || !last_is_hiragana {
                continue;
            }
            if comma_count > opts.max_commas || comma_count * 6 > char_len {
                continue;
            }
            out.push(cleaned.to_string());
        }
    }
}

/// Removes balanced full-width/half-width parenthetical groups, allowing nesting
/// up to depth 2. Returns `None` when the brackets are malformed, too deeply
/// nested, or when a group's content is longer than `max_paren_chars`.
fn strip_parentheticals(s: &str, max_paren_chars: usize) -> Option<String> {
    // (opening char, byte offset of the opening char)
    let mut stack: Vec<(char, usize)> = Vec::new();
    // Byte ranges of top-level bracket groups, in source order.
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for (offset, c) in s.char_indices() {
        match c {
            '（' | '(' => {
                if stack.len() >= 2 {
                    return None;
                }
                stack.push((c, offset));
            }
            '）' | ')' => {
                let (open, open_offset) = stack.pop()?;
                let matched = matches!((open, c), ('（', '）') | ('(', ')'));
                if !matched {
                    return None;
                }
                let inner = &s[open_offset + open.len_utf8()..offset];
                if inner.chars().count() > max_paren_chars {
                    return None;
                }
                if stack.is_empty() {
                    ranges.push((open_offset, offset + c.len_utf8()));
                }
            }
            _ => {}
        }
    }
    if !stack.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(s.len());
    let mut copied = 0usize;
    for (start, end) in ranges {
        out.push_str(&s[copied..start]);
        copied = end;
    }
    out.push_str(&s[copied..]);
    Some(out)
}

#[inline]
fn is_hiragana(c: char) -> bool {
    ('\u{3041}'..='\u{3096}').contains(&c) || matches!(c, 'ゝ' | 'ゞ')
}

#[inline]
fn is_katakana(c: char) -> bool {
    ('\u{30A1}'..='\u{30F6}').contains(&c) || matches!(c, 'ヴ' | 'ヵ' | 'ヶ' | 'ヽ' | 'ヾ')
}

#[inline]
fn is_allowed_char(c: char) -> bool {
    is_kanji(c) || is_hiragana(c) || is_katakana(c) || c == 'ー' || c == '、'
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectReason {
    Empty,
    Oov,
    PersonName,
    HighWordCost,
    LowMargin,
}

#[derive(Debug, Clone)]
pub struct AssignOptions {
    pub max_word_cost: i16,
    pub min_margin: i32,
    pub skip_person_names: bool,
}

impl Default for AssignOptions {
    fn default() -> Self {
        AssignOptions {
            max_word_cost: 9500,
            min_margin: 0,
            skip_person_names: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadingAssignment {
    pub reading: String,
    /// Exact minimum cost gap to any full BOS->EOS path yielding a different reading
    /// (`i32::MAX` if no alternative reading exists in the surface lattice).
    pub margin: i32,
    /// Maximum raw dictionary word cost among nodes on the 1-best path.
    pub max_word_cost: i16,
}

/// One dictionary entry in the reverse index.
#[derive(Debug, Clone, Copy)]
struct RevEntry {
    reading_off: u32,
    reading_len: u16,
    lid: u16,
    rid: u16,
    cost: i16,
}

/// One candidate word in the surface lattice.
#[derive(Debug, Clone, Copy)]
struct SurfNode {
    begin: usize,
    end: usize,
    lid: u16,
    rid: u16,
    raw_cost: i16,
    wcost: i32,
    reading_off: u32,
    reading_len: u16,
}

type CostState = (i64, u32);
type StateMap = FxHashMap<u16, CostState>;

/// Reusable working buffers for [`ReverseDict::assign_reading`].
#[derive(Default)]
pub struct ReverseScratch {
    chars: Vec<char>,
    offsets: Vec<usize>,
    starts_at: Vec<Vec<u32>>,
    ends_at: Vec<Vec<u32>>,
    nodes: Vec<SurfNode>,
    fwd_states: Vec<StateMap>,
    node_fwd_cost: Vec<i64>,
    node_prev_node: Vec<u32>,
    node_bwd_tail: Vec<i64>,
    node_next_node: Vec<u32>,
    bwd_from_lid: Vec<StateMap>,
    best_path: Vec<u32>,
    boundary_read_off: Vec<Option<usize>>,
    best_reading: String,
    alt_buf: String,
    path_buf: Vec<u32>,
    cache: StateMap,
}

impl ReverseScratch {
    fn clear(&mut self) {
        self.chars.clear();
        self.offsets.clear();
        self.starts_at.clear();
        self.ends_at.clear();
        self.nodes.clear();
        self.fwd_states.clear();
        self.node_fwd_cost.clear();
        self.node_prev_node.clear();
        self.node_bwd_tail.clear();
        self.node_next_node.clear();
        self.bwd_from_lid.clear();
        self.best_path.clear();
        self.boundary_read_off.clear();
        self.best_reading.clear();
        self.alt_buf.clear();
        self.path_buf.clear();
        self.cache.clear();
    }
}

/// Reverse surface -> reading index built from a [`Dictionary`].
pub struct ReverseDict {
    reading_blob: String,
    entries: Vec<RevEntry>,
    index: FxHashMap<String, (u32, u32)>,
    first_char_max_chars: FxHashMap<char, usize>,
    connector: Connector,
    is_person_name: Vec<bool>,
    has_penalties: bool,
}

impl ReverseDict {
    pub fn from_dictionary(dict: &Dictionary) -> Self {
        let mut reading_blob = String::new();
        // (surface, entry) pairs collected while walking the dictionary keys.
        let mut raw: Vec<(String, RevEntry)> = Vec::new();
        dict.for_each_key(|reading, key_id| {
            if !is_reverse_reading(reading) || reading.len() > u16::MAX as usize {
                return;
            }
            let off = reading_blob.len();
            if off > u32::MAX as usize {
                return;
            }
            reading_blob.push_str(reading);
            let reading_off = off as u32;
            let reading_len = reading.len() as u16;
            let mut surf_buf = String::new();
            dict.for_each_group_entry(key_id, |meta| {
                surf_buf.clear();
                dict.push_entry_surface(reading, meta.tail, &mut surf_buf);
                if surf_buf.is_empty() {
                    return;
                }
                raw.push((
                    surf_buf.clone(),
                    RevEntry {
                        reading_off,
                        reading_len,
                        lid: meta.lid,
                        rid: meta.rid,
                        cost: meta.cost,
                    },
                ));
            });
        });

        let mut by_surface: FxHashMap<String, Vec<RevEntry>> = FxHashMap::default();
        for (surface, entry) in raw {
            by_surface.entry(surface).or_default().push(entry);
        }

        let mut entries: Vec<RevEntry> = Vec::new();
        let mut index: FxHashMap<String, (u32, u32)> = FxHashMap::default();
        let mut first_char_max_chars: FxHashMap<char, usize> = FxHashMap::default();
        for (surface, list) in by_surface {
            if let Some(first) = surface.chars().next() {
                let surface_chars = surface.chars().count().min(MAX_SURFACE_CHARS);
                let slot = first_char_max_chars.entry(first).or_insert(0);
                if surface_chars > *slot {
                    *slot = surface_chars;
                }
            }
            // Keep a single cheapest entry per (reading, lid, rid) within a surface.
            let mut seen: FxHashMap<(u32, u16, u16), usize> = FxHashMap::default();
            let mut deduped: Vec<RevEntry> = Vec::with_capacity(list.len());
            for entry in list {
                let key = (entry.reading_off, entry.lid, entry.rid);
                if let Some(&pos) = seen.get(&key) {
                    if entry.cost < deduped[pos].cost {
                        deduped[pos].cost = entry.cost;
                    }
                } else {
                    seen.insert(key, deduped.len());
                    deduped.push(entry);
                }
            }
            if deduped.is_empty() {
                continue;
            }
            let start = entries.len() as u32;
            let count = deduped.len() as u32;
            entries.extend(deduped);
            index.insert(surface, (start, count));
        }

        let mut is_person_name = vec![false; dict.pos_count()];
        dict.for_each_pos_name(|id, name| {
            if let Some(slot) = is_person_name.get_mut(id as usize) {
                *slot = name.starts_with("名詞,固有名詞,人名");
            }
        });

        ReverseDict {
            reading_blob,
            entries,
            index,
            first_char_max_chars,
            connector: Connector::new(dict, PARTICLE_OMISSION_BONUS),
            is_person_name,
            has_penalties: dict.has_penalties(),
        }
    }

    pub fn surface_count(&self) -> usize {
        self.index.len()
    }

    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    fn reading_of(&self, node: &SurfNode) -> &str {
        let start = node.reading_off as usize;
        let end = start + node.reading_len as usize;
        &self.reading_blob[start..end]
    }

    /// Finds the minimum-cost reading of `surface`, plus the exact cost gap to the
    /// cheapest full path that yields a different reading.
    pub fn assign_reading(
        &self,
        dict: &Dictionary,
        surface: &str,
        opts: &AssignOptions,
        scratch: &mut ReverseScratch,
    ) -> Result<ReadingAssignment, RejectReason> {
        scratch.clear();
        scratch.chars.extend(surface.chars());
        let n = scratch.chars.len();
        if n == 0 {
            return Err(RejectReason::Empty);
        }

        scratch.offsets.reserve(n + 1);
        scratch.offsets.push(0);
        let mut byte_off = 0usize;
        for &c in &scratch.chars {
            byte_off += c.len_utf8();
            scratch.offsets.push(byte_off);
        }
        scratch.starts_at.resize_with(n + 1, Vec::new);
        scratch.ends_at.resize_with(n + 1, Vec::new);

        // (1) Surface lattice: dictionary matches only, no unknown-word nodes.
        for begin in 0..n {
            let first = scratch.chars[begin];
            let max_len = self
                .first_char_max_chars
                .get(&first)
                .copied()
                .unwrap_or(0)
                .min(n - begin);
            for len in 1..=max_len {
                let end = begin + len;
                let slice = &surface[scratch.offsets[begin]..scratch.offsets[end]];
                let Some(&(start, count)) = self.index.get(slice) else {
                    continue;
                };
                for k in start..start + count {
                    let entry = &self.entries[k as usize];
                    let mut wcost = i32::from(entry.cost);
                    if begin == 0 && self.has_penalties {
                        wcost += dict.prefix_penalty(entry.lid);
                    }
                    if end == n && self.has_penalties {
                        wcost += dict.suffix_penalty(entry.rid);
                    }
                    let idx = scratch.nodes.len() as u32;
                    scratch.nodes.push(SurfNode {
                        begin,
                        end,
                        lid: entry.lid,
                        rid: entry.rid,
                        raw_cost: entry.cost,
                        wcost,
                        reading_off: entry.reading_off,
                        reading_len: entry.reading_len,
                    });
                    scratch.starts_at[begin].push(idx);
                    scratch.ends_at[end].push(idx);
                }
            }
        }

        let node_count = scratch.nodes.len();

        // (2) Forward Viterbi from BOS.
        scratch.fwd_states.resize_with(n + 1, StateMap::default);
        scratch.fwd_states[0].insert(0, (0, u32::MAX));
        scratch.node_fwd_cost.resize(node_count, INF);
        scratch.node_prev_node.resize(node_count, u32::MAX);
        for idx in 0..node_count {
            let node = scratch.nodes[idx];
            let mut best = INF;
            let mut prev = u32::MAX;
            for (&prev_rid, &(prev_cost, prev_node)) in &scratch.fwd_states[node.begin] {
                if prev_cost >= INF {
                    continue;
                }
                let cost = prev_cost
                    + i64::from(self.connector.cost(dict, prev_rid, node.lid))
                    + i64::from(node.wcost);
                if cost < best {
                    best = cost;
                    prev = prev_node;
                }
            }
            if best >= INF {
                continue;
            }
            scratch.node_fwd_cost[idx] = best;
            scratch.node_prev_node[idx] = prev;
            let state = scratch.fwd_states[node.end]
                .entry(node.rid)
                .or_insert((INF, u32::MAX));
            if best < state.0 {
                *state = (best, idx as u32);
            }
        }

        let mut best_end_node = u32::MAX;
        let mut best_total = INF;
        for (&rid, &(cost, node)) in &scratch.fwd_states[n] {
            if cost >= INF {
                continue;
            }
            let total = cost + i64::from(self.connector.cost(dict, rid, 0));
            if total < best_total {
                best_total = total;
                best_end_node = node;
            }
        }
        if best_end_node == u32::MAX {
            return Err(RejectReason::Oov);
        }

        scratch.best_path.clear();
        let mut cursor = best_end_node;
        while cursor != u32::MAX {
            scratch.best_path.push(cursor);
            cursor = scratch.node_prev_node[cursor as usize];
        }
        scratch.best_path.reverse();

        // (3) Quality filters on the 1-best path.
        let is_person = |id: u16| {
            self.is_person_name
                .get(id as usize)
                .copied()
                .unwrap_or(false)
        };
        if opts.skip_person_names {
            for &idx in &scratch.best_path {
                let node = scratch.nodes[idx as usize];
                if is_person(node.lid) || is_person(node.rid) {
                    return Err(RejectReason::PersonName);
                }
            }
        }
        let max_word_cost = scratch
            .best_path
            .iter()
            .map(|&idx| scratch.nodes[idx as usize].raw_cost)
            .max()
            .unwrap_or(0);
        if max_word_cost > opts.max_word_cost {
            return Err(RejectReason::HighWordCost);
        }

        scratch.boundary_read_off.resize(n + 1, None);
        scratch.boundary_read_off[0] = Some(0);
        scratch.best_reading.clear();
        for &idx in &scratch.best_path {
            let node = scratch.nodes[idx as usize];
            let start = node.reading_off as usize;
            let end = start + node.reading_len as usize;
            scratch
                .best_reading
                .push_str(&self.reading_blob[start..end]);
            scratch.boundary_read_off[node.end] = Some(scratch.best_reading.len());
        }

        // (4) Backward Viterbi from EOS. For every position `pos`, first aggregate
        // nodes starting there into `bwd_from_lid[pos]` (their tails are known from
        // later positions), then resolve nodes ending at `pos`.
        scratch.bwd_from_lid.resize_with(n + 1, StateMap::default);
        scratch.node_bwd_tail.resize(node_count, INF);
        scratch.node_next_node.resize(node_count, u32::MAX);
        for pos in (0..=n).rev() {
            for &m in &scratch.starts_at[pos] {
                let tail = scratch.node_bwd_tail[m as usize];
                if tail >= INF {
                    continue;
                }
                let mnode = scratch.nodes[m as usize];
                let value = i64::from(mnode.wcost) + tail;
                let slot = scratch.bwd_from_lid[pos]
                    .entry(mnode.lid)
                    .or_insert((INF, u32::MAX));
                if value < slot.0 {
                    *slot = (value, m);
                }
            }
            if pos == n {
                for &idx in &scratch.ends_at[pos] {
                    let rid = scratch.nodes[idx as usize].rid;
                    scratch.node_bwd_tail[idx as usize] =
                        i64::from(self.connector.cost(dict, rid, 0));
                    scratch.node_next_node[idx as usize] = u32::MAX;
                }
                continue;
            }
            scratch.cache.clear();
            for &idx in &scratch.ends_at[pos] {
                let rid = scratch.nodes[idx as usize].rid;
                if let Some(&(best, next)) = scratch.cache.get(&rid) {
                    scratch.node_bwd_tail[idx as usize] = best;
                    scratch.node_next_node[idx as usize] = next;
                    continue;
                }
                let mut best = INF;
                let mut next = u32::MAX;
                for (&next_lid, &(tail, next_node)) in &scratch.bwd_from_lid[pos] {
                    if tail >= INF {
                        continue;
                    }
                    let cost = i64::from(self.connector.cost(dict, rid, next_lid)) + tail;
                    if cost < best {
                        best = cost;
                        next = next_node;
                    }
                }
                scratch.cache.insert(rid, (best, next));
                scratch.node_bwd_tail[idx as usize] = best;
                scratch.node_next_node[idx as usize] = next;
            }
        }

        // (5) Minimum regret over nodes that force a different full reading.
        let mut min_rival_regret = i64::MAX;
        for idx in 0..node_count {
            let fwd = scratch.node_fwd_cost[idx];
            let bwd = scratch.node_bwd_tail[idx];
            if fwd >= INF || bwd >= INF {
                continue;
            }
            let regret = (fwd + bwd - best_total).max(0);
            if regret >= min_rival_regret {
                continue;
            }
            let node = scratch.nodes[idx];
            match (
                scratch.boundary_read_off[node.begin],
                scratch.boundary_read_off[node.end],
            ) {
                (Some(rb), Some(re)) => {
                    if self.reading_of(&node) == &scratch.best_reading[rb..re] {
                        // Same reading over a best-path span: a homograph with a
                        // different POS, not a different reading.
                        continue;
                    }
                    min_rival_regret = regret;
                }
                _ => {
                    let mut path = std::mem::take(&mut scratch.path_buf);
                    path.clear();
                    let mut cur = idx as u32;
                    loop {
                        path.push(cur);
                        let prev = scratch.node_prev_node[cur as usize];
                        if prev == u32::MAX {
                            break;
                        }
                        cur = prev;
                    }
                    path.reverse();
                    let mut alt = std::mem::take(&mut scratch.alt_buf);
                    alt.clear();
                    for &pi in &path {
                        alt.push_str(self.reading_of(&scratch.nodes[pi as usize]));
                    }
                    let mut next = scratch.node_next_node[idx];
                    while next != u32::MAX {
                        alt.push_str(self.reading_of(&scratch.nodes[next as usize]));
                        next = scratch.node_next_node[next as usize];
                    }
                    let differs = alt != scratch.best_reading;
                    scratch.path_buf = path;
                    scratch.alt_buf = alt;
                    if differs {
                        min_rival_regret = regret;
                    }
                }
            }
        }

        let margin = min_rival_regret.min(i64::from(i32::MAX)) as i32;
        if margin < opts.min_margin {
            return Err(RejectReason::LowMargin);
        }
        Ok(ReadingAssignment {
            reading: std::mem::take(&mut scratch.best_reading),
            margin,
            max_word_cost,
        })
    }
}

fn is_reverse_reading(reading: &str) -> bool {
    !reading.is_empty() && (reading == "、" || reading.chars().all(|c| is_hiragana(c) || c == 'ー'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::subset_dictionary;

    #[test]
    fn clean_sentences_handles_parens_and_filters() {
        let opts = CleanOptions {
            min_chars: 5,
            ..Default::default()
        };
        // 9 * 9 = 81 characters: one over `max_chars`.
        let long = "今日はいい天気です".repeat(9);
        let text = format!(
            "東京（とうきょう、英語: Tokyo）はいい天気です。\
             今日は（いい天気です。\
             今日は）いい天気です。\
             今日はABCいい天気です。\
             今日は「いい天気」です。\
             今日は・いい天気です。\
             日本の天気。\
             短い。\
             {}。\
             今日は、いい、天気、です、ね、よ、ね、よ。",
            long
        );

        let mut out = Vec::new();
        extract_clean_sentences(&text, &opts, &mut out);
        assert_eq!(out, vec!["東京はいい天気です".to_string()]);
    }

    #[test]
    fn reverse_dict_unambiguous_and_homograph_margin() {
        let dict = subset_dictionary();
        let reverse = ReverseDict::from_dictionary(&dict);
        let opts = AssignOptions::default();
        let mut scratch = ReverseScratch::default();

        let plain = reverse
            .assign_reading(&dict, "今日はいい天気です", &opts, &mut scratch)
            .expect("unambiguous reading");
        assert_eq!(plain.reading, "きょうはいいてんきです");
        assert_eq!(plain.margin, i32::MAX);

        let ambiguous = reverse
            .assign_reading(&dict, "今日は良い天気です", &opts, &mut scratch)
            .expect("homograph reading");
        assert!(
            (0..1000).contains(&ambiguous.margin),
            "unexpected margin: {}",
            ambiguous.margin
        );

        let strict = AssignOptions {
            min_margin: ambiguous.margin + 1,
            ..Default::default()
        };
        assert_eq!(
            reverse
                .assign_reading(&dict, "今日は良い天気です", &strict, &mut scratch)
                .unwrap_err(),
            RejectReason::LowMargin
        );
    }

    #[test]
    fn reverse_dict_same_reading_different_pos_is_not_ambiguous() {
        let dict = subset_dictionary();
        let reverse = ReverseDict::from_dictionary(&dict);
        let opts = AssignOptions::default();
        let mut scratch = ReverseScratch::default();

        let assignment = reverse
            .assign_reading(&dict, "一人で行く", &opts, &mut scratch)
            .expect("reading for 一人で行く");
        assert_eq!(assignment.reading, "ひとりでいく");
        assert_eq!(assignment.margin, i32::MAX);
    }

    #[test]
    fn reverse_dict_rejects_oov_and_high_cost() {
        let dict = subset_dictionary();
        let reverse = ReverseDict::from_dictionary(&dict);
        let opts = AssignOptions::default();
        let mut scratch = ReverseScratch::default();
        assert!(reverse.surface_count() > 0);
        assert!(reverse.entry_count() > 0);

        assert_eq!(
            reverse
                .assign_reading(&dict, "今日はぬるぽです", &opts, &mut scratch)
                .unwrap_err(),
            RejectReason::Oov
        );

        let assignment = reverse
            .assign_reading(&dict, "今日はいい天気です", &opts, &mut scratch)
            .expect("reading");
        let strict = AssignOptions {
            max_word_cost: assignment.max_word_cost.saturating_sub(1),
            ..Default::default()
        };
        assert_eq!(
            reverse
                .assign_reading(&dict, "今日はいい天気です", &strict, &mut scratch)
                .unwrap_err(),
            RejectReason::HighWordCost
        );
    }

    #[test]
    fn reverse_dict_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<ReverseDict>();
    }
}
