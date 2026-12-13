//! Romaji typo correction.
//!
//! A left-to-right beam search over the raw key sequence proposes corrected
//! romaji strings (adjacent-key substitutions, transpositions, deletions, and
//! insertions). Each romaji candidate is converted to kana and scored against
//! the dictionary, its predictions, and a lightweight Viterbi pass. The
//! dictionary's `TYPO` section, when present, provides a per-keystroke language
//! model; otherwise a small built-in fallback favours natural romaji.

use std::cell::RefCell;

use ime_dict::Dictionary;
use ime_dict::typing::{TYPO_ALPHA, TYPO_TABLE_LEN, typo_sym_index};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::candidate::{Candidate, CandidateSource};
use crate::engine::Engine;
use crate::history::UserHistory;
use crate::romaji::{romaji_to_hiragana_into, romaji_to_hiragana_with_config};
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

/// O(1) language-model step costs: one flat-table lookup when the dictionary
/// carries a `TYPO` section, otherwise the general backoff walk.
struct TypoLm<'a> {
    dict: &'a Dictionary,
    table: Option<&'a [u16; TYPO_TABLE_LEN]>,
    base_cost: i32,
}

impl TypoLm<'_> {
    #[inline]
    fn step_delta(&self, prev2: u8, prev1: u8, cur: u8) -> i32 {
        if let Some(table) = self.table
            && let (Some(i2), Some(i1), Some(ic)) = (
                typo_sym_index(prev2),
                typo_sym_index(prev1),
                typo_sym_index(cur),
            )
        {
            let plane = TYPO_ALPHA * TYPO_ALPHA;
            return i32::from(table[i2 * plane + i1 * TYPO_ALPHA + ic]) - self.base_cost;
        }
        lm_step_delta(self.dict, prev2, prev1, cur)
    }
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
    fn push_byte(&mut self, b: u8, lm: &TypoLm<'_>) {
        if (self.len as usize) < self.buf.len() {
            self.lm_delta =
                self.lm_delta
                    .saturating_add(lm.step_delta(self.prev2(), self.prev1(), b));
            self.buf[self.len as usize] = b;
            self.len += 1;
            debug_assert!(self.buf[self.len as usize..].iter().all(|&x| x == 0));
        }
    }
}

/// Recomputes the LM delta of a whole buffer (used after inserting an `n`).
fn lm_delta_of(lm: &TypoLm<'_>, buf: &[u8]) -> i32 {
    let mut delta = 0i32;
    for (i, &b) in buf.iter().enumerate() {
        let prev2 = if i >= 2 { buf[i - 2] } else { 0 };
        let prev1 = if i >= 1 { buf[i - 1] } else { 0 };
        delta = delta.saturating_add(lm.step_delta(prev2, prev1, b));
    }
    delta
}

/// Reusable buffers for the typo beam search and its dictionary scoring.
#[derive(Default)]
struct TypoScratch {
    /// Three-slot ring buffer: position `i` lives in `beams[i % 3]`.
    beams: [Vec<BeamState>; 3],
    dedup_map: FxHashMap<([u8; 32], u8), usize>,
    dedup_out: Vec<BeamState>,
    kana_buf: String,
    surface_buf: String,
    kana_map: FxHashMap<(String, bool), i32>,
    kana_candidates: Vec<(String, bool, i32)>,
    exact_matches: Vec<(i32, String)>,
}

thread_local! {
    static TYPO_SCRATCH: RefCell<TypoScratch> = RefCell::new(TypoScratch::default());
}

/// Deduplicates `states` by `(buf, len)`, keeping the lowest `beam_score` for
/// each key, and writes the survivors to `out`.
fn dedup_into(
    states: impl IntoIterator<Item = BeamState>,
    map: &mut FxHashMap<([u8; 32], u8), usize>,
    out: &mut Vec<BeamState>,
) {
    map.clear();
    out.clear();
    for state in states {
        let key = (state.buf, state.len);
        if let Some(&idx) = map.get(&key) {
            if state.beam_score() < out[idx].beam_score() {
                out[idx] = state;
            }
        } else {
            map.insert(key, out.len());
            out.push(state);
        }
    }
}

/// Prunes one beam before expanding it. The unedited state is always kept.
fn tidy_for_expansion(
    states: &mut Vec<BeamState>,
    map: &mut FxHashMap<([u8; 32], u8), usize>,
    dedup_out: &mut Vec<BeamState>,
) {
    map.clear();
    dedup_out.clear();
    let mut unedited: Option<BeamState> = None;
    for &state in states.iter() {
        if state.edits == 0 {
            if unedited.is_none_or(|s| state.beam_score() < s.beam_score()) {
                unedited = Some(state);
            }
            continue;
        }
        let key = (state.buf, state.len);
        if let Some(&idx) = map.get(&key) {
            if state.beam_score() < dedup_out[idx].beam_score() {
                dedup_out[idx] = state;
            }
        } else {
            map.insert(key, dedup_out.len());
            dedup_out.push(state);
        }
    }
    if dedup_out.len() > BEAM_WIDTH {
        dedup_out.select_nth_unstable_by(BEAM_WIDTH, |a, b| {
            a.beam_score()
                .cmp(&b.beam_score())
                .then_with(|| a.romaji().cmp(b.romaji()))
        });
        dedup_out.truncate(BEAM_WIDTH);
    }
    states.clear();
    if let Some(state) = unedited {
        states.push(state);
    }
    states.extend_from_slice(dedup_out);
}

fn push_unique(buf: &mut [u8; 8], count: &mut usize, b: u8) {
    if *count < buf.len() && !buf[..*count].contains(&b) {
        buf[*count] = b;
        *count += 1;
    }
}

/// Generates corrected romaji candidates from `raw` into `scratch.dedup_out`,
/// cheapest first.
fn generate_romaji_candidates(lm: &TypoLm<'_>, raw: &[u8], scratch: &mut TypoScratch) {
    let n = raw.len();
    for beam in &mut scratch.beams {
        beam.clear();
    }
    scratch.beams[0].push(BeamState::EMPTY);

    for i in 0..n {
        let slot = i % 3;
        let next_slot = (i + 1) % 3;
        let skip_slot = (i + 2) % 3;
        tidy_for_expansion(
            &mut scratch.beams[slot],
            &mut scratch.dedup_map,
            &mut scratch.dedup_out,
        );
        let mut states = std::mem::take(&mut scratch.beams[slot]);
        for state in states.iter().copied() {
            // 1. Keep the typed key.
            if state.can_push(1) {
                let mut next = state;
                next.push_byte(raw[i], lm);
                scratch.beams[next_slot].push(next);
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
                    next.push_byte(c, lm);
                    scratch.beams[next_slot].push(next);
                }
            }

            // 3. Delete the key.
            let del_cost = state.edit_cost + COST_DELETE;
            if del_cost <= MAX_EDIT_COST {
                let mut next = state;
                next.edits += 1;
                next.edit_cost = del_cost;
                scratch.beams[next_slot].push(next);
            }

            // 4. Swap with the next key.
            let trans_cost = state.edit_cost + COST_TRANSPOSE;
            if i + 1 < n && raw[i] != raw[i + 1] && trans_cost <= MAX_EDIT_COST && state.can_push(2)
            {
                let mut next = state;
                next.edits += 1;
                next.edit_cost = trans_cost;
                next.push_byte(raw[i + 1], lm);
                next.push_byte(raw[i], lm);
                scratch.beams[skip_slot].push(next);
            }

            // 5. Insert a key before the current one and keep the current one.
            let insert_cost = state.edit_cost + COST_INSERT;
            if insert_cost <= MAX_EDIT_COST && state.can_push(2) {
                if state.edits == 0 {
                    for &c in b"abcdefghijklmnopqrstuvwxyz-" {
                        let mut next = state;
                        next.edits += 1;
                        next.edit_cost = insert_cost;
                        next.push_byte(c, lm);
                        next.push_byte(raw[i], lm);
                        scratch.beams[next_slot].push(next);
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
                        next.push_byte(c, lm);
                        next.push_byte(raw[i], lm);
                        scratch.beams[next_slot].push(next);
                    }
                }
            }
        }
        states.clear();
        scratch.beams[slot] = states;
    }

    let final_slot = n % 3;

    // Word-final insertion: complete an unfinished reading with a vowel.
    {
        let cur = &mut scratch.beams[final_slot];
        let orig_len = cur.len();
        for idx in 0..orig_len {
            let state = cur[idx];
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
                next.push_byte(c, lm);
                cur.push(next);
            }
        }
    }

    // `nn` completion: insert a third `n` before a vowel or `y` so the second
    // `n` becomes the start of the next kana instead of a trailing ん.
    {
        let cur = &mut scratch.beams[final_slot];
        let orig_len = cur.len();
        for idx in 0..orig_len {
            let state = cur[idx];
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
                next.lm_delta = lm_delta_of(lm, &next.buf[..next.len as usize]);
                debug_assert!(next.buf[next.len as usize..].iter().all(|&x| x == 0));
                cur.push(next);
            }
        }
    }

    let mut final_states = std::mem::take(&mut scratch.beams[final_slot]);
    dedup_into(
        final_states
            .iter()
            .copied()
            .filter(|s| s.edits > 0 || s.nn_completed),
        &mut scratch.dedup_map,
        &mut scratch.dedup_out,
    );
    final_states.clear();
    scratch.beams[final_slot] = final_states;
    if scratch.dedup_out.len() > MAX_ROMAJI_CANDIDATES {
        scratch
            .dedup_out
            .select_nth_unstable_by(MAX_ROMAJI_CANDIDATES, |a, b| {
                a.beam_score()
                    .cmp(&b.beam_score())
                    .then_with(|| a.romaji().cmp(b.romaji()))
            });
        scratch.dedup_out.truncate(MAX_ROMAJI_CANDIDATES);
    }
    scratch.dedup_out.sort_by(|a, b| {
        a.beam_score()
            .cmp(&b.beam_score())
            .then_with(|| a.romaji().cmp(b.romaji()))
    });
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
    TYPO_SCRATCH.with(|cell| match cell.try_borrow_mut() {
        Ok(mut scratch) => correct_typos_with(engine, raw_keys, romaji_config, limit, &mut scratch),
        // Re-entered on this thread: use a fresh scratch.
        Err(_) => correct_typos_with(
            engine,
            raw_keys,
            romaji_config,
            limit,
            &mut TypoScratch::default(),
        ),
    })
}

fn correct_typos_with(
    engine: &Engine,
    raw_keys: &str,
    romaji_config: RomajiConfig,
    limit: usize,
    scratch: &mut TypoScratch,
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
        let mut has_prediction = false;
        dict.for_each_predictive(orig_reading, 8, |reading, first| {
            if reading.chars().count() <= orig_chars {
                return true;
            }
            let mut predictive = false;
            dict.for_each_group_entry(first, |e| {
                if engine.predict_ok(e.lid) {
                    predictive = true;
                }
            });
            if predictive {
                has_prediction = true;
                return false;
            }
            true
        });
        if has_prediction {
            return Vec::new();
        }
    }

    let orig_cost = if !has_internal_ascii {
        engine
            .viterbi_best_cost(orig_reading)
            .unwrap_or(i32::MAX / 4)
    } else {
        i32::MAX / 4
    };

    let table = engine.typing_step_table();
    let lm = TypoLm {
        dict,
        table,
        base_cost: dict.typing_base_cost() as i32,
    };
    generate_romaji_candidates(&lm, raw, scratch);

    // Convert each romaji candidate to trimmed kana, keeping the cheapest
    // romaji penalty for every (kana, trailing-pending) pair.
    scratch.kana_map.clear();
    for idx in 0..scratch.dedup_out.len() {
        let state = scratch.dedup_out[idx];
        let Ok(romaji) = std::str::from_utf8(state.romaji()) else {
            continue;
        };
        romaji_to_hiragana_into(romaji, romaji_config, &mut scratch.kana_buf);
        let trailing_bytes = scratch
            .kana_buf
            .bytes()
            .rev()
            .take_while(u8::is_ascii_alphabetic)
            .count();
        if trailing_bytes > 1 {
            continue;
        }
        let had_trailing_pending = trailing_bytes == 1;
        let trimmed = &scratch.kana_buf[..scratch.kana_buf.len() - trailing_bytes];
        if trimmed.is_empty() || trimmed.bytes().any(|b| b.is_ascii_alphabetic()) {
            continue;
        }
        if !had_trailing_pending && trimmed == orig_reading {
            continue;
        }
        let romaji_penalty = state
            .edit_cost
            .saturating_add((state.lm_delta / 4).max(-500));
        let key = (trimmed.to_string(), had_trailing_pending);
        scratch
            .kana_map
            .entry(key)
            .and_modify(|best| *best = (*best).min(romaji_penalty))
            .or_insert(romaji_penalty);
    }

    scratch.kana_candidates.clear();
    for ((kana, trailing), penalty) in scratch.kana_map.drain() {
        scratch.kana_candidates.push((kana, trailing, penalty));
    }
    scratch
        .kana_candidates
        .sort_by_key(|(_, _, penalty)| *penalty);
    let kana_candidates = std::mem::take(&mut scratch.kana_candidates);

    let history = engine.history_read();
    let mut accepted: Vec<Candidate> = Vec::new();
    let mut viterbi_tried = 0usize;

    for (kana, had_trailing_pending, romaji_penalty) in &kana_candidates {
        let kana_chars = kana.chars().count();
        let had_trailing_pending = *had_trailing_pending;
        let romaji_penalty = *romaji_penalty;
        let mut found_complete = false;

        // (a) Exact dictionary / user dictionary match.
        if !had_trailing_pending {
            if let Some(first) = dict.lookup_group(kana) {
                scratch.exact_matches.clear();
                dict.for_each_group_entry(first, |e| {
                    if !engine.predict_ok(e.lid) {
                        return;
                    }
                    let lang_cost = entry_lang_cost(engine, e.cost as i32, e.lid, e.rid, dict);
                    let mut surface = String::new();
                    dict.push_entry_surface(kana, e.tail, &mut surface);
                    scratch.exact_matches.push((lang_cost, surface));
                });
                scratch.exact_matches.sort_by_key(|(cost, _)| *cost);
                let kept = scratch.exact_matches.len().min(2);
                for k in 0..kept {
                    if (0..k).any(|j| scratch.exact_matches[j].1 == scratch.exact_matches[k].1) {
                        continue;
                    }
                    found_complete = true;
                    let (lang_cost, surface) = scratch.exact_matches[k].clone();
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
                ud.for_each_prefix(kana, |len, entry| {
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
            {
                let surface_buf = &mut scratch.surface_buf;
                dict.for_each_predictive(kana, MAX_PREDICT_PER_KANA, |reading, first| {
                    let reading_chars = reading.chars().count();
                    if reading_chars <= kana_chars {
                        return true;
                    }
                    let extra = (reading_chars - kana_chars) as i32;
                    dict.for_each_group_entry(first, |e| {
                        if !engine.predict_ok(e.lid) {
                            return;
                        }
                        let lang_cost = entry_lang_cost(engine, e.cost as i32, e.lid, e.rid, dict)
                            + COMPLETION_PENALTY
                            + TYPO_PREDICT_EXTRA_CHAR_COST * (extra - 1);
                        if best.as_ref().is_some_and(|(cost, _, _)| lang_cost >= *cost) {
                            return;
                        }
                        surface_buf.clear();
                        dict.push_entry_surface(reading, e.tail, surface_buf);
                        best = Some((lang_cost, reading.to_string(), surface_buf.clone()));
                    });
                    true
                });
            }
            if let Some(ud) = &user_dict {
                ud.for_each_completion(kana, |reading, entry| {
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
            let mut max_lang = max_allowed_cost(kana_chars)
                .saturating_add(HISTORY_BONUS)
                .saturating_sub(romaji_penalty);
            if !has_internal_ascii {
                max_lang = max_lang.min(
                    orig_cost
                        .saturating_sub(MIN_IMPROVEMENT_MARGIN)
                        .saturating_add(HISTORY_BONUS)
                        .saturating_sub(romaji_penalty)
                        .saturating_sub(1),
                );
            }
            if let Some((_, _, candidate)) = engine.viterbi_best_path_bounded(kana, max_lang) {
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

    scratch.kana_candidates = kana_candidates;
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
    fn typo_lm_table_matches_general_backoff() {
        let dict = typo_dictionary();
        let table = dict.build_typing_step_table().expect("typing table");
        let base_cost = dict.typing_base_cost() as i32;
        let fast = TypoLm {
            dict: &dict,
            table: Some(&table),
            base_cost,
        };
        let slow = TypoLm {
            dict: &dict,
            table: None,
            base_cost,
        };
        let symbols: Vec<u8> = std::iter::once(0)
            .chain(b'a'..=b'z')
            .chain(*b"-'")
            .collect();
        for &prev2 in &symbols {
            for &prev1 in &symbols {
                for &cur in &symbols {
                    assert_eq!(
                        fast.step_delta(prev2, prev1, cur),
                        slow.step_delta(prev2, prev1, cur),
                        "prev2={prev2} prev1={prev1} cur={cur}"
                    );
                }
            }
        }
    }

    #[test]
    fn romaji_candidates_match_between_table_and_fallback() {
        let dict = typo_dictionary();
        let table = dict.build_typing_step_table().expect("typing table");
        let base_cost = dict.typing_base_cost() as i32;
        let fast = TypoLm {
            dict: &dict,
            table: Some(&table),
            base_cost,
        };
        let slow = TypoLm {
            dict: &dict,
            table: None,
            base_cost,
        };
        let mut fast_scratch = TypoScratch::default();
        let mut slow_scratch = TypoScratch::default();
        for raw in [
            "kpnnichiha",
            "arigaotu",
            "benkyuou",
            "ohayu",
            "konnnichiha",
            "nyuuuryoku",
        ] {
            generate_romaji_candidates(&fast, raw.as_bytes(), &mut fast_scratch);
            generate_romaji_candidates(&slow, raw.as_bytes(), &mut slow_scratch);
            let fast_items: Vec<_> = fast_scratch
                .dedup_out
                .iter()
                .map(|s| {
                    (
                        s.romaji().to_vec(),
                        s.edits,
                        s.edit_cost,
                        s.lm_delta,
                        s.nn_completed,
                    )
                })
                .collect();
            let slow_items: Vec<_> = slow_scratch
                .dedup_out
                .iter()
                .map(|s| {
                    (
                        s.romaji().to_vec(),
                        s.edits,
                        s.edit_cost,
                        s.lm_delta,
                        s.nn_completed,
                    )
                })
                .collect();
            assert_eq!(fast_items, slow_items, "raw {raw}");
        }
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
