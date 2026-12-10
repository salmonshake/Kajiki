//! Conversion engine: lattice → N-best → segments → rewriters → learning.

use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

use chrono::NaiveDate;
use ime_dict::{Dictionary, PosClass};
use rayon::prelude::*;

use crate::candidate::{Candidate, CandidateSource, dedup_candidates};
use crate::history::UserHistory;
use crate::kana;
use crate::lattice::{Lattice, LatticeOptions, NodeSource, build_lattice};
use crate::rewriter;
use crate::romaji::romaji_to_hiragana;
use crate::viterbi::{Path as LatticePath, Span, nbest};

#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// Whole-sentence candidates to return.
    pub sentence_candidates: usize,
    /// Candidates per segment (before rewriters are appended).
    pub segment_candidates: usize,
    /// Paths explored per search; several paths can share a surface.
    pub nbest_paths: usize,
    /// Where the user history is persisted; `None` keeps it in memory only.
    pub history_path: Option<PathBuf>,
    /// Fixed "today" for date candidates (tests); `None` uses the local date.
    pub today: Option<NaiveDate>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        EngineConfig {
            sentence_candidates: 10,
            segment_candidates: 20,
            nbest_paths: 60,
            history_path: None,
            today: None,
        }
    }
}

/// One bunsetsu of the best conversion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    /// Character range in the reading.
    pub begin: usize,
    pub end: usize,
    pub reading: String,
    /// Best first.
    pub candidates: Vec<Candidate>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Conversion {
    pub reading: String,
    /// Whole-sentence candidates, best first.
    pub candidates: Vec<Candidate>,
    pub segments: Vec<Segment>,
}

impl Conversion {
    pub fn best(&self) -> Option<&Candidate> {
        self.candidates.first()
    }
}

/// Thread-safe conversion engine. Conversions take a read lock on the history;
/// learning takes a short write lock.
pub struct Engine {
    dict: Arc<Dictionary>,
    lattice_opts: LatticeOptions,
    history: RwLock<UserHistory>,
    config: EngineConfig,
}

impl Engine {
    pub fn new(dict: Dictionary, config: EngineConfig) -> std::io::Result<Self> {
        let history = match &config.history_path {
            Some(path) => UserHistory::load(path)?,
            None => UserHistory::default(),
        };
        let lattice_opts = LatticeOptions::for_dictionary(&dict);
        Ok(Engine {
            dict: Arc::new(dict),
            lattice_opts,
            history: RwLock::new(history),
            config,
        })
    }

    /// Opens a binary dictionary with mmap.
    pub fn open(dict_path: &Path, config: EngineConfig) -> Result<Self, EngineError> {
        let dict = Dictionary::open(dict_path)?;
        Ok(Self::new(dict, config)?)
    }

    pub fn dictionary(&self) -> &Dictionary {
        &self.dict
    }

    pub fn convert_romaji(&self, romaji: &str) -> Conversion {
        self.convert(&romaji_to_hiragana(romaji))
    }

    /// Converts a kana reading.
    pub fn convert(&self, reading: &str) -> Conversion {
        if reading.is_empty() {
            return Conversion::default();
        }
        let history = self.history.read().unwrap_or_else(PoisonError::into_inner);
        let adjust = |r: &str, s: &str| history.cost_adjustment(r, s);
        let lattice = build_lattice(&self.dict, reading, &self.lattice_opts, &adjust);
        let conn = |rid: u16, lid: u16| self.dict.connection_cost(rid, lid);

        let paths = nbest(&lattice, Span::whole(&lattice), self.config.nbest_paths, &conn);
        let Some(best) = paths.first() else {
            // Unknown nodes keep every lattice connected, so this is only a safety net.
            let mut candidates = rewriter::script_candidates(reading);
            history.rerank(&mut candidates);
            return Conversion {
                reading: reading.to_string(),
                candidates,
                segments: Vec::new(),
            };
        };
        let spans = self.segment_spans(&lattice, best);

        let (mut candidates, segments) = rayon::join(
            || self.sentence_candidates(&lattice, &paths, &history),
            || {
                spans
                    .par_iter()
                    .map(|&span| self.segment(&lattice, span, &conn, &history))
                    .collect::<Vec<_>>()
            },
        );
        compose_segments(reading, &mut candidates, &segments, &history);
        Conversion {
            reading: reading.to_string(),
            candidates,
            segments,
        }
    }

    /// Records a committed candidate (sentence or segment) and its words.
    pub fn learn(&self, candidate: &Candidate) {
        self.history
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .record_candidate(candidate);
    }

    /// Writes the history to `config.history_path`, if set.
    pub fn save_history(&self) -> std::io::Result<()> {
        match &self.config.history_path {
            Some(path) => self
                .history
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .save(path),
            None => Ok(()),
        }
    }

    fn today(&self) -> NaiveDate {
        self.config
            .today
            .unwrap_or_else(|| chrono::Local::now().date_naive())
    }

    fn class_of(&self, source: NodeSource, id: u16) -> PosClass {
        match source {
            NodeSource::Dictionary(_) => self.dict.pos_class(id),
            NodeSource::Number => PosClass::Number,
            NodeSource::Unknown => PosClass::Noun,
        }
    }

    /// Whether a segment boundary lies between two adjacent nodes. Uses the
    /// dictionary's segmenter rules (Mozc `segmenter.def`) when present; otherwise
    /// function words join the previous segment and a prefix joins the next one.
    fn is_boundary(&self, prev: &crate::lattice::Node, node: &crate::lattice::Node) -> bool {
        if let Some(b) = self.dict.is_boundary(prev.rid, node.lid) {
            return b;
        }
        !self.class_of(node.source, node.lid).is_functional()
            && !self.class_of(prev.source, prev.rid).is_prefix()
    }

    /// Groups the best path into bunsetsu.
    fn segment_spans(&self, lattice: &Lattice, best: &LatticePath) -> Vec<Span> {
        let mut bounds: Vec<(usize, usize)> = Vec::new(); // (first, last) indices into best.nodes
        for (i, &idx) in best.nodes.iter().enumerate() {
            let node = lattice.node(idx);
            let starts_new = match i.checked_sub(1) {
                None => true,
                Some(p) => self.is_boundary(lattice.node(best.nodes[p]), node),
            };
            match bounds.last_mut() {
                Some(last) if !starts_new => last.1 = i,
                _ => bounds.push((i, i)),
            }
        }
        bounds
            .iter()
            .map(|&(first, last)| {
                let left_rid = first
                    .checked_sub(1)
                    .map_or(0, |p| lattice.node(best.nodes[p]).rid);
                let right_lid = best
                    .nodes
                    .get(last + 1)
                    .map_or(0, |&n| lattice.node(n).lid);
                Span {
                    begin: lattice.node(best.nodes[first]).begin,
                    end: lattice.node(best.nodes[last]).end,
                    left_rid,
                    right_lid,
                }
            })
            .collect()
    }

    fn path_candidate(&self, lattice: &Lattice, path: &LatticePath, span: Span) -> Candidate {
        let mut c = Candidate::new(
            path.surface(lattice),
            lattice.reading_slice(span.begin, span.end),
            path.cost,
            CandidateSource::Conversion,
        );
        c.words = path
            .nodes
            .iter()
            .map(|&i| {
                let n = lattice.node(i);
                (lattice.reading_slice(n.begin, n.end).to_string(), n.surface.clone())
            })
            .collect();
        c
    }

    /// Arabic-numeral variants of the top paths: each run of adjacent number words
    /// (名詞,数) written in kanji is replaced by its value, half- and full-width.
    fn kanji_number_variants(&self, lattice: &Lattice, paths: &[LatticePath], span: Span) -> Vec<Candidate> {
        let reading = lattice.reading_slice(span.begin, span.end);
        let mut out = Vec::new();
        for path in paths.iter().take(3) {
            let mut half = String::new();
            let mut full = String::new();
            let mut changed = false;
            let mut run = String::new();
            let flush = |run: &mut String, half: &mut String, full: &mut String, changed: &mut bool| {
                if run.is_empty() {
                    return;
                }
                match kana::parse_kanji_number(run) {
                    Some(n) => {
                        let digits = n.to_string();
                        full.push_str(&kana::to_fullwidth_ascii(&digits));
                        half.push_str(&digits);
                        *changed = true;
                    }
                    None => {
                        half.push_str(run);
                        full.push_str(run);
                    }
                }
                run.clear();
            };
            for &i in &path.nodes {
                let node = lattice.node(i);
                let is_number = matches!(node.source, NodeSource::Dictionary(_))
                    && self.dict.pos_class(node.lid) == PosClass::Number;
                if is_number {
                    run.push_str(&node.surface);
                } else {
                    flush(&mut run, &mut half, &mut full, &mut changed);
                    half.push_str(&node.surface);
                    full.push_str(&node.surface);
                }
            }
            flush(&mut run, &mut half, &mut full, &mut changed);
            if changed {
                let base = rewriter::NUMBER_COST + out.len() as i32;
                out.push(Candidate::new(half, reading, base, CandidateSource::Number));
                out.push(Candidate::new(full, reading, base + 1, CandidateSource::Number));
            }
        }
        out
    }

    fn sentence_candidates(
        &self,
        lattice: &Lattice,
        paths: &[LatticePath],
        history: &UserHistory,
    ) -> Vec<Candidate> {
        let whole = Span::whole(lattice);
        let reading = lattice.reading();
        let mut out: Vec<Candidate> = paths
            .iter()
            .map(|p| self.path_candidate(lattice, p, whole))
            .collect();
        dedup_candidates(&mut out);
        out.truncate(self.config.sentence_candidates);
        out.extend(self.kanji_number_variants(lattice, paths, whole));
        let extra = rewrites(&out, reading, self.today());
        out.extend(extra);
        dedup_candidates(&mut out);
        history.rerank(&mut out);
        out
    }

    fn segment<F: Fn(u16, u16) -> i32 + Sync>(
        &self,
        lattice: &Lattice,
        span: Span,
        conn: &F,
        history: &UserHistory,
    ) -> Segment {
        let reading = lattice.reading_slice(span.begin, span.end);
        let paths = nbest(lattice, span, self.config.nbest_paths, conn);
        let mut candidates: Vec<Candidate> = paths
            .iter()
            .map(|p| self.path_candidate(lattice, p, span))
            .collect();
        dedup_candidates(&mut candidates);
        candidates.truncate(self.config.segment_candidates);
        candidates.extend(self.kanji_number_variants(lattice, &paths, span));
        let extra = rewrites(&candidates, reading, self.today());
        candidates.extend(extra);
        candidates.extend(rewriter::single_kanji_candidates(&self.dict, reading));
        dedup_candidates(&mut candidates);
        history.rerank(&mut candidates);
        Segment {
            begin: span.begin,
            end: span.end,
            reading: reading.to_string(),
            candidates,
        }
    }
}

/// Puts the concatenation of each segment's top candidate first, so the sentence
/// agrees with segment-level learning. A sentence the user committed as a whole wins.
fn compose_segments(
    reading: &str,
    candidates: &mut Vec<Candidate>,
    segments: &[Segment],
    history: &UserHistory,
) {
    let Some(first) = candidates.first() else {
        return;
    };
    if history.get(reading, &first.surface).is_some() {
        return;
    }
    let tops: Vec<&Candidate> = segments.iter().filter_map(|s| s.candidates.first()).collect();
    if tops.is_empty() || tops.len() != segments.len() {
        return;
    }
    let surface: String = tops.iter().map(|c| c.surface.as_str()).collect();
    if surface == first.surface {
        return;
    }
    let mut composed = Candidate::new(surface, reading, first.cost, CandidateSource::Conversion);
    composed.words = tops.iter().flat_map(|c| c.words.iter().cloned()).collect();
    candidates.insert(0, composed);
    dedup_candidates(candidates);
}

/// Rewriter output for a candidate list: numbers for the top conversions,
/// dates, and the reading in each script.
fn rewrites(base: &[Candidate], reading: &str, today: NaiveDate) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = base
        .iter()
        .take(3)
        .flat_map(|c| rewriter::number_candidates(&c.surface, reading))
        .collect();
    out.extend(rewriter::date_candidates(reading, today));
    out.extend(rewriter::script_candidates(reading));
    out
}

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error(transparent)]
    Dictionary(#[from] ime_dict::DictError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::subset_dictionary;

    fn engine() -> Engine {
        let config = EngineConfig {
            today: NaiveDate::from_ymd_opt(2026, 12, 11),
            ..EngineConfig::default()
        };
        Engine::new(subset_dictionary(), config).expect("engine")
    }

    fn surfaces(c: &[Candidate]) -> Vec<&str> {
        c.iter().map(|c| c.surface.as_str()).collect()
    }

    #[test]
    fn converts_romaji_sentence() {
        let e = engine();
        let conv = e.convert_romaji("kyouhaiitenkidesu");
        assert_eq!(conv.reading, "きょうはいいてんきです");
        let s = surfaces(&conv.candidates);
        assert_eq!(s[0], "今日はいい天気です");
        assert!(s.contains(&"今日は良い天気です"), "{s:?}");
        assert!(s.contains(&"京はいい天気です"), "{s:?}");
        assert!(s.contains(&"きょうはいいてんきです"), "hiragana rewriter: {s:?}");
        assert!(s.contains(&"キョウハイイテンキデス"), "katakana rewriter: {s:?}");
        assert!(conv.candidates.len() > 5);
    }

    #[test]
    fn segments_follow_bunsetsu() {
        let conv = engine().convert_romaji("kyouhaiitenkidesu");
        let readings: Vec<&str> = conv.segments.iter().map(|s| s.reading.as_str()).collect();
        assert_eq!(readings, ["きょうは", "いい", "てんきです"]);
        let first = surfaces(&conv.segments[0].candidates);
        assert_eq!(&first[..3], ["今日は", "京は", "強は"]);
        let third = surfaces(&conv.segments[2].candidates);
        assert_eq!(third[0], "天気です");
        assert!(third.contains(&"転機です"), "{third:?}");
        assert!(third.contains(&"テンキデス"), "{third:?}");
    }

    #[test]
    fn single_kanji_and_date_rewriters() {
        let e = engine();
        let ki = e.convert("き");
        let s = surfaces(&ki.segments[0].candidates);
        for k in ["木", "気", "機", "器"] {
            assert!(s.contains(&k), "{s:?}");
        }
        let today = e.convert("きょう");
        let s = surfaces(&today.candidates);
        assert_eq!(s[0], "今日");
        assert!(s.contains(&"2026/12/11"), "{s:?}");
        assert!(s.contains(&"12月11日(金)"), "{s:?}");
    }

    #[test]
    fn number_rewriter_on_digits() {
        let conv = engine().convert_romaji("100en");
        let s = surfaces(&conv.candidates);
        assert_eq!(s[0], "100円");
        assert!(s.contains(&"百円"), "{s:?}");
        assert!(s.contains(&"１００円"), "{s:?}");
    }

    #[test]
    fn kanji_numbers_get_arabic_variants() {
        let s: Vec<String> = engine()
            .convert("ひゃくえん")
            .candidates
            .iter()
            .map(|c| c.surface.clone())
            .collect();
        assert_eq!(s[0], "百円");
        assert!(s.contains(&"100円".to_string()), "{s:?}");
        assert!(s.contains(&"１００円".to_string()), "{s:?}");
    }

    #[test]
    fn learning_promotes_choice() {
        let e = engine();
        let conv = e.convert("きょうは");
        let kyo = conv.segments[0]
            .candidates
            .iter()
            .find(|c| c.surface == "京は")
            .expect("京は")
            .clone();
        e.learn(&kyo);
        let again = e.convert("きょうは");
        assert_eq!(again.candidates[0].surface, "京は");
        assert_eq!(again.segments[0].candidates[0].surface, "京は");
        // The word-level entry also lowers the lattice cost in other sentences.
        let other = e.convert("きょうはいいてんきです");
        assert_eq!(other.candidates[0].surface, "京はいい天気です");
    }

    #[test]
    fn history_persists() {
        let dir = std::env::temp_dir().join(format!("remozc-engine-test-{}", std::process::id()));
        let path = dir.join("history.json");
        let config = EngineConfig {
            history_path: Some(path.clone()),
            ..EngineConfig::default()
        };
        let e = Engine::new(subset_dictionary(), config.clone()).expect("engine");
        e.learn(&Candidate::new("教", "きょう", 0, CandidateSource::Conversion));
        e.save_history().expect("save");
        let reloaded = Engine::new(subset_dictionary(), config).expect("engine");
        assert_eq!(reloaded.convert("きょう").candidates[0].surface, "教");
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn empty_and_unknown_input() {
        let e = engine();
        assert!(e.convert("").candidates.is_empty());
        let conv = e.convert("ぬぬ");
        assert_eq!(conv.candidates[0].surface, "ぬぬ");
    }

    #[test]
    fn engine_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Engine>();
    }
}
