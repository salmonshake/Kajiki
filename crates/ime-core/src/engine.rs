//! Conversion engine: lattice → N-best → segments → rewriters → learning.

use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

use chrono::NaiveDate;
use ime_dict::{Dictionary, PosClass};
use rayon::prelude::*;

use crate::candidate::{Candidate, CandidateSource, dedup_candidates};
use crate::collocation;
use crate::connector::{Connector, PARTICLE_OMISSION_BONUS};
use crate::history::UserHistory;
use crate::kana;
use crate::lattice::{Lattice, LatticeOptions, NodeSource, build_lattice};
use crate::rewriter;
use crate::romaji::romaji_to_hiragana;
use crate::viterbi::{Path as LatticePath, Span, nbest};

/// Rank cost of dictionary words listed for a segment's exact reading.
const LOOKUP_COST: i32 = 35_000;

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
    /// Write typed digits full-width in conversions (Mozc's default). The other width
    /// is still offered by the number rewriter.
    pub fullwidth_digits: bool,
    /// Worker threads of the engine's own pool (shared by all conversions).
    pub threads: usize,
    /// Readings at least this many characters long are converted in parallel;
    /// shorter ones run on the calling thread, which is faster and uses less CPU.
    pub parallel_min_chars: usize,
    /// Mozc's particle_omission_transition_cost_bonus (0 turns it off).
    pub particle_omission_bonus: i32,
}

impl Default for EngineConfig {
    fn default() -> Self {
        EngineConfig {
            sentence_candidates: 10,
            segment_candidates: 20,
            nbest_paths: 60,
            history_path: None,
            today: None,
            fullwidth_digits: true,
            threads: 4,
            parallel_min_chars: 24,
            particle_omission_bonus: PARTICLE_OMISSION_BONUS,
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
    pool: rayon::ThreadPool,
    /// POS ids of family and given names (skipped by the collocation rewriter).
    name_ids: Vec<u16>,
    /// Connection costs with Mozc's particle-omission bonus.
    connector: Connector,
}

impl Engine {
    pub fn new(dict: Dictionary, config: EngineConfig) -> std::io::Result<Self> {
        let history = match &config.history_path {
            Some(path) => UserHistory::load(path)?,
            None => UserHistory::default(),
        };
        let lattice_opts = LatticeOptions::for_dictionary(&dict);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(config.threads.max(1))
            .thread_name(|i| format!("remozc-engine-{i}"))
            .build()
            .map_err(std::io::Error::other)?;
        let name_ids = ["名詞,固有名詞,人名,姓", "名詞,固有名詞,人名,名"]
            .iter()
            .filter_map(|p| dict.find_pos(p))
            .collect();
        let connector = Connector::new(&dict, config.particle_omission_bonus);
        Ok(Engine {
            connector,
            name_ids,
            dict: Arc::new(dict),
            lattice_opts,
            history: RwLock::new(history),
            config,
            pool,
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
        if reading.chars().count() >= self.config.parallel_min_chars {
            self.pool.install(|| self.convert_inner(reading, true))
        } else {
            self.convert_inner(reading, false)
        }
    }

    fn convert_inner(&self, reading: &str, parallel: bool) -> Conversion {
        let history = self.history.read().unwrap_or_else(PoisonError::into_inner);
        let adjust = |r: &str, s: &str| history.cost_adjustment(r, s);
        let lattice = build_lattice(&self.dict, reading, &self.lattice_opts, &adjust, parallel);
        let conn = |rid: u16, lid: u16| self.connector.cost(&self.dict, rid, lid);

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

        let sentence = || self.sentence_candidates(&lattice, &paths, &history);
        let segment = |&span: &Span| self.segment(&lattice, span, &conn, &history);
        let (mut candidates, segments) = if parallel {
            rayon::join(sentence, || spans.par_iter().map(segment).collect::<Vec<_>>())
        } else {
            (sentence(), spans.iter().map(segment).collect())
        };
        let mut segments = segments;
        if self.dict.collocation_count() > 0 && segments.len() > 1 {
            let exists = |l: &str, r: &str| self.dict.has_collocation(l, r);
            let is_name = |c: &Candidate| c.lid != 0 && self.name_ids.contains(&c.lid);
            let is_adverb = |c: &Candidate| {
                self.dict.pos_name(c.lid).starts_with("副詞,")
                    && self.dict.pos_name(c.rid).starts_with("副詞,")
            };
            let ctx = collocation::Collocations {
                exists: &exists,
                is_name: &is_name,
                is_adverb: &is_adverb,
            };
            if collocation::rewrite(&mut segments, &ctx) {
                // Learned choices still win, as in Mozc (history runs after collocations).
                for s in &mut segments {
                    history.rerank(&mut s.candidates);
                }
            }
        }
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
        let surface: String = path
            .nodes
            .iter()
            .map(|&i| {
                let n = lattice.node(i);
                if self.config.fullwidth_digits && n.source == NodeSource::Number {
                    kana::to_fullwidth_ascii(&n.surface)
                } else {
                    n.surface.clone()
                }
            })
            .collect();
        let mut c = Candidate::new(
            surface,
            lattice.reading_slice(span.begin, span.end),
            path.cost,
            CandidateSource::Conversion,
        );
        // Content part: words up to the first function word (Mozc's content_value).
        let mut content = String::new();
        for (k, &i) in path.nodes.iter().enumerate() {
            let n = lattice.node(i);
            if k > 0 && self.class_of(n.source, n.lid).is_functional() {
                break;
            }
            content.push_str(&n.surface);
        }
        c.content = content;
        if let (Some(&first), Some(&last)) = (path.nodes.first(), path.nodes.last()) {
            c.lid = lattice.node(first).lid;
            c.rid = lattice.node(last).rid;
        }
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
    /// (名詞,数) written in kanji is replaced by its value, half- and full-width,
    /// plus the mixed Arabic + kanji-unit style ("10万") when it differs.
    fn kanji_number_variants(&self, lattice: &Lattice, path: &LatticePath, span: Span) -> Vec<Candidate> {
        let reading = lattice.reading_slice(span.begin, span.end);
        let mut half = String::new();
        let mut full = String::new();
        let mut mixed_half = String::new();
        let mut mixed_full = String::new();
        let mut changed = false;
        let mut run = String::new();

        let push_literal = |s: &str,
                            half: &mut String,
                            full: &mut String,
                            mixed_half: &mut String,
                            mixed_full: &mut String| {
            half.push_str(s);
            full.push_str(s);
            mixed_half.push_str(s);
            mixed_full.push_str(s);
        };

        let flush = |run: &mut String,
                     half: &mut String,
                     full: &mut String,
                     mixed_half: &mut String,
                     mixed_full: &mut String,
                     changed: &mut bool| {
            if run.is_empty() {
                return;
            }
            match kana::parse_kanji_number(run) {
                Some(n) => {
                    let digits = n.to_string();
                    half.push_str(&digits);
                    full.push_str(&kana::to_fullwidth_ascii(&digits));
                    let mixed = kana::number_to_mixed(n);
                    mixed_half.push_str(&mixed);
                    mixed_full.push_str(&kana::to_fullwidth_ascii(&mixed));
                    *changed = true;
                }
                None => push_literal(run, half, full, mixed_half, mixed_full),
            }
            run.clear();
        };

        for &i in &path.nodes {
            let node = lattice.node(i);
            let is_number = matches!(node.source, NodeSource::Dictionary(_))
                && self.dict.pos_class(node.lid) == PosClass::Number;
            // Mozc stores counter words such as 一人 or 四時 with a number lid,
            // so only the leading numerals are converted.
            let numeral_len = if is_number {
                node.surface
                    .char_indices()
                    .find(|&(_, c)| !"〇零一二三四五六七八九十百千万億兆".contains(c))
                    .map_or(node.surface.len(), |(i, _)| i)
            } else {
                0
            };
            if numeral_len == node.surface.len() && is_number {
                run.push_str(&node.surface);
            } else if numeral_len > 0 {
                run.push_str(&node.surface[..numeral_len]);
                flush(&mut run, &mut half, &mut full, &mut mixed_half, &mut mixed_full, &mut changed);
                push_literal(
                    &node.surface[numeral_len..],
                    &mut half,
                    &mut full,
                    &mut mixed_half,
                    &mut mixed_full,
                );
            } else {
                flush(&mut run, &mut half, &mut full, &mut mixed_half, &mut mixed_full, &mut changed);
                push_literal(&node.surface, &mut half, &mut full, &mut mixed_half, &mut mixed_full);
            }
        }
        flush(&mut run, &mut half, &mut full, &mut mixed_half, &mut mixed_full, &mut changed);

        let mut out = Vec::new();
        if changed {
            if mixed_half != half {
                out.push(Candidate::new(mixed_half, reading, path.cost + 1, CandidateSource::Number));
                out.push(Candidate::new(mixed_full, reading, path.cost + 2, CandidateSource::Number));
                out.push(Candidate::new(half, reading, path.cost + 3, CandidateSource::Number));
                out.push(Candidate::new(full, reading, path.cost + 4, CandidateSource::Number));
            } else {
                out.push(Candidate::new(half, reading, path.cost + 1, CandidateSource::Number));
                out.push(Candidate::new(full, reading, path.cost + 2, CandidateSource::Number));
            }
        }
        out
    }

    /// Candidate list for a span: the N-best conversions (each followed by its
    /// Arabic-numeral variants, as Mozc's number rewriter does), then rewriter output.
    /// Segment lists also carry every dictionary word with exactly that reading.
    fn assemble(
        &self,
        lattice: &Lattice,
        paths: &[LatticePath],
        span: Span,
        limit: usize,
        whole_segment_lookup: bool,
        history: &UserHistory,
    ) -> Vec<Candidate> {
        let reading = lattice.reading_slice(span.begin, span.end);
        let mut seen = std::collections::HashSet::new();
        let mut in_out = std::collections::HashSet::new();
        let mut out: Vec<Candidate> = Vec::new();
        for path in paths {
            let c = self.path_candidate(lattice, path, span);
            if seen.insert(c.surface.clone()) {
                in_out.insert(c.surface.clone());
                out.push(c);
                for v in self.kanji_number_variants(lattice, path, span) {
                    if in_out.insert(v.surface.clone()) {
                        out.push(v);
                    }
                }
                if seen.len() >= limit {
                    break;
                }
            } else {
                let mut to_insert: Vec<Candidate> = self
                    .kanji_number_variants(lattice, path, span)
                    .into_iter()
                    .filter(|v| in_out.insert(v.surface.clone()))
                    .collect();
                if !to_insert.is_empty()
                    && let Some(pos) = out.iter().position(|x| x.surface == c.surface)
                {
                    let base_cost = out[pos].cost;
                    for (k, v) in to_insert.iter_mut().enumerate() {
                        v.cost = base_cost + (k as i32 + 1);
                    }
                    let mut insert_at = pos + 1;
                    while insert_at < out.len() && out[insert_at].source == CandidateSource::Number {
                        insert_at += 1;
                    }
                    out.splice(insert_at..insert_at, to_insert);
                }
            }
        }
        let extra = rewrites(&out, reading, self.today());
        out.extend(extra);
        if whole_segment_lookup {
            out.extend(self.dict.lookup(reading).into_iter().map(|t| {
                let mut c = Candidate::new(
                    t.surface.as_ref(),
                    reading,
                    LOOKUP_COST + i32::from(t.cost),
                    CandidateSource::Conversion,
                );
                c.words = vec![(reading.to_string(), t.surface.into_owned())];
                c
            }));
            out.extend(rewriter::single_kanji_candidates(&self.dict, reading));
        }
        dedup_candidates(&mut out);
        history.rerank(&mut out);
        out
    }

    fn sentence_candidates(
        &self,
        lattice: &Lattice,
        paths: &[LatticePath],
        history: &UserHistory,
    ) -> Vec<Candidate> {
        let whole = Span::whole(lattice);
        self.assemble(lattice, paths, whole, self.config.sentence_candidates, false, history)
    }

    fn segment<F: Fn(u16, u16) -> i32 + Sync>(
        &self,
        lattice: &Lattice,
        span: Span,
        conn: &F,
        history: &UserHistory,
    ) -> Segment {
        let paths = nbest(lattice, span, self.config.nbest_paths, conn);
        let candidates =
            self.assemble(lattice, &paths, span, self.config.segment_candidates, true, history);
        Segment {
            begin: span.begin,
            end: span.end,
            reading: lattice.reading_slice(span.begin, span.end).to_string(),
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
    let mut out: Vec<Candidate> = Vec::new();
    for c in base.iter().take(3) {
        // Typed digits may be full-width; offer the half-width form and its variants too.
        let half = kana::to_halfwidth_ascii(&c.surface);
        if half != c.surface {
            out.push(Candidate::new(half.clone(), reading, rewriter::NUMBER_COST, CandidateSource::Number));
        }
        out.extend(rewriter::number_candidates(&half, reading));
    }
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
        assert_eq!(s[0], "１００円");
        assert!(s.contains(&"100円"), "{s:?}");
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
    fn counter_words_get_arabic_variants() {
        // 一人-style words: number lid, counter rid; only the numeral changes.
        let e = engine();
        let s = |r: &str| -> Vec<String> {
            e.convert(r).candidates.iter().map(|c| c.surface.clone()).collect()
        };
        assert!(s("いちえん").contains(&"1円".to_string()), "{:?}", s("いちえん"));
        let hitori = s("ひとり");
        assert_eq!(hitori[0], "一人");
        assert!(hitori.contains(&"1人".to_string()), "{hitori:?}");
        assert!(hitori.contains(&"１人".to_string()), "{hitori:?}");
        // Variants follow their source candidate, as in Mozc.
        let seg: Vec<String> = e.convert("ひとり").segments[0]
            .candidates
            .iter()
            .map(|c| c.surface.clone())
            .collect();
        let at = seg.iter().position(|c| c == "一人").expect("一人");
        assert_eq!(seg[at + 1], "1人", "{seg:?}");
    }

    #[test]
    fn duplicate_number_path_variants_follow_top() {
        let e = engine();
        let surfaces: Vec<String> = e
            .convert("ひとり")
            .candidates
            .iter()
            .map(|c| c.surface.clone())
            .collect();
        assert_eq!(surfaces[0], "一人", "{surfaces:?}");
        assert_eq!(surfaces[1], "1人", "{surfaces:?}");
        assert_eq!(surfaces[2], "１人", "{surfaces:?}");
    }

    #[test]
    fn large_numbers_get_mixed_style() {
        let e = engine();
        let surfaces: Vec<String> = e
            .convert("じゅうまん")
            .candidates
            .iter()
            .map(|c| c.surface.clone())
            .collect();
        let mixed = surfaces.iter().position(|s| s == "10万").expect("10万");
        assert!(surfaces.contains(&"１０万".to_string()), "{surfaces:?}");
        let plain = surfaces.iter().position(|s| s == "100000").expect("100000");
        assert!(mixed < plain, "{surfaces:?}");
    }

    #[test]
    fn long_input_uses_the_pool_and_matches_sequential() {
        let config = EngineConfig {
            parallel_min_chars: 1,
            ..EngineConfig::default()
        };
        let parallel = Engine::new(subset_dictionary(), config).expect("engine");
        let sequential = Engine::new(
            subset_dictionary(),
            EngineConfig {
                parallel_min_chars: usize::MAX,
                ..EngineConfig::default()
            },
        )
        .expect("engine");
        let reading = "きょうはいいてんきですね";
        let a = parallel.convert(reading);
        let mut b = sequential.convert(reading);
        // Dates depend on the clock only; everything else must be identical.
        b.candidates.retain(|c| c.source != CandidateSource::Date);
        let mut a = a;
        a.candidates.retain(|c| c.source != CandidateSource::Date);
        assert_eq!(a, b);
    }

    #[test]
    fn collocation_flips_segment_choice() {
        let e = engine();
        // 機会 is cheaper on its own; the collocation 機械が止まる wins in context.
        assert_eq!(e.convert("きかいが").candidates[0].surface, "機会が");
        let conv = e.convert("きかいがとまる");
        assert_eq!(conv.candidates[0].surface, "機械が止まる");
        assert_eq!(conv.segments[0].candidates[0].surface, "機械が");
    }

    #[test]
    fn learning_beats_collocation() {
        let e = engine();
        let kikai = e.convert("きかいがとまる").segments[0]
            .candidates
            .iter()
            .find(|c| c.surface == "機会が")
            .expect("機会が")
            .clone();
        e.learn(&kikai);
        let conv = e.convert("きかいがとまる");
        assert_eq!(conv.segments[0].candidates[0].surface, "機会が");
    }

    #[test]
    fn engine_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Engine>();
    }
}
