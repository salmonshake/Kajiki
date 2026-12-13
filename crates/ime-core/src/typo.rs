//! Romaji typo correction.
//!
//! A left-to-right beam search over the raw key sequence proposes corrected
//! romaji strings (adjacent-key substitutions, transpositions, deletions, and
//! insertions). Each romaji candidate is converted to kana and scored against
//! the dictionary, its predictions, and a lightweight Viterbi pass. The
//! dictionary's `TYPO` section, when present, provides a per-keystroke language
//! model; otherwise a small built-in fallback favours natural romaji.

use ime_dict::Dictionary;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::candidate::{Candidate, CandidateSource};
use crate::engine::Engine;
use crate::history::UserHistory;
use crate::romaji::romaji_to_hiragana_with_config;
use crate::settings::RomajiConfig;

/// Shortest raw input worth correcting.
const MIN_ROMAJI_LEN: usize = 3;
/// Longest raw input accepted (bounds the beam search).
const MAX_ROMAJI_LEN: usize = 28;
/// Maximum number of edits per candidate.
const MAX_EDITS: u8 = 2;
/// Edited states kept per input position.
const BEAM_WIDTH: usize = 40;
/// Romaji candidates that reach dictionary scoring.
const MAX_ROMAJI_CANDIDATES: usize = 48;
/// Kana candidates that try the lightweight Viterbi pass.
const MAX_KANA_VITERBI: usize = 4;
/// Dictionary predictions scored per kana candidate.
const MAX_PREDICT_PER_KANA: usize = 8;

/// Cost of substituting an adjacent QWERTY key.
const COST_ADJ_SUB: i32 = 2_000;
/// Cost of swapping two adjacent keys.
const COST_TRANSPOSE: i32 = 1_800;
/// Cost of deleting a key.
const COST_DELETE: i32 = 2_200;
/// Cost of inserting a key.
const COST_INSERT: i32 = 2_400;
/// Cost of completing `nn` + vowel/y with a third `n`.
const COST_N_DOUBLE: i32 = 600;
/// Edits above this cost are not considered.
const MAX_EDIT_COST: i32 = 4_800;

/// Added to dictionary completions.
const COMPLETION_PENALTY: i32 = 1_000;
/// Added per extra reading char of a typo prediction.
const TYPO_PREDICT_EXTRA_CHAR_COST: i32 = 400;
/// Bonus for a surface and reading already in the history.
const HISTORY_BONUS: i32 = 1_500;
/// A correction must beat the original reading by at least this much.
const MIN_IMPROVEMENT_MARGIN: i32 = 1_500;

/// Absolute cost ceiling for a corrected reading of `kana_chars` characters.
fn max_allowed_cost(kana_chars: usize) -> i32 {
    8_000 + 1_800 * kana_chars as i32
}

/// Physical neighbours of a US/JIS QWERTY key. Empty for non-letter keys
/// other than `-`.
pub fn qwerty_neighbors(b: u8) -> &'static [u8] {
    match b {
        b'q' => b"wa",
        b'w' => b"qeas",
        b'e' => b"wrsd",
        b'r' => b"etdf",
        b't' => b"ryfg",
        b'y' => b"tugh",
        b'u' => b"yihj",
        b'i' => b"uojk",
        b'o' => b"ipkl",
        b'p' => b"ol-",
        b'a' => b"qwsz",
        b's' => b"weadzx",
        b'd' => b"ersfxc",
        b'f' => b"rtgdcv",
        b'g' => b"tyfhvb",
        b'h' => b"yugjbn",
        b'j' => b"uihknm",
        b'k' => b"iojlm",
        b'l' => b"opk",
        b'z' => b"asx",
        b'x' => b"sdzc",
        b'c' => b"dfxv",
        b'v' => b"fgcb",
        b'b' => b"ghvn",
        b'n' => b"hjbm",
        b'm' => b"jkn",
        b'-' => b"p",
        _ => b"",
    }
}

#[inline]
fn is_vowel(b: u8) -> bool {
    matches!(b, b'a' | b'i' | b'u' | b'e' | b'o')
}

#[inline]
fn is_consonant(b: u8) -> bool {
    b.is_ascii_lowercase() && !is_vowel(b)
}

/// Two-consonant sequences that are natural in romaji (yoon, `sh`, `ts`, and
/// friends), including `nn`, `xn`, and the `z*` symbol prefixes.
fn is_valid_cluster(prev: u8, cur: u8) -> bool {
    const CLUSTERS: &[[u8; 2]] = &[
        *b"sh", *b"ch", *b"ts", *b"ky", *b"gy", *b"sy", *b"zy", *b"jy", *b"ty", *b"cy", *b"dy",
        *b"ny", *b"hy", *b"by", *b"py", *b"my", *b"ry", *b"ly", *b"xy", *b"th", *b"dh", *b"tw",
        *b"dw", *b"fy", *b"lt", *b"xt", *b"lw", *b"xw", *b"lk", *b"xk", *b"nn", *b"xn", *b"tc",
        *b"zh", *b"zj", *b"zk", *b"zl",
    ];
    CLUSTERS.contains(&[prev, cur])
}

/// Typing-model delta of appending `cur` after `prev2 prev1`, relative to the
/// model's baseline. `0` marks the beginning of the sequence.
fn lm_step_delta(dict: &Dictionary, prev2: u8, prev1: u8, cur: u8) -> i32 {
    if dict.has_typing_model() {
        return dict.typing_step_cost(prev2, prev1, cur).unwrap_or(0) as i32
            - dict.typing_base_cost() as i32;
    }

    // Fallback model: cheap vowels and natural continuations, expensive
    // consonant clusters that never occur in romaji.
    if prev2 == b'n' && prev1 == b'n' && cur == b'n' {
        return 200;
    }
    if is_vowel(cur) || cur == b'-' {
        return 0;
    }
    if cur == b'\'' || prev1 == b'\'' {
        return 0;
    }
    if prev1 == 0 || is_vowel(prev1) || prev1 == b'n' || prev1 == b'-' {
        return 0;
    }
    if is_valid_cluster(prev1, cur) {
        return 100;
    }
    if prev1 == cur && is_consonant(cur) {
        return 100;
    }
    2_500
}

#[derive(Clone, Copy)]
struct BeamState {
    buf: [u8; 32],
    len: u8,
    edits: u8,
    edit_cost: i32,
    lm_delta: i32,
    nn_completed: bool,
}

impl BeamState {
    const EMPTY: Self = BeamState {
        buf: [0; 32],
        len: 0,
        edits: 0,
        edit_cost: 0,
        lm_delta: 0,
        nn_completed: false,
    };

    #[inline]
    fn romaji(&self) -> &[u8] {
        &self.buf[..self.len as usize]
    }

    #[inline]
    fn prev2(&self) -> u8 {
        if self.len >= 2 {
            self.buf[self.len as usize - 2]
        } else {
            0
        }
    }

    #[inline]
    fn prev1(&self) -> u8 {
        if self.len >= 1 {
            self.buf[self.len as usize - 1]
        } else {
            0
        }
    }

    #[inline]
    fn beam_score(self) -> i32 {
        self.edit_cost + self.lm_delta / 2
    }

    #[inline]
    fn can_push(&self, extra: usize) -> bool {
        self.len as usize + extra <= self.buf.len()
    }

    #[inline]
    fn push_byte(&mut self, b: u8, dict: &Dictionary) {
        if (self.len as usize) < self.buf.len() {
            self.lm_delta =
                self.lm_delta
                    .saturating_add(lm_step_delta(dict, self.prev2(), self.prev1(), b));
            self.buf[self.len as usize] = b;
            self.len += 1;
        }
    }
}

/// Recomputes the LM delta of a whole buffer (used after inserting an `n`).
fn lm_delta_of(dict: &Dictionary, buf: &[u8]) -> i32 {
    let mut delta = 0i32;
    for (i, &b) in buf.iter().enumerate() {
        let prev2 = if i >= 2 { buf[i - 2] } else { 0 };
        let prev1 = if i >= 1 { buf[i - 1] } else { 0 };
        delta = delta.saturating_add(lm_step_delta(dict, prev2, prev1, b));
    }
    delta
}

/// Sorts by romaji and keeps the cheapest state for each identical string.
fn dedup_states(states: &mut Vec<BeamState>) {
    if states.len() <= 1 {
        return;
    }
    states.sort_unstable_by(|a, b| {
        a.romaji()
            .cmp(b.romaji())
            .then_with(|| a.beam_score().cmp(&b.beam_score()))
    });
    states.dedup_by(|a, b| a.romaji() == b.romaji());
}

/// Prunes one beam before expanding it. The unedited state is always kept.
fn tidy_for_expansion(states: &mut Vec<BeamState>) {
    dedup_states(states);
    let mut edited: Vec<BeamState> = states.iter().copied().filter(|s| s.edits > 0).collect();
    edited.sort_by_key(|s| s.beam_score());
    edited.truncate(BEAM_WIDTH);
    states.retain(|s| s.edits == 0);
    states.extend(edited);
}

fn push_unique(buf: &mut [u8; 8], count: &mut usize, b: u8) {
    if *count < buf.len() && !buf[..*count].contains(&b) {
        buf[*count] = b;
        *count += 1;
    }
}

/// Generates corrected romaji candidates from `raw`, cheapest first.
fn generate_romaji_candidates(dict: &Dictionary, raw: &[u8]) -> Vec<BeamState> {
    let n = raw.len();
    let mut beams: Vec<Vec<BeamState>> = vec![Vec::new(); n + 1];
    beams[0].push(BeamState::EMPTY);

    for i in 0..n {
        tidy_for_expansion(&mut beams[i]);
        let states = std::mem::take(&mut beams[i]);
        for state in states {
            // 1. Keep the typed key.
            if state.can_push(1) {
                let mut next = state;
                next.push_byte(raw[i], dict);
                beams[i + 1].push(next);
            }

            if state.edits >= MAX_EDITS {
                continue;
            }

            // 2. Substitute an adjacent key.
            let sub_cost = state.edit_cost + COST_ADJ_SUB;
            if sub_cost <= MAX_EDIT_COST && state.can_push(1) {
                for &c in qwerty_neighbors(raw[i]) {
                    if c == raw[i] {
                        continue;
                    }
                    let mut next = state;
                    next.edits += 1;
                    next.edit_cost = sub_cost;
                    next.push_byte(c, dict);
                    beams[i + 1].push(next);
                }
            }

            // 3. Delete the key.
            let del_cost = state.edit_cost + COST_DELETE;
            if del_cost <= MAX_EDIT_COST {
                let mut next = state;
                next.edits += 1;
                next.edit_cost = del_cost;
                beams[i + 1].push(next);
            }

            // 4. Swap with the next key.
            let trans_cost = state.edit_cost + COST_TRANSPOSE;
            if i + 1 < n && raw[i] != raw[i + 1] && trans_cost <= MAX_EDIT_COST && state.can_push(2)
            {
                let mut next = state;
                next.edits += 1;
                next.edit_cost = trans_cost;
                next.push_byte(raw[i + 1], dict);
                next.push_byte(raw[i], dict);
                beams[i + 2].push(next);
            }

            // 5. Insert a key before the current one and keep the current one.
            let insert_cost = state.edit_cost + COST_INSERT;
            if insert_cost <= MAX_EDIT_COST && state.can_push(2) {
                if state.edits == 0 {
                    for &c in b"abcdefghijklmnopqrstuvwxyz-" {
                        let mut next = state;
                        next.edits += 1;
                        next.edit_cost = insert_cost;
                        next.push_byte(c, dict);
                        next.push_byte(raw[i], dict);
                        beams[i + 1].push(next);
                    }
                } else {
                    let mut chars = [0u8; 8];
                    let mut count = 0usize;
                    for &c in b"aiueon" {
                        push_unique(&mut chars, &mut count, c);
                    }
                    push_unique(&mut chars, &mut count, raw[i]);
                    if i > 0 {
                        push_unique(&mut chars, &mut count, raw[i - 1]);
                    }
                    for &c in &chars[..count] {
                        let mut next = state;
                        next.edits += 1;
                        next.edit_cost = insert_cost;
                        next.push_byte(c, dict);
                        next.push_byte(raw[i], dict);
                        beams[i + 1].push(next);
                    }
                }
            }
        }
    }

    // Word-final insertion: complete an unfinished reading with a vowel.
    let finals = beams[n].clone();
    for state in finals {
        if state.edits >= MAX_EDITS {
            continue;
        }
        let insert_cost = state.edit_cost + COST_INSERT;
        if insert_cost > MAX_EDIT_COST || !state.can_push(1) {
            continue;
        }
        for &c in b"aiueon" {
            let mut next = state;
            next.edits += 1;
            next.edit_cost = insert_cost;
            next.push_byte(c, dict);
            beams[n].push(next);
        }
    }

    // `nn` completion: insert a third `n` before a vowel or `y` so the second
    // `n` becomes the start of the next kana instead of a trailing ん.
    let current = beams[n].clone();
    for state in current {
        let insert_cost = state.edit_cost + COST_N_DOUBLE;
        if insert_cost > MAX_EDIT_COST || !state.can_push(1) {
            continue;
        }
        let len = state.len as usize;
        for j in 0..len {
            if len - j < 3
                || state.buf[j] != b'n'
                || state.buf[j + 1] != b'n'
                || (j > 0 && state.buf[j - 1] == b'n')
                || !matches!(state.buf[j + 2], b'a' | b'i' | b'u' | b'e' | b'o' | b'y')
            {
                continue;
            }
            let mut next = state;
            next.buf.copy_within(j + 2..len, j + 3);
            next.buf[j + 2] = b'n';
            next.len += 1;
            next.edits = next.edits.max(1);
            next.edit_cost = insert_cost;
            next.nn_completed = true;
            next.lm_delta = lm_delta_of(dict, &next.buf[..next.len as usize]);
            beams[n].push(next);
        }
    }

    dedup_states(&mut beams[n]);
    let mut out: Vec<BeamState> = beams[n]
        .iter()
        .copied()
        .filter(|s| s.edits > 0 || s.nn_completed)
        .collect();
    out.sort_by_key(|s| s.beam_score());
    out.truncate(MAX_ROMAJI_CANDIDATES);
    out
}

#[inline]
fn entry_lang_cost(engine: &Engine, cost: i32, lid: u16, rid: u16, dict: &Dictionary) -> i32 {
    cost + dict.prefix_penalty(lid)
        + dict.suffix_penalty(rid)
        + engine.connector().cost(dict, 0, lid)
        + engine.connector().cost(dict, rid, 0)
}

/// Applies the history bonus and the adoption tests, then records the
/// candidate with its final cost.
#[allow(clippy::too_many_arguments)]
fn consider(
    accepted: &mut Vec<Candidate>,
    history: &UserHistory,
    mut candidate: Candidate,
    lang_cost: i32,
    romaji_penalty: i32,
    has_internal_ascii: bool,
    orig_cost: i32,
    orig_reading: &str,
    orig_finished: &str,
) {
    let bonus = if history
        .get(&candidate.reading, &candidate.surface)
        .is_some()
    {
        HISTORY_BONUS
    } else {
        0
    };
    let total = lang_cost
        .saturating_add(romaji_penalty)
        .saturating_sub(bonus);
    if total > max_allowed_cost(candidate.reading.chars().count()) {
        return;
    }
    if !has_internal_ascii && total.saturating_add(MIN_IMPROVEMENT_MARGIN) >= orig_cost {
        return;
    }
    if candidate.surface == orig_reading || candidate.surface == orig_finished {
        return;
    }
    candidate.cost = total;
    candidate.source = CandidateSource::TypoCorrection;
    accepted.push(candidate);
}

/// Suggests typo-corrected candidates for `raw_keys`, best first, at most
/// `limit`.
pub(crate) fn correct_typos(
    engine: &Engine,
    raw_keys: &str,
    romaji_config: RomajiConfig,
    limit: usize,
) -> Vec<Candidate> {
    let raw = raw_keys.as_bytes();
    if limit == 0
        || raw.len() < MIN_ROMAJI_LEN
        || raw.len() > MAX_ROMAJI_LEN
        || raw
            .iter()
            .any(|&b| !(b.is_ascii_lowercase() || b == b'-' || b == b'\''))
    {
        return Vec::new();
    }

    let dict = engine.dictionary();
    let orig_finished = romaji_to_hiragana_with_config(raw_keys, romaji_config);
    let orig_reading = orig_finished.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let has_internal_ascii = orig_reading.bytes().any(|b| b.is_ascii_alphabetic());
    let user_dict = engine.active_user_dict();

    if !has_internal_ascii {
        if orig_reading.is_empty() {
            return Vec::new();
        }
        if dict.lookup_group(orig_reading).is_some() {
            return Vec::new();
        }
        if let Some(ud) = &user_dict {
            let orig_len = orig_reading.len();
            let mut complete = false;
            ud.for_each_prefix(orig_reading, |len, _| {
                if len == orig_len {
                    complete = true;
                }
            });
            let mut completed = false;
            ud.for_each_completion(orig_reading, |_, _| completed = true);
            if complete || completed {
                return Vec::new();
            }
        }
        let orig_chars = orig_reading.chars().count();
        for (reading, m) in dict.predictive_search(orig_reading, 8) {
            if reading.chars().count() <= orig_chars {
                continue;
            }
            let mut predictive = false;
            dict.for_each_group_entry(m.first, |e| {
                if engine.predict_ok(e.lid) {
                    predictive = true;
                }
            });
            if predictive {
                return Vec::new();
            }
        }
    }

    let orig_cost = if !has_internal_ascii {
        engine
            .viterbi_best_path(orig_reading)
            .map_or(i32::MAX / 4, |(cost, _, _)| cost)
    } else {
        i32::MAX / 4
    };

    // Convert each romaji candidate to trimmed kana, keeping the cheapest
    // romaji penalty for every (kana, trailing-pending) pair.
    let mut kana_candidates: FxHashMap<(String, bool), i32> = FxHashMap::default();
    for state in generate_romaji_candidates(dict, raw) {
        let Ok(romaji) = std::str::from_utf8(state.romaji()) else {
            continue;
        };
        let kana = romaji_to_hiragana_with_config(romaji, romaji_config);
        let trailing_bytes = kana
            .bytes()
            .rev()
            .take_while(u8::is_ascii_alphabetic)
            .count();
        if trailing_bytes > 1 {
            continue;
        }
        let had_trailing_pending = trailing_bytes == 1;
        let trimmed = &kana[..kana.len() - trailing_bytes];
        if trimmed.is_empty() || trimmed.bytes().any(|b| b.is_ascii_alphabetic()) {
            continue;
        }
        if !had_trailing_pending && trimmed == orig_reading {
            continue;
        }
        let romaji_penalty = state
            .edit_cost
            .saturating_add((state.lm_delta / 4).max(-500));
        kana_candidates
            .entry((trimmed.to_string(), had_trailing_pending))
            .and_modify(|best| *best = (*best).min(romaji_penalty))
            .or_insert(romaji_penalty);
    }

    let mut kana_candidates: Vec<(String, bool, i32)> = kana_candidates
        .into_iter()
        .map(|((kana, trailing), penalty)| (kana, trailing, penalty))
        .collect();
    kana_candidates.sort_by_key(|(_, _, penalty)| *penalty);

    let history = engine.history_read();
    let mut accepted: Vec<Candidate> = Vec::new();
    let mut viterbi_tried = 0usize;

    for (kana, had_trailing_pending, romaji_penalty) in kana_candidates {
        let kana_chars = kana.chars().count();
        let mut found_complete = false;

        // (a) Exact dictionary / user dictionary match.
        if !had_trailing_pending {
            if let Some(first) = dict.lookup_group(&kana) {
                let mut matches: Vec<(i32, String)> = Vec::new();
                dict.for_each_group_entry(first, |e| {
                    if !engine.predict_ok(e.lid) {
                        return;
                    }
                    let lang_cost = entry_lang_cost(engine, e.cost as i32, e.lid, e.rid, dict);
                    let mut surface = String::new();
                    dict.push_entry_surface(&kana, e.tail, &mut surface);
                    matches.push((lang_cost, surface));
                });
                matches.sort_by_key(|(cost, _)| *cost);
                let mut seen: FxHashSet<String> = FxHashSet::default();
                for (lang_cost, surface) in matches.into_iter().take(2) {
                    if !seen.insert(surface.clone()) {
                        continue;
                    }
                    found_complete = true;
                    consider(
                        &mut accepted,
                        &history,
                        Candidate::new(
                            surface,
                            kana.clone(),
                            lang_cost,
                            CandidateSource::TypoCorrection,
                        ),
                        lang_cost,
                        romaji_penalty,
                        has_internal_ascii,
                        orig_cost,
                        orig_reading,
                        &orig_finished,
                    );
                }
            }
            if let Some(ud) = &user_dict {
                let kana_len = kana.len();
                ud.for_each_prefix(&kana, |len, entry| {
                    if len != kana_len {
                        return;
                    }
                    found_complete = true;
                    let lang_cost = entry_lang_cost(engine, entry.cost, entry.lid, entry.rid, dict);
                    consider(
                        &mut accepted,
                        &history,
                        Candidate::new(
                            entry.word.as_str(),
                            kana.as_str(),
                            lang_cost,
                            CandidateSource::TypoCorrection,
                        ),
                        lang_cost,
                        romaji_penalty,
                        has_internal_ascii,
                        orig_cost,
                        orig_reading,
                        &orig_finished,
                    );
                });
            }
        }

        // (b) Dictionary / user dictionary completion.
        if kana_chars >= 3 {
            let mut best: Option<(i32, String, String)> = None;
            for (reading, m) in dict.predictive_search(&kana, MAX_PREDICT_PER_KANA) {
                let reading_chars = reading.chars().count();
                if reading_chars <= kana_chars {
                    continue;
                }
                let extra = (reading_chars - kana_chars) as i32;
                dict.for_each_group_entry(m.first, |e| {
                    if !engine.predict_ok(e.lid) {
                        return;
                    }
                    let lang_cost = entry_lang_cost(engine, e.cost as i32, e.lid, e.rid, dict)
                        + COMPLETION_PENALTY
                        + TYPO_PREDICT_EXTRA_CHAR_COST * (extra - 1);
                    let mut surface = String::new();
                    dict.push_entry_surface(&reading, e.tail, &mut surface);
                    let replace = best.as_ref().is_none_or(|(cost, _, _)| lang_cost < *cost);
                    if replace {
                        best = Some((lang_cost, reading.clone(), surface));
                    }
                });
            }
            if let Some(ud) = &user_dict {
                ud.for_each_completion(&kana, |reading, entry| {
                    let extra = (reading.chars().count() - kana_chars) as i32;
                    let lang_cost = entry_lang_cost(engine, entry.cost, entry.lid, entry.rid, dict)
                        + COMPLETION_PENALTY
                        + TYPO_PREDICT_EXTRA_CHAR_COST * (extra - 1);
                    let replace = best.as_ref().is_none_or(|(cost, _, _)| lang_cost < *cost);
                    if replace {
                        best = Some((lang_cost, reading.to_string(), entry.word.clone()));
                    }
                });
            }
            if let Some((lang_cost, reading, surface)) = best {
                consider(
                    &mut accepted,
                    &history,
                    Candidate::new(surface, reading, lang_cost, CandidateSource::TypoCorrection),
                    lang_cost,
                    romaji_penalty,
                    has_internal_ascii,
                    orig_cost,
                    orig_reading,
                    &orig_finished,
                );
            }
        }

        // (c) Lightweight Viterbi for a reading the dictionary can compose.
        if !had_trailing_pending && !found_complete && viterbi_tried < MAX_KANA_VITERBI {
            viterbi_tried += 1;
            if let Some((_, has_unknown_node, candidate)) = engine.viterbi_best_path(&kana)
                && !has_unknown_node
            {
                let lang_cost = candidate.cost;
                consider(
                    &mut accepted,
                    &history,
                    candidate,
                    lang_cost,
                    romaji_penalty,
                    has_internal_ascii,
                    orig_cost,
                    orig_reading,
                    &orig_finished,
                );
            }
        }
    }

    accepted.sort_by_key(|c| c.cost);
    let mut seen: FxHashSet<String> = FxHashSet::default();
    accepted.retain(|c| seen.insert(c.surface.clone()));
    accepted.truncate(limit);
    accepted
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_dict::mozc::parse_dictionary_tsv;
    use ime_dict::{ConnectionMatrix, DictionaryBuilder, parse_typing_tsv};

    use crate::engine::EngineConfig;
    use crate::testutil::subset_dictionary;
    use crate::user_dict::{UserDictEntry, UserDictionary, UserPos};

    /// A small but realistic typing model: common romaji trigrams are cheap and
    /// everything else falls back to an expensive default. Random insertions
    /// therefore rank below the intended sequences.
    const TYPO_MODEL_TSV: &str = "ari\t100\nrig\t100\niga\t100\ngat\t100\nato\t100\ntou\t100\n\
         ben\t100\nenk\t100\nnky\t100\nkyo\t100\nyou\t100\n\
         oha\t100\nhay\t100\nayo\t100\n\
         onn\t100\nnnn\t100\nnni\t100\nnic\t100\nich\t100\nchi\t100\nhih\t100\niha\t100\n\
         UNDEFINED\t5000\n";

    fn mini_dictionary(with_typo: bool, words: &[(&str, &str)]) -> Dictionary {
        let mut text = String::new();
        for (reading, surface) in words {
            text.push_str(reading);
            text.push_str("\t0\t0\t3000\t");
            text.push_str(surface);
            text.push('\n');
        }
        let mut builder = DictionaryBuilder::new();
        builder.add_entries(parse_dictionary_tsv(&text).0);
        builder.set_connection(ConnectionMatrix {
            size: 1,
            costs: vec![0],
        });
        builder.set_pos_names(vec!["BOS/EOS,*,*,*,*,*,*".to_string()]);
        if with_typo {
            builder.set_typing_model(parse_typing_tsv(TYPO_MODEL_TSV).expect("typing model"));
        }
        Dictionary::from_bytes(builder.build().expect("build dictionary")).expect("load dictionary")
    }

    fn typo_dictionary() -> Dictionary {
        mini_dictionary(
            true,
            &[
                ("こんにちは", "こんにちは"),
                ("ありがとう", "ありがとう"),
                ("べんきょう", "勉強"),
                ("おはよう", "おはよう"),
                ("きょう", "今日"),
                ("は", "は"),
                ("わたし", "私"),
                ("の", "の"),
            ],
        )
    }

    fn engine_with(dict: Dictionary) -> Engine {
        Engine::new(dict, EngineConfig::default()).expect("engine")
    }

    fn correct(engine: &Engine, raw: &str) -> Vec<Candidate> {
        engine.correct_typos(raw, RomajiConfig::default(), 10)
    }

    fn assert_corrected(engine: &Engine, raw: &str, reading: &str, surface: &str) {
        let candidates = correct(engine, raw);
        assert!(
            candidates.iter().any(|c| {
                c.source == CandidateSource::TypoCorrection
                    && c.reading == reading
                    && c.surface == surface
            }),
            "raw {raw}: expected {surface} ({reading}), got {:?}",
            candidates
                .iter()
                .map(|c| (c.surface.as_str(), c.reading.as_str(), c.cost))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn qwerty_neighbors_are_symmetric_and_cover_the_rows() {
        for &b in b"qwertyuiopasdfghjklzxcvbnm-" {
            for &n in qwerty_neighbors(b) {
                assert!(
                    qwerty_neighbors(n).contains(&b),
                    "{b} lists {n} but not vice versa"
                );
            }
        }
        assert_eq!(qwerty_neighbors(b'q'), b"wa");
        assert_eq!(qwerty_neighbors(b'a'), b"qwsz");
        assert_eq!(qwerty_neighbors(b'z'), b"asx");
        assert_eq!(qwerty_neighbors(b'n'), b"hjbm");
        assert_eq!(qwerty_neighbors(b'-'), b"p");
        assert!(qwerty_neighbors(b'!').is_empty());
    }

    #[test]
    fn corrects_the_four_requested_typos() {
        let engine = engine_with(typo_dictionary());
        assert_corrected(&engine, "kpnnichiha", "こんにちは", "こんにちは");
        assert_corrected(&engine, "arigaotu", "ありがとう", "ありがとう");
        assert_corrected(&engine, "benkyuou", "べんきょう", "勉強");
        assert_corrected(&engine, "ohayu", "おはよう", "おはよう");
    }

    #[test]
    fn corrects_with_the_builtin_fallback_without_a_typo_section() {
        let engine = engine_with(subset_dictionary());
        assert_corrected(&engine, "tpukyou", "とうきょう", "東京");
        assert_corrected(&engine, "tneki", "てんき", "天気");
        assert_corrected(&engine, "nihogno", "にほんご", "日本語");
        assert_corrected(&engine, "nyuuuryoku", "にゅうりょく", "入力");
    }

    #[test]
    fn leaves_correct_input_alone() {
        let engine = engine_with(typo_dictionary());
        for raw in [
            "konnnichiha",
            "arigatou",
            "benkyou",
            "ohayou",
            "kyouha",
            "watashino",
        ] {
            assert!(
                correct(&engine, raw).is_empty(),
                "raw {raw}: {:?}",
                correct(&engine, raw)
            );
        }
    }

    #[test]
    fn rejects_out_of_range_and_non_romaji_input() {
        let engine = engine_with(typo_dictionary());
        for raw in [
            "",
            "a",
            "ab",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "abc123",
            "あいう",
            "ABC",
        ] {
            assert!(correct(&engine, raw).is_empty(), "raw {raw}");
        }
    }

    #[test]
    fn corrects_user_dictionary_words() {
        let engine = engine_with(subset_dictionary());
        engine.set_user_dictionary(UserDictionary {
            version: 1,
            entries: vec![UserDictEntry {
                reading: "ぷろぐらむ".to_string(),
                word: "プログラム".to_string(),
                pos: UserPos::Noun,
            }],
        });
        assert_corrected(&engine, "puroguraamu", "ぷろぐらむ", "プログラム");
    }

    #[test]
    fn learned_correction_uses_the_intended_reading() {
        let engine = engine_with(typo_dictionary());
        let candidates = correct(&engine, "benkyuou");
        let best = candidates.first().expect("corrected candidate");
        assert_eq!(best.reading, "べんきょう");
        assert_eq!(best.surface, "勉強");
        engine.learn(best);

        let learned = engine.predict("べんき", 10);
        assert!(
            learned.iter().any(|c| {
                c.source == CandidateSource::History
                    && c.reading == "べんきょう"
                    && c.surface == "勉強"
            }),
            "history: {:?}",
            learned
                .iter()
                .map(|c| (c.surface.as_str(), c.reading.as_str(), c.source))
                .collect::<Vec<_>>()
        );
        let typo_reading = engine.predict("べんきゅ", 10);
        assert!(
            !typo_reading
                .iter()
                .any(|c| c.reading == "べんきゅう" && c.surface == "勉強"),
            "typo reading was learned: {:?}",
            typo_reading
                .iter()
                .map(|c| (c.surface.as_str(), c.reading.as_str()))
                .collect::<Vec<_>>()
        );
    }
}
