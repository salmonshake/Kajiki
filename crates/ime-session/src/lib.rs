//! Input session: the state machine between key events and the text client.
//! It knows nothing about macOS; ime-bridge maps NSEvent to `Key` and applies `Response`.

use ime_core::{
    Candidate, CandidateSource, Composer, Conversion, Engine, RomajiConfig, Settings, YenKey,
};

/// A key event, already decoded by the bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Space,
    Enter,
    Backspace,
    Escape,
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
    ShiftLeft,
    ShiftRight,
    Eisu,
    Kana,
    ModeHiragana,
    ModeKatakana,
    ModeFullWidthRoman,
    ModeHalfWidthKatakana,
    Tab,
    /// The JIS `¥` key.
    Yen,
}

/// Candidates per page in the list layout.
pub const CANDIDATE_LIST_PAGE_SIZE: usize = 9;
/// Columns in the grid layout.
pub const CANDIDATE_GRID_COLS: usize = 4;
/// Rows in the grid layout.
pub const CANDIDATE_GRID_ROWS: usize = 9;
/// Candidates per page in the grid layout.
pub const CANDIDATE_GRID_PAGE_SIZE: usize = CANDIDATE_GRID_COLS * CANDIDATE_GRID_ROWS;

/// From this many typed chars, the conversion of the whole input comes first.
const REALTIME_FIRST_CHARS: usize = 4;

/// Longest composition accepted, in chars of the preedit (Mozc's limit is of
/// the same order).
pub const MAX_COMPOSING_CHARS: usize = 512;

/// Maximum number of typo-correction candidates appended to predictions.
const MAX_TYPO_CANDIDATES: usize = 3;

/// What the session needs from the conversion engine (a fake in tests).
pub trait Converter {
    fn convert(&self, reading: &str) -> Conversion;
    /// Returns the best whole-reading candidate (same as `convert(reading).candidates.into_iter().next()`).
    fn convert_best(&self, reading: &str) -> Option<Candidate> {
        self.convert(reading).candidates.into_iter().next()
    }
    fn learn(&self, candidate: &Candidate);
    /// Records a user segment-boundary edit (char lengths before and after).
    fn learn_boundaries(
        &self,
        _reading: &str,
        _initial_lengths: &[usize],
        _final_lengths: &[usize],
    ) {
    }
    /// Completions of a partly typed reading, best first. Default: none.
    fn predict(&self, _prefix: &str, _limit: usize) -> Vec<Candidate> {
        Vec::new()
    }

    /// Next-word (zero-query) predictions after committing `prev_surface`.
    fn predict_next(&self, _prev_surface: &str, _limit: usize) -> Vec<Candidate> {
        Vec::new()
    }
    /// Records that `next_surface` was committed right after `prev_surface`.
    fn learn_next_word(&self, _prev_surface: &str, _next_surface: &str) {}

    /// Typo-corrected candidates for a raw romaji key sequence, best first.
    /// Default: none.
    fn correct_typos(
        &self,
        _raw_keys: &str,
        _romaji_config: RomajiConfig,
        _limit: usize,
    ) -> Vec<Candidate> {
        Vec::new()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Hiragana,
    Katakana,
    FullWidthRoman,
    HalfWidthKatakana,
    Direct,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentStyle {
    Input,
    Converted,
    Focused,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreeditPart {
    pub text: String,
    pub style: SegmentStyle,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Preedit {
    pub parts: Vec<PreeditPart>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateView {
    pub items: Vec<Candidate>,
    pub selected: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PredictionView {
    pub items: Vec<Candidate>,
    pub selected: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Response {
    /// false: the key was not consumed and the client should handle it.
    pub handled: bool,
    /// Text to insert (commit) before showing `preedit`.
    pub commit: Option<String>,
    /// The marked text after this key (empty = none).
    pub preedit: Preedit,
    /// The candidate window, when it is open.
    pub candidates: Option<CandidateView>,
    /// Set when the input mode changed on this key.
    pub mode_changed: Option<Mode>,
    /// Predictions for the text being typed (composing only).
    pub predictions: Option<PredictionView>,
}

pub struct Session<C: Converter> {
    converter: C,
    mode: Mode,
    state: State,
    prediction: Option<PredictionView>,
    pred_cache: Option<PredictionCache>,
    /// The last committed surface eligible as a bigram predecessor.
    prev_learnable: Option<String>,
    settings: Settings,
    secret_mode: bool,
}

struct PredictionCache {
    reading: String,
    limit: usize,
    conversion: Option<Candidate>,
    completions: Vec<Candidate>,
}

enum State {
    Empty,
    Composing(Composer),
    Converting(Converting),
}

struct Seg {
    reading: String,
    candidates: Vec<Candidate>,
    selected: usize,
}

struct Converting {
    segments: Vec<Seg>,
    focus: usize,
    window_open: bool,
    /// Char lengths of the segments when conversion started.
    initial_lengths: Vec<usize>,
    /// Whether a `ShiftLeft`/`ShiftRight` edit changed the segments.
    resized: bool,
}

impl Converter for Engine {
    fn convert(&self, reading: &str) -> Conversion {
        self.convert(reading)
    }

    fn convert_best(&self, reading: &str) -> Option<Candidate> {
        self.convert_best(reading)
    }

    fn learn(&self, candidate: &Candidate) {
        self.learn(candidate);
    }

    fn learn_boundaries(&self, reading: &str, initial_lengths: &[usize], final_lengths: &[usize]) {
        self.learn_boundaries(reading, initial_lengths, final_lengths);
    }

    fn predict(&self, prefix: &str, limit: usize) -> Vec<Candidate> {
        self.predict(prefix, limit)
    }

    fn predict_next(&self, prev_surface: &str, limit: usize) -> Vec<Candidate> {
        self.predict_next(prev_surface, limit)
    }

    fn learn_next_word(&self, prev_surface: &str, next_surface: &str) {
        self.learn_next_word(prev_surface, next_surface);
    }

    fn correct_typos(
        &self,
        raw_keys: &str,
        romaji_config: RomajiConfig,
        limit: usize,
    ) -> Vec<Candidate> {
        self.correct_typos(raw_keys, romaji_config, limit)
    }
}

impl<T: Converter + ?Sized> Converter for std::sync::Arc<T> {
    fn convert(&self, reading: &str) -> Conversion {
        (**self).convert(reading)
    }

    fn convert_best(&self, reading: &str) -> Option<Candidate> {
        (**self).convert_best(reading)
    }

    fn learn(&self, candidate: &Candidate) {
        (**self).learn(candidate);
    }

    fn learn_boundaries(&self, reading: &str, initial_lengths: &[usize], final_lengths: &[usize]) {
        (**self).learn_boundaries(reading, initial_lengths, final_lengths);
    }

    fn predict(&self, prefix: &str, limit: usize) -> Vec<Candidate> {
        (**self).predict(prefix, limit)
    }

    fn predict_next(&self, prev_surface: &str, limit: usize) -> Vec<Candidate> {
        (**self).predict_next(prev_surface, limit)
    }

    fn learn_next_word(&self, prev_surface: &str, next_surface: &str) {
        (**self).learn_next_word(prev_surface, next_surface);
    }

    fn correct_typos(
        &self,
        raw_keys: &str,
        romaji_config: RomajiConfig,
        limit: usize,
    ) -> Vec<Candidate> {
        (**self).correct_typos(raw_keys, romaji_config, limit)
    }
}

impl Preedit {
    pub fn text(&self) -> String {
        let mut out = String::new();
        for part in &self.parts {
            out.push_str(&part.text);
        }
        out
    }

    pub fn is_empty(&self) -> bool {
        self.parts.iter().all(|p| p.text.is_empty())
    }

    /// UTF-16 offset of the start of the Focused part, or of the end when none is focused.
    pub fn focus_utf16(&self) -> usize {
        let mut offset = 0;
        for part in &self.parts {
            if part.style == SegmentStyle::Focused {
                return offset;
            }
            offset += part.text.encode_utf16().count();
        }
        offset
    }
}

impl<C: Converter> Session<C> {
    pub fn new(converter: C) -> Self {
        Self {
            converter,
            mode: Mode::Hiragana,
            state: State::Empty,
            prediction: None,
            pred_cache: None,
            prev_learnable: None,
            settings: Settings::default(),
            secret_mode: false,
        }
    }

    pub fn with_settings(converter: C, settings: Settings) -> Self {
        Self {
            converter,
            mode: Mode::Hiragana,
            state: State::Empty,
            prediction: None,
            pred_cache: None,
            prev_learnable: None,
            settings: settings.normalized(),
            secret_mode: false,
        }
    }

    pub fn settings(&self) -> Settings {
        self.settings
    }

    /// Whether learning is temporarily suppressed by `secret_mode`.
    pub fn secret_mode(&self) -> bool {
        self.secret_mode
    }

    /// Turns the temporary "do not learn" mode on or off. It does not reset on
    /// `set_settings`.
    pub fn set_secret_mode(&mut self, enabled: bool) {
        self.secret_mode = enabled;
        if enabled {
            self.prev_learnable = None;
        }
    }

    /// Whether the current state allows recording selected candidates.
    fn should_learn(&self) -> bool {
        self.settings.learning_enabled && !self.secret_mode
    }

    pub fn set_settings(&mut self, settings: Settings) {
        let settings = settings.normalized();
        self.settings = settings;
        if !self.should_learn() {
            self.prev_learnable = None;
        }
        self.pred_cache = None;
        if let State::Composing(composer) = &mut self.state {
            composer.set_config(settings.romaji());
        }
        if matches!(self.state, State::Composing(_)) {
            self.update_prediction();
        }
        if matches!(self.state, State::Empty)
            && (!settings.prediction_enabled || !settings.next_word_prediction_enabled)
        {
            self.prediction = None;
        }
        if matches!(self.state, State::Empty) && !self.mode_enabled(self.mode) {
            self.mode = Mode::Hiragana;
        }
    }

    /// Dismisses an unselected zero-query prediction panel (e.g. on an unmapped
    /// shortcut such as Cmd+S). Returns `true` if a panel was dismissed.
    pub fn dismiss_zero_query(&mut self) -> bool {
        if matches!(self.state, State::Empty)
            && self
                .prediction
                .as_ref()
                .is_some_and(|p| p.selected.is_none())
        {
            self.prediction = None;
            self.prev_learnable = None;
            return true;
        }
        false
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Whether `mode` can be selected with the current settings. Hiragana and
    /// Direct are always available; the other modes are optional.
    fn mode_enabled(&self, mode: Mode) -> bool {
        match mode {
            Mode::Hiragana | Mode::Direct => true,
            Mode::Katakana => self.settings.input_modes.katakana,
            Mode::FullWidthRoman => self.settings.input_modes.fullwidth_roman,
            Mode::HalfWidthKatakana => self.settings.input_modes.halfwidth_katakana,
        }
    }

    /// Renders a composing preedit in the current mode's display script.
    fn format_composing(&self, s: &str) -> String {
        match self.mode {
            Mode::Katakana => ime_core::kana::hiragana_to_katakana(s),
            Mode::HalfWidthKatakana => ime_core::kana::to_halfwidth_katakana(s),
            _ => s.to_string(),
        }
    }

    /// Switches the input mode from the IMK input menu. Re-selecting the
    /// current mode does nothing (no commit, no HUD).
    pub fn set_mode(&mut self, mode: Mode) -> Response {
        if self.mode == mode {
            return self.respond(false, None);
        }
        let commit = self.commit_all();
        self.mode = mode;
        let mut resp = self.respond(true, commit);
        resp.mode_changed = Some(mode);
        resp
    }

    pub fn handle(&mut self, key: Key) -> Response {
        let target = match key {
            Key::Eisu => Some(Mode::Direct),
            Key::Kana | Key::ModeHiragana => Some(Mode::Hiragana),
            Key::ModeKatakana => Some(Mode::Katakana),
            Key::ModeFullWidthRoman => Some(Mode::FullWidthRoman),
            Key::ModeHalfWidthKatakana => Some(Mode::HalfWidthKatakana),
            _ => None,
        };
        if let Some(target) = target {
            if !self.mode_enabled(target) {
                return self.respond(false, None);
            }
            let commit = if self.mode != target {
                self.commit_all()
            } else {
                None
            };
            self.mode = target;
            let mut resp = self.respond(true, commit);
            resp.mode_changed = Some(target);
            return resp;
        }

        if self.mode == Mode::Direct {
            if key == Key::Yen && self.settings.yen_key == YenKey::Backslash {
                return self.respond(true, Some("\\".to_string()));
            }
            return self.respond(false, None);
        }

        if self.mode == Mode::FullWidthRoman {
            match key {
                Key::Space => {
                    if !self.settings.space_halfwidth {
                        return self.respond(true, Some("\u{3000}".to_string()));
                    }
                    return self.respond(false, None);
                }
                Key::Yen => {
                    let yen = match self.settings.yen_key {
                        YenKey::Yen => "￥",
                        YenKey::Backslash => "＼",
                    };
                    return self.respond(true, Some(yen.to_string()));
                }
                Key::Char(c) if c.is_ascii_graphic() => {
                    return self.respond(
                        true,
                        Some(ime_core::kana::to_fullwidth_ascii(&c.to_string())),
                    );
                }
                _ => return self.respond(false, None),
            }
        }

        let key = match key {
            Key::Yen => Key::Char(self.settings.yen_key.as_char()),
            other => other,
        };

        match &mut self.state {
            State::Empty => self.handle_empty(key),
            State::Composing(_) => self.handle_composing(key),
            State::Converting(_) => self.handle_converting(key),
        }
    }

    fn handle_empty(&mut self, key: Key) -> Response {
        let selected = self.prediction.as_ref().and_then(|p| p.selected);
        if let Some(i) = selected {
            return match key {
                Key::Tab | Key::Down | Key::Space => {
                    if let Some(pred) = &mut self.prediction {
                        pred.selected = Some((i + 1) % pred.items.len());
                    }
                    self.respond(true, None)
                }
                Key::Up => {
                    if let Some(pred) = &mut self.prediction {
                        pred.selected = if i == 0 { None } else { Some(i - 1) };
                    }
                    self.respond(true, None)
                }
                Key::Escape => {
                    if let Some(pred) = &mut self.prediction {
                        pred.selected = None;
                    }
                    self.respond(true, None)
                }
                Key::Backspace => {
                    self.prediction = None;
                    self.respond(true, None)
                }
                Key::Enter => {
                    let Some(cand) = self
                        .prediction
                        .as_ref()
                        .and_then(|p| p.items.get(i))
                        .cloned()
                    else {
                        return self.respond(true, None);
                    };
                    self.prediction = None;
                    self.record_commit_bigram(&cand.surface);
                    self.update_next_word_prediction(&cand.surface);
                    self.respond(true, Some(cand.surface))
                }
                Key::Char(c) if !c.is_control() && !c.is_whitespace() => {
                    let Some(cand) = self
                        .prediction
                        .as_ref()
                        .and_then(|p| p.items.get(i))
                        .cloned()
                    else {
                        return self.respond(true, None);
                    };
                    self.prediction = None;
                    self.record_commit_bigram(&cand.surface);
                    let mut composer = Composer::with_config(self.settings.romaji());
                    composer.push(c);
                    self.state = State::Composing(composer);
                    self.update_prediction();
                    self.respond(true, Some(cand.surface))
                }
                // Left/Right/PageUp/PageDown etc. protect the marked text.
                _ => self.respond(true, None),
            };
        }

        if self.prediction.is_some() {
            // An unselected zero-query panel: only Tab and Escape are ours.
            return match key {
                Key::Tab => {
                    if let Some(pred) = &mut self.prediction {
                        pred.selected = Some(0);
                    }
                    self.respond(true, None)
                }
                Key::Escape => {
                    self.prediction = None;
                    self.respond(true, None)
                }
                Key::Char(c) if !c.is_control() && !c.is_whitespace() => {
                    self.prediction = None;
                    let mut composer = Composer::with_config(self.settings.romaji());
                    composer.push(c);
                    self.state = State::Composing(composer);
                    self.update_prediction();
                    self.respond(true, None)
                }
                Key::Space if !self.settings.space_halfwidth => {
                    self.prediction = None;
                    self.prev_learnable = None;
                    self.respond(true, Some("\u{3000}".to_string()))
                }
                // Everything else belongs to the editor: drop the panel and
                // pass the key through.
                _ => {
                    self.prediction = None;
                    self.prev_learnable = None;
                    self.respond(false, None)
                }
            };
        }

        // No prediction: keep the pre-existing empty behaviour, but an edit or
        // navigation key breaks the bigram chain.
        match key {
            Key::Space if !self.settings.space_halfwidth => {
                self.prev_learnable = None;
                self.respond(true, Some("\u{3000}".to_string()))
            }
            Key::Char(c) if !c.is_control() && !c.is_whitespace() => {
                let mut composer = Composer::with_config(self.settings.romaji());
                composer.push(c);
                self.state = State::Composing(composer);
                self.update_prediction();
                self.respond(true, None)
            }
            Key::Enter
            | Key::Backspace
            | Key::Left
            | Key::Right
            | Key::Up
            | Key::Down
            | Key::PageUp
            | Key::PageDown
            | Key::Space => {
                self.prev_learnable = None;
                self.respond(false, None)
            }
            _ => self.respond(false, None),
        }
    }

    /// Commits whatever is pending (the client lost focus). Learns converted candidates.
    pub fn commit_all(&mut self) -> Option<String> {
        self.pred_cache = None;
        let commit = if matches!(self.state, State::Converting(_)) {
            self.finish_converting()
        } else {
            match std::mem::replace(&mut self.state, State::Empty) {
                State::Empty => {
                    let committed = self
                        .prediction
                        .as_ref()
                        .and_then(|p| p.selected.and_then(|i| p.items.get(i)))
                        .map(|c| c.surface.clone());
                    if let Some(surface) = &committed {
                        self.record_commit_bigram(surface);
                    }
                    committed
                }
                State::Composing(mut composer) => {
                    let committed = self.format_composing(&composer.finish());
                    self.record_commit_bigram(&committed);
                    Some(committed)
                }
                State::Converting(_) => unreachable!(),
            }
        };
        // Losing focus or switching modes must not leave a zero-query panel up.
        self.prediction = None;
        self.prev_learnable = None;
        commit
    }

    /// Commits the converting state, learning the segments and the bigram, and
    /// returns the committed text.
    fn finish_converting(&mut self) -> Option<String> {
        if !matches!(self.state, State::Converting(_)) {
            return None;
        }
        let State::Converting(converting) = std::mem::replace(&mut self.state, State::Empty) else {
            unreachable!();
        };
        self.pred_cache = None;
        let committed: String = converting
            .segments
            .iter()
            .filter_map(|seg| seg.candidates.get(seg.selected))
            .map(|cand| cand.surface.as_str())
            .collect();
        // Judged on the whole commit first: a secret split over several
        // segments (each harmless alone) is not learned piece by piece.
        let learn = self.should_learn() && !ime_core::history::is_sensitive_text(&committed);
        if learn {
            for seg in &converting.segments {
                if let Some(cand) = seg.candidates.get(seg.selected) {
                    self.converter.learn(cand);
                }
            }
        }
        if learn && converting.resized {
            let final_lengths: Vec<usize> = converting
                .segments
                .iter()
                .map(|s| s.reading.chars().count())
                .collect();
            if final_lengths != converting.initial_lengths {
                let full_reading: String = converting
                    .segments
                    .iter()
                    .map(|s| s.reading.as_str())
                    .collect();
                self.converter.learn_boundaries(
                    &full_reading,
                    &converting.initial_lengths,
                    &final_lengths,
                );
            }
        }
        self.state = State::Empty;
        self.prediction = None;
        self.record_commit_bigram(&committed);
        Some(committed)
    }

    /// Records the committed surface as a bigram with its predecessor and makes
    /// it the predecessor for the next commit. Punctuation breaks the chain.
    fn record_commit_bigram(&mut self, committed: &str) {
        if !self.should_learn() {
            self.prev_learnable = None;
            return;
        }
        if ime_core::history::is_sensitive_text(committed) {
            self.prev_learnable = None;
            return;
        }
        if ime_core::history::is_bigram_surface(committed) {
            if let Some(prev) = self.prev_learnable.as_deref() {
                self.converter.learn_next_word(prev, committed);
            }
            self.prev_learnable = Some(committed.to_string());
        } else {
            self.prev_learnable = None;
        }
    }

    /// Refreshes the zero-query panel for the word that follows `committed`.
    fn update_next_word_prediction(&mut self, committed: &str) {
        if self.mode != Mode::Hiragana
            || !self.settings.prediction_enabled
            || !self.settings.next_word_prediction_enabled
        {
            self.prediction = None;
            return;
        }
        let items = self
            .converter
            .predict_next(committed, self.settings.prediction_count);
        self.prediction = if items.is_empty() {
            None
        } else {
            Some(PredictionView {
                items,
                selected: None,
            })
        };
    }

    /// The user clicked candidate `index` of the focused segment in the window.
    /// Same as pressing its digit: select it and close the window (see below).
    /// Out of range or not converting → `handled: false`, nothing changes.
    /// Commits prediction `index` (a click on the prediction panel), the same
    /// as choosing it with Tab and pressing Enter. Out of range or no panel →
    /// `handled: false`, nothing changes.
    pub fn select_prediction(&mut self, index: usize) -> Response {
        let valid = self
            .prediction
            .as_ref()
            .is_some_and(|p| index < p.items.len())
            && matches!(self.state, State::Empty | State::Composing(_));
        if !valid {
            return self.respond(false, None);
        }
        if let Some(p) = self.prediction.as_mut() {
            p.selected = Some(index);
        }
        self.handle(Key::Enter)
    }

    pub fn select_candidate(&mut self, index: usize) -> Response {
        self.choose_candidate(index)
            .unwrap_or_else(|| self.respond(false, None))
    }

    fn is_window_open(&self) -> bool {
        matches!(&self.state, State::Converting(conv) if conv.window_open)
    }

    fn choose_candidate(&mut self, index: usize) -> Option<Response> {
        let State::Converting(conv) = &mut self.state else {
            return None;
        };
        let seg = conv.segments.get_mut(conv.focus)?;
        if index >= seg.candidates.len() {
            return None;
        }
        seg.selected = index;
        conv.window_open = false;
        if conv.focus + 1 < conv.segments.len() {
            conv.focus += 1;
            Some(self.respond(true, None))
        } else {
            let commit = self.finish_converting();
            if let Some(committed) = &commit {
                self.update_next_word_prediction(committed);
            }
            Some(self.respond(true, commit))
        }
    }

    fn handle_composing(&mut self, key: Key) -> Response {
        match key {
            Key::Char(c) if !c.is_control() && !c.is_whitespace() => {
                if let State::Composing(composer) = &mut self.state {
                    // Lattice positions are u16 and conversion time grows with
                    // the length: stop taking keys past MAX_COMPOSING_CHARS
                    // (the key is swallowed; Space or Return still work).
                    if composer.preedit().chars().count() >= MAX_COMPOSING_CHARS {
                        return self.respond(true, None);
                    }
                    composer.push(c);
                }
                self.update_prediction();
                self.respond(true, None)
            }
            Key::Backspace => {
                let empty = if let State::Composing(composer) = &mut self.state {
                    composer.backspace();
                    composer.is_empty()
                } else {
                    true
                };
                if empty {
                    self.state = State::Empty;
                    self.prediction = None;
                    self.pred_cache = None;
                } else {
                    self.update_prediction();
                }
                self.respond(true, None)
            }
            Key::Tab => {
                if let Some(pred) = &mut self.prediction {
                    let next = match pred.selected {
                        None => 0,
                        Some(i) => (i + 1) % pred.items.len(),
                    };
                    pred.selected = Some(next);
                }
                self.respond(true, None)
            }
            Key::Up => {
                if let Some(pred) = &mut self.prediction {
                    pred.selected = match pred.selected {
                        None | Some(0) => None,
                        Some(i) => Some(i - 1),
                    };
                }
                self.respond(true, None)
            }
            Key::Escape => {
                if let Some(pred) = &mut self.prediction
                    && pred.selected.is_some()
                {
                    pred.selected = None;
                    return self.respond(true, None);
                }
                self.state = State::Empty;
                self.prediction = None;
                self.pred_cache = None;
                self.respond(true, None)
            }
            Key::Enter => {
                self.pred_cache = None;
                let picked = self
                    .prediction
                    .as_ref()
                    .and_then(|p| p.selected.and_then(|i| p.items.get(i)))
                    .cloned();
                if let Some(cand) = picked {
                    if self.should_learn() {
                        self.converter.learn(&cand);
                    }
                    self.state = State::Empty;
                    self.prediction = None;
                    self.record_commit_bigram(&cand.surface);
                    self.update_next_word_prediction(&cand.surface);
                    self.respond(true, Some(cand.surface))
                } else {
                    let State::Composing(mut composer) =
                        std::mem::replace(&mut self.state, State::Empty)
                    else {
                        unreachable!();
                    };
                    let committed = self.format_composing(&composer.finish());
                    self.prediction = None;
                    self.record_commit_bigram(&committed);
                    self.update_next_word_prediction(&committed);
                    self.respond(true, Some(committed))
                }
            }
            Key::Space | Key::Down => {
                let State::Composing(mut composer) =
                    std::mem::replace(&mut self.state, State::Empty)
                else {
                    unreachable!();
                };
                let reading = composer.finish();
                self.start_conversion(reading)
            }
            // Page keys are not part of composition; let the client handle them.
            Key::PageUp | Key::PageDown => self.respond(false, None),
            _ => self.respond(true, None),
        }
    }

    fn update_prediction(&mut self) {
        if self.mode != Mode::Hiragana {
            self.prediction = None;
            self.pred_cache = None;
            return;
        }
        if !self.settings.prediction_enabled {
            self.prediction = None;
            self.pred_cache = None;
            return;
        }
        let State::Composing(composer) = &self.state else {
            self.prediction = None;
            self.pred_cache = None;
            return;
        };
        // Predict from the kana typed so far: romaji still pending ("kis" is
        // "き" + "s") would find nothing and make the panel blink per key.
        let finished = composer.peek_finished();
        let reading = finished.trim_end_matches(|c: char| c.is_ascii_alphabetic());
        if reading.chars().count() < self.settings.prediction_min_chars {
            self.prediction = None;
            self.pred_cache = None;
            return;
        }
        // The whole input converted (what Space would give), so the panel keeps
        // showing something once no dictionary word starts with a long input.
        // Completions lead while the input is short ("ありが" → "ありがとう").
        let limit = self.settings.prediction_count;
        let cached = self.pred_cache.as_ref().and_then(|c| {
            (c.reading == reading && c.limit == limit)
                .then(|| (c.conversion.clone(), c.completions.clone()))
        });
        let (conversion, completions) = match cached {
            Some(cached) => cached,
            None => {
                let conversion = self
                    .converter
                    .convert_best(reading)
                    .filter(|c| c.surface != reading);
                let completions = self.converter.predict(reading, limit);
                self.pred_cache = Some(PredictionCache {
                    reading: reading.to_string(),
                    limit,
                    conversion: conversion.clone(),
                    completions: completions.clone(),
                });
                (conversion, completions)
            }
        };
        let had_completions = !completions.is_empty();
        let mut items: Vec<Candidate> = Vec::with_capacity(limit);
        let long = reading.chars().count() >= REALTIME_FIRST_CHARS;
        let (first, rest) = if long {
            (conversion, None)
        } else {
            (None, conversion)
        };
        for c in first.into_iter().chain(completions).chain(rest) {
            if items.len() < limit && !items.iter().any(|i| i.surface == c.surface) {
                items.push(c);
            }
        }
        let has_internal_ascii = reading.bytes().any(|b| b.is_ascii_alphabetic());
        if self.settings.typo_correction_enabled
            && items.len() < limit
            && (has_internal_ascii || !had_completions)
        {
            let typo_limit = (limit - items.len()).min(MAX_TYPO_CANDIDATES);
            let raw_keys = composer.raw_keys();
            let corrected =
                self.converter
                    .correct_typos(&raw_keys, self.settings.romaji(), typo_limit);
            for c in corrected {
                if items.len() < limit
                    && c.surface != reading
                    && !items.iter().any(|i| i.surface == c.surface)
                {
                    items.push(c);
                }
            }
        }
        self.prediction = if items.is_empty() {
            None
        } else {
            Some(PredictionView {
                items,
                selected: None,
            })
        };
    }

    fn handle_converting(&mut self, key: Key) -> Response {
        let is_grid = self.settings.candidate_layout == ime_core::CandidateLayout::Grid;
        match key {
            Key::Space => {
                if let State::Converting(conv) = &mut self.state {
                    conv.window_open = true;
                    if let Some(seg) = conv.segments.get_mut(conv.focus) {
                        seg.selected = (seg.selected + 1) % seg.candidates.len();
                    }
                }
                self.respond(true, None)
            }
            Key::Down => {
                if let State::Converting(conv) = &mut self.state {
                    if is_grid && conv.window_open {
                        if let Some(seg) = conv.segments.get_mut(conv.focus) {
                            let next = seg.selected + CANDIDATE_GRID_COLS;
                            seg.selected = if next < seg.candidates.len() {
                                next
                            } else {
                                seg.selected % CANDIDATE_GRID_COLS
                            };
                        }
                    } else {
                        conv.window_open = true;
                        if let Some(seg) = conv.segments.get_mut(conv.focus) {
                            seg.selected = (seg.selected + 1) % seg.candidates.len();
                        }
                    }
                }
                self.respond(true, None)
            }
            Key::Up => {
                if let State::Converting(conv) = &mut self.state {
                    if is_grid && conv.window_open {
                        if let Some(seg) = conv.segments.get_mut(conv.focus) {
                            let len = seg.candidates.len();
                            seg.selected = if seg.selected >= CANDIDATE_GRID_COLS {
                                seg.selected - CANDIDATE_GRID_COLS
                            } else {
                                let col = seg.selected;
                                ((len - 1 - col) / CANDIDATE_GRID_COLS) * CANDIDATE_GRID_COLS + col
                            };
                        }
                    } else if conv.window_open {
                        if let Some(seg) = conv.segments.get_mut(conv.focus) {
                            if seg.selected == 0 {
                                seg.selected = seg.candidates.len() - 1;
                            } else {
                                seg.selected -= 1;
                            }
                        }
                    } else {
                        conv.window_open = true;
                    }
                }
                self.respond(true, None)
            }
            Key::Right => {
                if let State::Converting(conv) = &mut self.state {
                    if is_grid && conv.window_open {
                        if let Some(seg) = conv.segments.get_mut(conv.focus) {
                            seg.selected = (seg.selected + 1) % seg.candidates.len();
                        }
                    } else {
                        conv.window_open = false;
                        if conv.focus + 1 < conv.segments.len() {
                            conv.focus += 1;
                        }
                    }
                }
                self.respond(true, None)
            }
            Key::Left => {
                if let State::Converting(conv) = &mut self.state {
                    if is_grid && conv.window_open {
                        if let Some(seg) = conv.segments.get_mut(conv.focus) {
                            if seg.selected == 0 {
                                seg.selected = seg.candidates.len() - 1;
                            } else {
                                seg.selected -= 1;
                            }
                        }
                    } else {
                        conv.window_open = false;
                        conv.focus = conv.focus.saturating_sub(1);
                    }
                }
                self.respond(true, None)
            }
            Key::PageDown | Key::PageUp => {
                if let State::Converting(conv) = &mut self.state
                    && conv.window_open
                {
                    let page_size = if is_grid {
                        CANDIDATE_GRID_PAGE_SIZE
                    } else {
                        CANDIDATE_LIST_PAGE_SIZE
                    };
                    if let Some(seg) = conv.segments.get_mut(conv.focus) {
                        let len = seg.candidates.len();
                        let page_count = len.div_ceil(page_size);
                        if page_count > 1 {
                            let cur_page = seg.selected / page_size;
                            let next_page = if key == Key::PageDown {
                                (cur_page + 1) % page_count
                            } else if cur_page == 0 {
                                page_count - 1
                            } else {
                                cur_page - 1
                            };
                            seg.selected = next_page * page_size;
                        }
                    }
                }
                self.respond(true, None)
            }
            Key::Char(c @ '1'..='9') if self.is_window_open() && !is_grid => {
                let page = match &self.state {
                    State::Converting(conv) => {
                        conv.segments.get(conv.focus).map_or(0, |s| s.selected / 9)
                    }
                    _ => 0,
                };
                let idx = page * 9 + (c as usize - '1' as usize);
                self.choose_candidate(idx)
                    .unwrap_or_else(|| self.respond(true, None))
            }
            Key::Enter => {
                let commit = self.finish_converting();
                if let Some(committed) = &commit {
                    self.update_next_word_prediction(committed);
                }
                self.respond(true, commit)
            }
            Key::Escape | Key::Backspace => {
                if self.is_window_open() {
                    if let State::Converting(conv) = &mut self.state {
                        conv.window_open = false;
                    }
                } else if let State::Converting(conv) = &self.state {
                    let mut composer = Composer::with_config(self.settings.romaji());
                    for seg in &conv.segments {
                        for c in seg.reading.chars() {
                            composer.push(c);
                        }
                    }
                    self.state = State::Composing(composer);
                }
                self.respond(true, None)
            }
            Key::Char(c) if !c.is_control() && !c.is_whitespace() => {
                // Auto-commit the conversion and start composing the next char;
                // no next-word panel because the input continues.
                let commit = self.finish_converting();
                let mut composer = Composer::with_config(self.settings.romaji());
                composer.push(c);
                self.state = State::Composing(composer);
                self.respond(true, commit)
            }
            Key::ShiftLeft => self.resize_segment(false),
            Key::ShiftRight => self.resize_segment(true),
            _ => self.respond(true, None),
        }
    }

    fn make_seg(reading: String, candidates: Vec<Candidate>) -> Seg {
        let mut seg = Seg {
            reading,
            candidates,
            selected: 0,
        };
        if seg.candidates.is_empty() {
            seg.candidates.push(Candidate::new(
                &seg.reading,
                &seg.reading,
                0,
                CandidateSource::Hiragana,
            ));
        }
        seg
    }

    fn segs_from(conv: Conversion, reading: &str) -> Vec<Seg> {
        if conv.segments.is_empty() {
            vec![Self::make_seg(reading.to_string(), conv.candidates)]
        } else {
            conv.segments
                .into_iter()
                .map(|s| Self::make_seg(s.reading, s.candidates))
                .collect()
        }
    }

    fn resize_segment(&mut self, extend: bool) -> Response {
        let State::Converting(conv) = &mut self.state else {
            return self.respond(true, None);
        };
        let focus = conv.focus;
        let (new_focused, rest) = if extend {
            if focus + 1 >= conv.segments.len() {
                return self.respond(true, None);
            }
            let next_reading = &conv.segments[focus + 1].reading;
            let Some(moved) = next_reading.chars().next() else {
                return self.respond(true, None);
            };
            let mut new_focused = conv.segments[focus].reading.clone();
            new_focused.push(moved);
            let mut rest = String::from(&next_reading[moved.len_utf8()..]);
            for seg in &conv.segments[focus + 2..] {
                rest.push_str(&seg.reading);
            }
            (new_focused, rest)
        } else {
            if conv.segments[focus].reading.chars().count() < 2 {
                return self.respond(true, None);
            }
            let mut new_focused = conv.segments[focus].reading.clone();
            let moved = new_focused.pop().expect("reading has at least 2 chars");
            let mut rest = String::new();
            rest.push(moved);
            for seg in &conv.segments[focus + 1..] {
                rest.push_str(&seg.reading);
            }
            (new_focused, rest)
        };

        let mut focused_conv = self.converter.convert(&new_focused);
        let cands = if focused_conv.segments.len() == 1 {
            focused_conv.segments.remove(0).candidates
        } else {
            focused_conv.candidates
        };
        let focused_seg = Self::make_seg(new_focused, cands);
        let tail = if rest.is_empty() {
            Vec::new()
        } else {
            let tail_conv = self.converter.convert(&rest);
            Self::segs_from(tail_conv, &rest)
        };

        conv.segments.truncate(focus);
        conv.segments.push(focused_seg);
        conv.segments.extend(tail);
        conv.window_open = false;
        conv.resized = true;
        self.respond(true, None)
    }

    fn start_conversion(&mut self, reading: String) -> Response {
        self.prediction = None;
        self.pred_cache = None;
        let conversion = self.converter.convert(&reading);
        let segments = Self::segs_from(conversion, &reading);
        let initial_lengths: Vec<usize> =
            segments.iter().map(|s| s.reading.chars().count()).collect();
        self.state = State::Converting(Converting {
            segments,
            focus: 0,
            // The candidate window opens with the first conversion.
            window_open: true,
            initial_lengths,
            resized: false,
        });
        self.respond(true, None)
    }

    fn preedit(&self) -> Preedit {
        match &self.state {
            State::Empty => {
                if let Some(cand) = self
                    .prediction
                    .as_ref()
                    .and_then(|p| p.selected.and_then(|i| p.items.get(i)))
                {
                    Preedit {
                        parts: vec![PreeditPart {
                            text: cand.surface.clone(),
                            style: SegmentStyle::Focused,
                        }],
                    }
                } else {
                    Preedit::default()
                }
            }
            State::Composing(composer) => {
                if let Some(cand) = self
                    .prediction
                    .as_ref()
                    .and_then(|p| p.selected.and_then(|i| p.items.get(i)))
                {
                    Preedit {
                        parts: vec![PreeditPart {
                            text: cand.surface.clone(),
                            style: SegmentStyle::Focused,
                        }],
                    }
                } else {
                    Preedit {
                        parts: vec![PreeditPart {
                            text: self.format_composing(&composer.preedit()),
                            style: SegmentStyle::Input,
                        }],
                    }
                }
            }
            State::Converting(conv) => {
                let parts = conv
                    .segments
                    .iter()
                    .enumerate()
                    .map(|(i, seg)| {
                        let text = seg
                            .candidates
                            .get(seg.selected)
                            .map(|c| c.surface.clone())
                            .unwrap_or_default();
                        let style = if i == conv.focus {
                            SegmentStyle::Focused
                        } else {
                            SegmentStyle::Converted
                        };
                        PreeditPart { text, style }
                    })
                    .collect();
                Preedit { parts }
            }
        }
    }

    fn candidate_view(&self) -> Option<CandidateView> {
        match &self.state {
            State::Converting(conv) if conv.window_open => {
                conv.segments.get(conv.focus).map(|seg| CandidateView {
                    items: seg.candidates.clone(),
                    selected: seg.selected,
                })
            }
            _ => None,
        }
    }

    fn respond(&self, handled: bool, commit: Option<String>) -> Response {
        let predictions = if matches!(self.state, State::Composing(_) | State::Empty) {
            self.prediction.clone()
        } else {
            None
        };
        Response {
            handled,
            commit,
            preedit: self.preedit(),
            candidates: self.candidate_view(),
            mode_changed: None,
            predictions,
        }
    }
}

#[cfg(test)]
mod tests;
