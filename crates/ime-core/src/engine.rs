//! Conversion engine: lattice → N-best → segments → rewriters → learning.

use std::cell::RefCell;
use std::hash::Hasher;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use crate::date::NaiveDate;
use ime_dict::lex::{LEX_TAG_IGNORE, lex_pos_tag};
use ime_dict::{Dictionary, Kana2Cache, PosClass, SymbolKind, ZeroQueryKind};
use rayon::prelude::*;
use rustc_hash::{FxHashSet, FxHasher};

use crate::candidate::{Candidate, CandidateSource, dedup_candidates};
use crate::collocation;
use crate::connector;
use crate::connector::{Connector, PARTICLE_OMISSION_BONUS};
use crate::history::{
    HistoryCipher, MAX_BOUNDARY_KEY_CHARS, MIN_SUBSTRING_BOUNDARY_CHARS, UserHistory,
    encrypt_snapshot, is_sensitive_text, load_for_engine, remove_history_leftovers,
};
use crate::kana;
use crate::lattice::{FastLattice, FastNode, LatticeOptions, NodeSurfCache};
use crate::lex_search::{
    LexSearchScratch, PRUNE_MARGIN, SegmentLexContext, extract_segment_contexts,
    segment_lex_bonus_cached,
};
use crate::rewriter;
use crate::romaji::romaji_to_hiragana;
use crate::settings::RomajiConfig;
use crate::user_dict::{ResolvedUserDict, UserDictionary};
use crate::viterbi::{ConnCost, FastConn, INF, Span, ViterbiScratch};

/// Rank cost of dictionary words listed for a segment's exact reading.
const LOOKUP_COST: i32 = 35_000;

/// Rank cost of emoji, symbol, and emoticon candidates (they follow normal
/// conversion candidates).
const SYMBOL_COST: i32 = 45_000;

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
    /// Where the user dictionary is loaded from at startup; `None` starts empty.
    pub user_dictionary_path: Option<PathBuf>,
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
    /// Whether emoji, symbol, and emoticon candidates are appended to
    /// segment candidates.
    pub emoji_candidates_enabled: bool,
    /// Encrypts the saved history; `None` writes it in the clear.
    pub history_cipher: Option<Arc<dyn HistoryCipher>>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        EngineConfig {
            sentence_candidates: 10,
            segment_candidates: 20,
            nbest_paths: 60,
            history_path: None,
            user_dictionary_path: None,
            today: None,
            fullwidth_digits: true,
            threads: 4,
            parallel_min_chars: 64,
            particle_omission_bonus: PARTICLE_OMISSION_BONUS,
            emoji_candidates_enabled: true,
            history_cipher: None,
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

static NEXT_ENGINE_ID: AtomicU64 = AtomicU64::new(1);

const POS_FUNCTIONAL: u8 = 1 << 0;
const POS_NUMBER: u8 = 1 << 1;
const POS_PREFIX: u8 = 1 << 2;

#[derive(Clone, Copy)]
struct SeenEntry {
    hash: u64,
    start: u32,
    len: u32,
    slot_pos: u16,
    is_primary: bool,
}

/// Reusable, zero-per-entry-allocation set of seen candidate surfaces.
#[derive(Default)]
struct SeenSet {
    arena: String,
    entries: Vec<SeenEntry>,
    /// Power-of-two open-addressing table storing `entry_idx + 1` (0 = empty).
    slots: Vec<u32>,
}

impl SeenSet {
    #[inline]
    fn hash_str(s: &str) -> u64 {
        let mut h = FxHasher::default();
        h.write(s.as_bytes());
        h.finish()
    }

    fn clear(&mut self) {
        self.arena.clear();
        if self.slots.is_empty() {
            self.slots.resize(64, 0);
        } else if self.slots.len() > 256 {
            self.slots.truncate(64);
            self.slots.fill(0);
        } else if self.entries.len() * 4 <= self.slots.len() {
            for e in &self.entries {
                self.slots[e.slot_pos as usize] = 0;
            }
        } else {
            self.slots.fill(0);
        }
        self.entries.clear();
    }

    fn rehash(&mut self, new_cap: usize) {
        self.slots.clear();
        self.slots.resize(new_cap, 0);
        let mask = new_cap - 1;
        for (idx, e) in self.entries.iter_mut().enumerate() {
            let mut pos = (e.hash as usize) & mask;
            while self.slots[pos] != 0 {
                pos = (pos + 1) & mask;
            }
            self.slots[pos] = (idx + 1) as u32;
            e.slot_pos = pos as u16;
        }
    }

    #[inline]
    fn find_slot(&self, s: &str, hash: u64) -> (usize, Option<usize>) {
        let mask = self.slots.len() - 1;
        let mut pos = (hash as usize) & mask;
        loop {
            let slot = self.slots[pos];
            if slot == 0 {
                return (pos, None);
            }
            let idx = (slot - 1) as usize;
            let e = self.entries[idx];
            if e.hash == hash {
                let start = e.start as usize;
                let end = start + e.len as usize;
                if &self.arena.as_bytes()[start..end] == s.as_bytes() {
                    return (pos, Some(idx));
                }
            }
            pos = (pos + 1) & mask;
        }
    }

    /// Marks `s` as primary. Returns `None` if newly inserted, `Some(prev_is_primary)` otherwise.
    #[inline]
    fn mark_primary(&mut self, s: &str) -> Option<bool> {
        if (self.entries.len() + 1) * 2 > self.slots.len() {
            self.rehash((self.slots.len() * 2).max(64));
        }
        let hash = Self::hash_str(s);
        let (slot_pos, existing) = self.find_slot(s, hash);
        if let Some(idx) = existing {
            let prev = self.entries[idx].is_primary;
            self.entries[idx].is_primary = true;
            return Some(prev);
        }
        let start = self.arena.len() as u32;
        self.arena.push_str(s);
        let idx = self.entries.len();
        self.entries.push(SeenEntry {
            hash,
            start,
            len: s.len() as u32,
            slot_pos: slot_pos as u16,
            is_primary: true,
        });
        self.slots[slot_pos] = (idx + 1) as u32;
        None
    }

    /// Inserts `s` as non-primary if absent. Returns `true` if inserted.
    #[inline]
    fn insert_secondary(&mut self, s: &str) -> bool {
        if (self.entries.len() + 1) * 2 > self.slots.len() {
            self.rehash((self.slots.len() * 2).max(64));
        }
        let hash = Self::hash_str(s);
        let (slot_pos, existing) = self.find_slot(s, hash);
        if existing.is_some() {
            return false;
        }
        let start = self.arena.len() as u32;
        self.arena.push_str(s);
        let idx = self.entries.len();
        self.entries.push(SeenEntry {
            hash,
            start,
            len: s.len() as u32,
            slot_pos: slot_pos as u16,
            is_primary: false,
        });
        self.slots[slot_pos] = (idx + 1) as u32;
        true
    }
}

#[derive(Default)]
struct KnumScratch {
    half: String,
    full: String,
    mixed_half: String,
    mixed_full: String,
    run: String,
}

struct AssembleBuffers<'a> {
    path_nodes: &'a mut Vec<u32>,
    node_surf_ends: &'a mut Vec<usize>,
    surface_buf: &'a mut String,
    lookup_buf: &'a mut String,
    seen: &'a mut SeenSet,
    surf_cache: &'a mut NodeSurfCache,
    knum: &'a mut KnumScratch,
    cached_today: Option<&'a mut Option<(std::time::Instant, NaiveDate)>>,
}

struct AssembleCtx<'a> {
    lattice: &'a FastLattice,
    reading: &'a str,
    span: Span,
    limit: usize,
    whole_segment_lookup: bool,
    history: &'a UserHistory,
    fullwidth_digits: bool,
}

/// One candidate path collected for a segment before the context-aware order is
/// applied.
#[derive(Clone, Copy)]
struct SegPath {
    cost: i32,
    is_best: bool,
    order: u32,
    start: u32,
    end: u32,
}

/// Reusable node arena and metadata for a segment's candidate paths.
#[derive(Default)]
struct SegPathScratch {
    nodes: Vec<u32>,
    paths: Vec<SegPath>,
    order: u32,
    lex_cache: crate::lex_search::SegLexBonusCache,
}

impl SegPathScratch {
    fn clear(&mut self) {
        self.nodes.clear();
        self.paths.clear();
        self.order = 0;
    }

    fn push(&mut self, cost: i32, is_best: bool, nodes: &[u32]) {
        let start = self.nodes.len() as u32;
        self.nodes.extend_from_slice(nodes);
        let end = self.nodes.len() as u32;
        self.paths.push(SegPath {
            cost,
            is_best,
            order: self.order,
            start,
            end,
        });
        self.order += 1;
    }
}

/// Yields the paths after the first one: the rest of the Pass-2 A* stream,
/// falling back lazily to Pass-1 A* only once Pass 2 is exhausted.
struct SubsequentPathStream<'a, C: ConnCost> {
    lattice: &'a FastLattice,
    span: Span,
    viterbi: &'a mut ViterbiScratch,
    conn: &'a mut C,
    lex: Option<&'a mut LexSearchScratch>,
    pass1_initialized: bool,
}

impl<C: ConnCost> SubsequentPathStream<'_, C> {
    fn next_path_into(&mut self, out_nodes: &mut Vec<u32>) -> Option<i32> {
        if let Some(lex) = self.lex.take()
            && let Some(cost) = lex.next_path_into(out_nodes)
        {
            self.lex = Some(lex);
            return Some(cost);
        }
        if !self.pass1_initialized {
            self.viterbi.init_astar(self.lattice, self.span, self.conn);
            self.pass1_initialized = true;
        }
        self.viterbi
            .next_path_into(self.lattice, self.span, self.conn, out_nodes)
    }
}

#[derive(Default)]
struct ConvertScratch {
    lattice: FastLattice,
    kana2_cache: Kana2Cache,
    viterbi: ViterbiScratch,
    surf_cache: NodeSurfCache,
    best_nodes: Vec<u32>,
    spans: Vec<Span>,
    path_nodes: Vec<u32>,
    node_surf_ends: Vec<usize>,
    surface_buf: String,
    lookup_buf: String,
    seen: SeenSet,
    knum: KnumScratch,
    cached_today: Option<(std::time::Instant, NaiveDate)>,
    collocation: collocation::CollocationScratch,
    lex_search: LexSearchScratch,
    seg_paths: SegPathScratch,
}

thread_local! {
    static CONVERT_SCRATCH: RefCell<ConvertScratch> = RefCell::new(ConvertScratch::default());
}

/// Cost added per extra reading char of a dictionary prediction.
const PREDICT_EXTRA_CHAR_COST: i32 = 200;

/// Appends `surface` to a next-word prediction unless the limit is reached or
/// the surface is already present. Returns whether the candidate was added.
#[inline]
fn push_prediction(
    results: &mut Vec<Candidate>,
    limit: usize,
    surface: &str,
    cost: i32,
    source: CandidateSource,
) -> bool {
    if results.len() >= limit || results.iter().any(|c| c.surface == surface) {
        return false;
    }
    results.push(Candidate::new(surface, "", cost, source));
    true
}

/// What [`Engine::attach_history`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachedHistory {
    /// What happened loading the file, for the log (never history text).
    pub note: Option<String>,
    /// How many items learned before the history was attached were discarded.
    pub discarded: usize,
}

/// Where the history is saved, and whether it may be.
#[derive(Debug)]
struct HistoryStore {
    path: Option<PathBuf>,
    cipher: Option<Arc<dyn HistoryCipher>>,
    /// False when the file exists but could not be read for a reason other
    /// than corruption (no key, permissions): writing would destroy it.
    persist: bool,
}

impl HistoryStore {
    fn writable_path(&self) -> Option<&Path> {
        self.path.as_deref().filter(|_| self.persist)
    }

    /// Finishes `body` (checksum, then encryption if there is a cipher) and
    /// writes it. Call with the store locked and the history lock released.
    fn write(&self, body: Vec<u8>) -> std::io::Result<()> {
        let Some(path) = self.writable_path() else {
            return Ok(());
        };
        let snapshot = UserHistory::finish_snapshot(body);
        let snapshot = match &self.cipher {
            Some(cipher) => encrypt_snapshot(&snapshot, cipher.as_ref())?,
            None => snapshot,
        };
        UserHistory::write_snapshot(path, &snapshot)
    }
}

/// Thread-safe conversion engine. Conversions take a read lock on the history;
/// learning takes a short write lock.
pub struct Engine {
    engine_id: u64,
    dict: Arc<Dictionary>,
    lattice_opts: LatticeOptions,
    history: RwLock<UserHistory>,
    /// Where and how the history is saved. The lock also serializes snapshot
    /// writes (and reset writes) without holding the history lock during file
    /// I/O. Always taken before `history`.
    save_lock: std::sync::Mutex<HistoryStore>,
    /// What went wrong loading the history, if anything (the engine still starts).
    history_warning: Option<String>,
    /// Validated user dictionary entries used by conversion and prediction.
    user_dict: RwLock<Arc<ResolvedUserDict>>,
    /// Fast path: no user dictionary means no lock and no copy during conversion.
    has_user_dict: AtomicBool,
    /// What went wrong loading the user dictionary, if anything.
    user_dict_warning: Option<String>,
    /// Live digit-width setting (the config holds the startup value).
    fullwidth_digits: AtomicBool,
    /// Live emoji/symbol/emoticon candidate setting (the config holds the
    /// startup value).
    emoji_candidates_enabled: AtomicBool,
    config: EngineConfig,
    pool: OnceLock<rayon::ThreadPool>,
    /// POS ids of family and given names (skipped by the collocation rewriter).
    name_ids: Vec<u16>,
    /// Precomputed flag per POS id: `pos_name(id).starts_with("副詞,")`.
    adverb_ids: Vec<bool>,
    /// POS ids worth offering as predictions: not functional words, and for
    /// conjugating words only the base form (no 連用形 "供し" and the like).
    predict_ok: Vec<bool>,
    /// Precomputed per-POS bit flags (`POS_FUNCTIONAL`, `POS_NUMBER`, `POS_PREFIX`).
    pos_flags: Vec<u8>,
    /// Precomputed coarse lexical tag per POS id for `LEXB` bigram reranking.
    lex_tags: Vec<u8>,
    /// Connection costs with Mozc's particle-omission bonus.
    connector: Connector,
    /// Flat `TYPO_ALPHA^3` typing-cost table, built on first use so opening a
    /// dictionary stays cheap and feature-off engines hold no extra memory.
    typing_table: OnceLock<Option<Box<[u16; ime_dict::typing::TYPO_TABLE_LEN]>>>,
}

impl Engine {
    pub fn new(dict: Dictionary, config: EngineConfig) -> std::io::Result<Self> {
        let (history, history_warning, persist_history) = match &config.history_path {
            Some(path) => {
                let outcome = load_for_engine(path, config.history_cipher.as_deref());
                (outcome.history, outcome.note, outcome.persist)
            }
            None => (UserHistory::default(), None, true),
        };

        let pos_count = dict.pos_count();
        let mut unknown_sahen: Option<u16> = None;
        let mut unknown_ippan: Option<u16> = None;
        let mut num_arabic: Option<u16> = None;
        let mut num_any: Option<u16> = None;
        let mut surname_id: Option<u16> = None;
        let mut given_id: Option<u16> = None;
        let mut adverb_ids = vec![false; pos_count];
        let mut predict_ok = vec![true; pos_count];
        let mut lex_tags = vec![LEX_TAG_IGNORE; pos_count];
        let mut conn_noun = vec![false; pos_count];
        let mut conn_conj = vec![false; pos_count];
        dict.for_each_pos_name(|id, name| {
            if unknown_sahen.is_none() && name.starts_with("名詞,サ変接続") {
                unknown_sahen = Some(id);
            }
            if unknown_ippan.is_none() && name.starts_with("名詞,一般") {
                unknown_ippan = Some(id);
            }
            if num_arabic.is_none() && name.starts_with("名詞,数,アラビア数字") {
                num_arabic = Some(id);
            }
            if num_any.is_none() && name.starts_with("名詞,数") {
                num_any = Some(id);
            }
            if surname_id.is_none() && name.starts_with("名詞,固有名詞,人名,姓") {
                surname_id = Some(id);
            }
            if given_id.is_none() && name.starts_with("名詞,固有名詞,人名,名") {
                given_id = Some(id);
            }

            let idx = id as usize;
            if idx < pos_count {
                adverb_ids[idx] = name.starts_with("副詞,");
                // Field 6 of an IPA POS name is the conjugation form.
                let form = name.split(',').nth(5).unwrap_or("*");
                predict_ok[idx] = form == "*" || form == "基本形";
                lex_tags[idx] = lex_pos_tag(dict.pos_class(id), name);
                conn_noun[idx] = connector::is_content_noun_or_pronoun(name);
                conn_conj[idx] = connector::is_content_word_with_conjugation(name);
            }
        });

        let unknown_id = unknown_sahen.or(unknown_ippan).unwrap_or(0);
        let number_id = num_arabic.or(num_any).unwrap_or(unknown_id);
        let lattice_opts = LatticeOptions::with_pos_ids(unknown_id, number_id);
        let (user_dict, user_dict_warning) = match &config.user_dictionary_path {
            Some(path) => {
                let (user_dict, warning) = UserDictionary::load_or_default(path);
                (
                    ResolvedUserDict::resolve(&user_dict, &dict, lattice_opts.unknown_id),
                    warning,
                )
            }
            None => (
                ResolvedUserDict::resolve(
                    &UserDictionary::default(),
                    &dict,
                    lattice_opts.unknown_id,
                ),
                None,
            ),
        };
        let has_user_dict = AtomicBool::new(!user_dict.is_empty());
        let name_ids: Vec<u16> = [surname_id, given_id].into_iter().flatten().collect();
        for (idx, ok) in predict_ok.iter_mut().enumerate() {
            if dict.pos_class(idx as u16).is_functional() {
                *ok = false;
            }
        }
        let pos_flags = (0..pos_count)
            .map(|i| {
                let c = dict.pos_class(i as u16);
                let mut f = 0u8;
                if c.is_functional() {
                    f |= POS_FUNCTIONAL;
                }
                if c == PosClass::Number {
                    f |= POS_NUMBER;
                }
                if c.is_prefix() {
                    f |= POS_PREFIX;
                }
                f
            })
            .collect();
        let connector = Connector::from_flags(conn_noun, conn_conj, config.particle_omission_bonus);
        Ok(Engine {
            engine_id: NEXT_ENGINE_ID.fetch_add(1, Ordering::Relaxed),
            connector,
            name_ids,
            adverb_ids,
            predict_ok,
            pos_flags,
            lex_tags,
            dict: Arc::new(dict),
            lattice_opts,
            history: RwLock::new(history),
            save_lock: std::sync::Mutex::new(HistoryStore {
                path: config.history_path.clone(),
                cipher: config.history_cipher.clone(),
                persist: persist_history,
            }),
            history_warning,
            user_dict: RwLock::new(Arc::new(user_dict)),
            has_user_dict,
            user_dict_warning,
            fullwidth_digits: AtomicBool::new(config.fullwidth_digits),
            emoji_candidates_enabled: AtomicBool::new(config.emoji_candidates_enabled),
            config,
            pool: OnceLock::new(),
            typing_table: OnceLock::new(),
        })
    }

    fn pool(&self) -> &rayon::ThreadPool {
        self.pool.get_or_init(|| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(self.config.threads.max(1))
                .thread_name(|i| format!("kajiki-engine-{i}"))
                .build()
                .expect("failed to build rayon thread pool")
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

    /// Suggests typo-corrected candidates for a raw romaji key sequence,
    /// best first, at most `limit`.
    ///
    /// Returned candidates have [`CandidateSource::TypoCorrection`] and carry
    /// the corrected kana `reading` (and `words` when available) so
    /// [`Engine::learn`] learns the intended word rather than the typo.
    pub fn correct_typos(
        &self,
        raw_keys: &str,
        romaji_config: RomajiConfig,
        limit: usize,
    ) -> Vec<Candidate> {
        crate::typo::correct_typos(self, raw_keys, romaji_config, limit)
    }

    #[inline]
    pub(crate) fn connector(&self) -> &Connector {
        &self.connector
    }

    #[inline]
    pub(crate) fn predict_ok(&self, lid: u16) -> bool {
        self.predict_ok.get(lid as usize).copied().unwrap_or(true)
    }

    #[inline]
    pub(crate) fn typing_step_table(&self) -> Option<&[u16; ime_dict::typing::TYPO_TABLE_LEN]> {
        self.typing_table
            .get_or_init(|| self.dict.build_typing_step_table())
            .as_deref()
    }

    pub(crate) fn history_read(&self) -> std::sync::RwLockReadGuard<'_, UserHistory> {
        self.history.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs only Pass 1 of the conversion search for `reading` and returns the
    /// best path's cost and candidate. Paths whose cost exceeds `max_cost`, or
    /// that contain an unknown node, are rejected before any surface expansion
    /// or `Candidate` allocation.
    pub(crate) fn viterbi_best_path_bounded(
        &self,
        reading: &str,
        max_cost: i32,
    ) -> Option<(i32, bool, Candidate)> {
        if reading.is_empty() {
            return None;
        }
        CONVERT_SCRATCH.with(|cell| match cell.try_borrow_mut() {
            Ok(mut scratch) => self.viterbi_best_path_bounded_with(reading, max_cost, &mut scratch),
            // Re-entered on this thread: use a fresh scratch.
            Err(_) => self.viterbi_best_path_bounded_with(
                reading,
                max_cost,
                &mut ConvertScratch::default(),
            ),
        })
    }

    fn viterbi_best_path_bounded_with(
        &self,
        reading: &str,
        max_cost: i32,
        scratch: &mut ConvertScratch,
    ) -> Option<(i32, bool, Candidate)> {
        let user_dict = self.active_user_dict();
        scratch.kana2_cache.prepare(self.engine_id);
        scratch.lattice.build_with_user_dict(
            &self.dict,
            reading,
            &self.lattice_opts,
            &mut scratch.kana2_cache,
            1,
            user_dict.as_deref(),
        );
        let whole = Span {
            begin: 0,
            end: scratch.lattice.len(),
            left_rid: 0,
            right_lid: 0,
        };
        let mut conn = FastConn::new(&self.dict, &self.connector);
        scratch
            .viterbi
            .compute_forward(&scratch.lattice, whole, &mut conn);
        let best_cost = scratch.viterbi.best_path_1best(
            &scratch.lattice,
            whole,
            &mut conn,
            &mut scratch.best_nodes,
        )?;
        if best_cost > max_cost {
            return None;
        }

        // Unknown nodes make a correction untrustworthy (and are expensive to
        // spell out); reject them before expanding any surface.
        if scratch.best_nodes.iter().any(|&index| {
            let node = scratch.lattice.node(index);
            !node.is_dictionary() && !node.is_user_dict() && !node.is_number()
        }) {
            return None;
        }

        let fullwidth_digits = self.fullwidth_digits();
        let mut surface = String::new();
        let mut words = Vec::with_capacity(scratch.best_nodes.len());
        let mut first_lid = 0u16;
        let mut last_rid = 0u16;
        for (k, &index) in scratch.best_nodes.iter().enumerate() {
            let node = scratch.lattice.node(index);
            if k == 0 {
                first_lid = node.lid;
            }
            last_rid = node.rid;
            let reading_slice = scratch
                .lattice
                .reading_slice(reading, node.begin as usize, node.end as usize)
                .to_string();
            let start = surface.len();
            if node.is_reading_surface() {
                surface.push_str(&reading_slice);
            } else if fullwidth_digits && node.is_number() {
                for c in reading_slice.chars() {
                    surface.push(match c {
                        '!'..='~' => char::from_u32(c as u32 + 0xFEE0).unwrap_or(c),
                        ' ' => '\u{3000}',
                        _ => c,
                    });
                }
            } else {
                scratch
                    .lattice
                    .push_node_surface(&self.dict, reading, node, &mut surface);
            }
            words.push((reading_slice, surface[start..].to_string()));
        }

        let mut candidate = Candidate::new(
            surface,
            reading.to_string(),
            best_cost,
            CandidateSource::TypoCorrection,
        );
        candidate.words = words;
        candidate.lid = first_lid;
        candidate.rid = last_rid;
        Some((best_cost, false, candidate))
    }

    /// Cost-only Pass-1 Viterbi: no surface expansion and no `Candidate`
    /// allocation, for comparing a reading against a typo correction.
    pub(crate) fn viterbi_best_cost(&self, reading: &str) -> Option<i32> {
        if reading.is_empty() {
            return None;
        }
        CONVERT_SCRATCH.with(|cell| match cell.try_borrow_mut() {
            Ok(mut scratch) => self.viterbi_best_cost_with(reading, &mut scratch),
            // Re-entered on this thread: use a fresh scratch.
            Err(_) => self.viterbi_best_cost_with(reading, &mut ConvertScratch::default()),
        })
    }

    fn viterbi_best_cost_with(&self, reading: &str, scratch: &mut ConvertScratch) -> Option<i32> {
        let user_dict = self.active_user_dict();
        scratch.kana2_cache.prepare(self.engine_id);
        scratch.lattice.build_with_user_dict(
            &self.dict,
            reading,
            &self.lattice_opts,
            &mut scratch.kana2_cache,
            1,
            user_dict.as_deref(),
        );
        let whole = Span {
            begin: 0,
            end: scratch.lattice.len(),
            left_rid: 0,
            right_lid: 0,
        };
        let mut conn = FastConn::new(&self.dict, &self.connector);
        scratch
            .viterbi
            .compute_forward(&scratch.lattice, whole, &mut conn);
        scratch
            .viterbi
            .best_total_cost(&scratch.lattice, whole, &mut conn)
    }

    pub fn convert_romaji(&self, romaji: &str) -> Conversion {
        self.convert(&romaji_to_hiragana(romaji))
    }

    /// Converts a kana reading.
    pub fn convert(&self, reading: &str) -> Conversion {
        if reading.is_empty() {
            return Conversion::default();
        }
        let parallel = reading.len() >= self.config.parallel_min_chars
            && reading.chars().count() >= self.config.parallel_min_chars;
        if parallel {
            self.pool().install(|| self.convert_parallel(reading))
        } else {
            CONVERT_SCRATCH.with(|cell| match cell.try_borrow_mut() {
                Ok(mut scratch) => self.convert_sequential(reading, &mut scratch),
                // Re-entered on this thread (e.g. from a callback): use a fresh scratch.
                Err(_) => self.convert_sequential(reading, &mut ConvertScratch::default()),
            })
        }
    }

    /// Returns only the best candidate for `reading`, or `None` when the
    /// reading is empty. Always equal to
    /// `self.convert(reading).candidates.into_iter().next()`.
    ///
    /// Runs sequentially and skips N-best/rewriter work that cannot change the
    /// first candidate.
    pub fn convert_best(&self, reading: &str) -> Option<Candidate> {
        if reading.is_empty() {
            return None;
        }
        CONVERT_SCRATCH.with(|cell| match cell.try_borrow_mut() {
            Ok(mut scratch) => self.convert_best_sequential(reading, &mut scratch),
            // Re-entered on this thread: use a fresh scratch.
            Err(_) => self.convert_best_sequential(reading, &mut ConvertScratch::default()),
        })
    }

    fn convert_best_sequential(
        &self,
        reading: &str,
        scratch: &mut ConvertScratch,
    ) -> Option<Candidate> {
        let fullwidth_digits = self.fullwidth_digits();
        let history = self.history.read().unwrap_or_else(PoisonError::into_inner);
        let user_dict = self.active_user_dict();
        scratch.kana2_cache.prepare(self.engine_id);
        scratch.lattice.build_with_user_dict(
            &self.dict,
            reading,
            &self.lattice_opts,
            &mut scratch.kana2_cache,
            self.config.nbest_paths,
            user_dict.as_deref(),
        );
        scratch.surf_cache.reset(
            scratch.lattice.node_count(),
            scratch.lattice.homophone_count(),
        );
        let mut conn = FastConn::new(&self.dict, &self.connector);
        let whole = Span {
            begin: 0,
            end: scratch.lattice.len(),
            left_rid: 0,
            right_lid: 0,
        };

        let use_lex = self.dict.has_lex_bigrams() && scratch.lattice.len() >= 4;
        let mut lex_active = false;
        let mut best_cost = 0i32;

        if use_lex {
            scratch
                .viterbi
                .compute_forward(&scratch.lattice, whole, &mut conn);
            if let Some(best_p1) = scratch.viterbi.compute_backward_pruned(
                &scratch.lattice,
                whole,
                &mut conn,
                PRUNE_MARGIN,
            ) {
                lex_active = scratch.lex_search.run(
                    self.dict.as_ref(),
                    &scratch.lattice,
                    reading,
                    whole,
                    &scratch.viterbi,
                    best_p1,
                    &mut conn,
                    &self.lex_tags,
                    &mut scratch.surf_cache,
                    self.dict.as_ref(),
                );
            }
            if lex_active {
                match scratch.lex_search.next_path_into(&mut scratch.best_nodes) {
                    Some(cost) => best_cost = cost,
                    None => lex_active = false,
                }
            }
        }

        if !lex_active {
            if !use_lex {
                scratch
                    .viterbi
                    .compute_forward(&scratch.lattice, whole, &mut conn);
            }
            scratch
                .viterbi
                .init_astar(&scratch.lattice, whole, &mut conn);
            let Some(cost) = scratch.viterbi.next_path_into(
                &scratch.lattice,
                whole,
                &mut conn,
                &mut scratch.best_nodes,
            ) else {
                let mut candidates = rewriter::script_candidates(reading);
                history.rerank(&mut candidates);
                return candidates.into_iter().next();
            };
            best_cost = cost;
        }

        self.segment_spans_into(&scratch.lattice, &scratch.best_nodes, &mut scratch.spans);
        let forced_boundaries = self.apply_boundary_history(
            &history,
            reading,
            &scratch.lattice,
            &scratch.best_nodes,
            &mut scratch.spans,
        );
        if forced_boundaries {
            drop(history);
            return self
                .convert_sequential(reading, scratch)
                .candidates
                .into_iter()
                .next();
        }

        let has_history = !history.is_empty();
        let has_hist_reading = |r: &str| has_history && history.has_reading(r);

        let mut bufs = AssembleBuffers {
            path_nodes: &mut scratch.path_nodes,
            node_surf_ends: &mut scratch.node_surf_ends,
            surface_buf: &mut scratch.surface_buf,
            lookup_buf: &mut scratch.lookup_buf,
            seen: &mut scratch.seen,
            surf_cache: &mut scratch.surf_cache,
            knum: &mut scratch.knum,
            cached_today: Some(&mut scratch.cached_today),
        };

        if scratch.spans.len() == 1 {
            if has_hist_reading(reading) {
                // History can rerank the whole sentence, so use the full path.
                drop(history);
                return self
                    .convert_sequential(reading, scratch)
                    .candidates
                    .into_iter()
                    .next();
            }
            let ctx = AssembleCtx {
                lattice: &scratch.lattice,
                reading,
                span: whole,
                limit: 1,
                whole_segment_lookup: true,
                history: &history,
                fullwidth_digits,
            };
            bufs.seen.clear();
            let mut seen_count = 0usize;
            let mut out: Vec<Candidate> = Vec::with_capacity(1);
            self.push_assembled_path(
                &ctx,
                &scratch.best_nodes,
                best_cost,
                &mut bufs,
                &mut seen_count,
                &mut out,
            );
            return out.into_iter().next();
        }

        // Multi-segment conversion: the sentence top is still the best path,
        // unless the whole sentence has history (then reranking can move it).
        let sent_has_hist = has_hist_reading(reading);
        let mut candidates = if sent_has_hist {
            let sent_ctx = AssembleCtx {
                lattice: &scratch.lattice,
                reading,
                span: whole,
                limit: self.config.sentence_candidates,
                whole_segment_lookup: false,
                history: &history,
                fullwidth_digits,
            };
            let mut stream = SubsequentPathStream {
                lattice: &scratch.lattice,
                span: whole,
                viterbi: &mut scratch.viterbi,
                conn: &mut conn,
                lex: if lex_active {
                    Some(&mut scratch.lex_search)
                } else {
                    None
                },
                pass1_initialized: !lex_active,
            };
            self.assemble_stream(
                &sent_ctx,
                &mut stream,
                Some((&scratch.best_nodes, best_cost)),
                &mut bufs,
            )
        } else {
            let sent_ctx = AssembleCtx {
                lattice: &scratch.lattice,
                reading,
                span: whole,
                limit: 1,
                whole_segment_lookup: false,
                history: &history,
                fullwidth_digits,
            };
            bufs.seen.clear();
            let mut seen_count = 0usize;
            let mut out: Vec<Candidate> = Vec::with_capacity(1);
            self.push_assembled_path(
                &sent_ctx,
                &scratch.best_nodes,
                best_cost,
                &mut bufs,
                &mut seen_count,
                &mut out,
            );
            out
        };

        scratch.seg_paths.lex_cache.clear_conversion();
        let seg_contexts = if lex_active {
            Some(extract_segment_contexts(
                &self.dict,
                &scratch.lattice,
                reading,
                &scratch.best_nodes,
                &scratch.spans,
                &self.lex_tags,
                bufs.surf_cache,
            ))
        } else {
            None
        };

        let mut segments = Vec::with_capacity(scratch.spans.len());
        for (seg_idx, &span) in scratch.spans.iter().enumerate() {
            if seg_idx == 0 && span.begin == 0 && span.left_rid == 0 {
                scratch
                    .viterbi
                    .init_astar(&scratch.lattice, span, &mut conn);
            } else {
                scratch
                    .viterbi
                    .compute_forward(&scratch.lattice, span, &mut conn);
                scratch
                    .viterbi
                    .init_astar(&scratch.lattice, span, &mut conn);
            }
            let span_reading = scratch
                .lattice
                .reading_slice(reading, span.begin, span.end)
                .to_string();
            let seg_has_hist = has_hist_reading(&span_reading);
            // Without history, collocation only looks at the first 12
            // candidates, so collecting more would be wasted work.
            let seg_limit = if seg_has_hist {
                self.config.segment_candidates
            } else {
                collocation::MAX_CANDIDATES
            };
            let seg_ctx = AssembleCtx {
                lattice: &scratch.lattice,
                reading,
                span,
                limit: seg_limit,
                whole_segment_lookup: true,
                history: &history,
                fullwidth_digits,
            };
            let mut seg_cands = if let Some(contexts) = &seg_contexts {
                self.collect_segment_lex_paths(
                    &seg_ctx,
                    &scratch.best_nodes,
                    &contexts[seg_idx],
                    &mut scratch.viterbi,
                    &mut conn,
                    &mut scratch.seg_paths,
                    &mut bufs,
                )
            } else {
                let mut stream = SubsequentPathStream {
                    lattice: &scratch.lattice,
                    span,
                    viterbi: &mut scratch.viterbi,
                    conn: &mut conn,
                    lex: None,
                    pass1_initialized: true,
                };
                self.collect_stream_paths(&seg_ctx, &mut stream, None, &mut bufs)
            };
            if seg_has_hist || seg_cands.is_empty() {
                self.finish_assemble(&seg_ctx, &span_reading, &mut bufs, &mut seg_cands);
            } else if seg_cands.len() < collocation::MAX_CANDIDATES {
                let elig_max = seg_cands[0].cost.saturating_add(collocation::MAX_COST_DIFF);
                self.finish_assemble_eligible(
                    &seg_ctx,
                    &span_reading,
                    &mut bufs,
                    &mut seg_cands,
                    elig_max,
                );
            }
            segments.push(Segment {
                begin: span.begin,
                end: span.end,
                reading: span_reading,
                candidates: seg_cands,
            });
        }

        self.finish_conversion(
            reading,
            &mut candidates,
            &mut segments,
            &history,
            &mut scratch.collocation,
            false,
        );
        candidates.into_iter().next()
    }

    fn convert_sequential(&self, reading: &str, scratch: &mut ConvertScratch) -> Conversion {
        let fullwidth_digits = self.fullwidth_digits();
        let history = self.history.read().unwrap_or_else(PoisonError::into_inner);
        let user_dict = self.active_user_dict();
        scratch.kana2_cache.prepare(self.engine_id);
        scratch.lattice.build_with_user_dict(
            &self.dict,
            reading,
            &self.lattice_opts,
            &mut scratch.kana2_cache,
            self.config.nbest_paths,
            user_dict.as_deref(),
        );
        scratch.surf_cache.reset(
            scratch.lattice.node_count(),
            scratch.lattice.homophone_count(),
        );
        let mut conn = FastConn::new(&self.dict, &self.connector);
        let whole = Span {
            begin: 0,
            end: scratch.lattice.len(),
            left_rid: 0,
            right_lid: 0,
        };

        let use_lex = self.dict.has_lex_bigrams() && scratch.lattice.len() >= 4;
        let mut lex_active = false;
        let mut best_cost = 0i32;

        if use_lex {
            scratch
                .viterbi
                .compute_forward(&scratch.lattice, whole, &mut conn);
            if let Some(best_p1) = scratch.viterbi.compute_backward_pruned(
                &scratch.lattice,
                whole,
                &mut conn,
                PRUNE_MARGIN,
            ) {
                lex_active = scratch.lex_search.run(
                    self.dict.as_ref(),
                    &scratch.lattice,
                    reading,
                    whole,
                    &scratch.viterbi,
                    best_p1,
                    &mut conn,
                    &self.lex_tags,
                    &mut scratch.surf_cache,
                    self.dict.as_ref(),
                );
            }
            if lex_active {
                match scratch.lex_search.next_path_into(&mut scratch.best_nodes) {
                    Some(cost) => best_cost = cost,
                    None => lex_active = false,
                }
            }
        }

        if !lex_active {
            if !use_lex {
                scratch
                    .viterbi
                    .compute_forward(&scratch.lattice, whole, &mut conn);
            }
            scratch
                .viterbi
                .init_astar(&scratch.lattice, whole, &mut conn);
            let Some(cost) = scratch.viterbi.next_path_into(
                &scratch.lattice,
                whole,
                &mut conn,
                &mut scratch.best_nodes,
            ) else {
                let mut candidates = rewriter::script_candidates(reading);
                history.rerank(&mut candidates);
                return Conversion {
                    reading: reading.to_string(),
                    candidates,
                    segments: Vec::new(),
                };
            };
            best_cost = cost;
        }

        self.segment_spans_into(&scratch.lattice, &scratch.best_nodes, &mut scratch.spans);
        let forced_boundaries = self.apply_boundary_history(
            &history,
            reading,
            &scratch.lattice,
            &scratch.best_nodes,
            &mut scratch.spans,
        );

        let mut bufs = AssembleBuffers {
            path_nodes: &mut scratch.path_nodes,
            node_surf_ends: &mut scratch.node_surf_ends,
            surface_buf: &mut scratch.surface_buf,
            lookup_buf: &mut scratch.lookup_buf,
            seen: &mut scratch.seen,
            surf_cache: &mut scratch.surf_cache,
            knum: &mut scratch.knum,
            cached_today: Some(&mut scratch.cached_today),
        };

        let (mut candidates, mut segments) = if scratch.spans.len() == 1 {
            let span0 = scratch.spans[0];
            // Single-segment conversion: `span0 == whole`. Assemble both sentence
            // and segment candidates from a single pass over the live A* stream.
            let sent_limit = self.config.sentence_candidates;
            let seg_limit = self.config.segment_candidates;
            let max_limit = sent_limit.max(seg_limit);

            let ctx = AssembleCtx {
                lattice: &scratch.lattice,
                reading,
                span: whole,
                limit: max_limit,
                whole_segment_lookup: true,
                history: &history,
                fullwidth_digits,
            };

            bufs.seen.clear();
            let mut seen_count = 0usize;
            let mut out: Vec<Candidate> = Vec::with_capacity(max_limit + 8);
            // Only snapshot the strictly smaller limit during the loop; the larger
            // limit consumes `out` directly without a redundant clone + drop.
            let min_limit = sent_limit.min(seg_limit);
            let need_early_snapshot = sent_limit != seg_limit;
            let mut small_out: Option<Vec<Candidate>> =
                (need_early_snapshot && min_limit == 0).then(Vec::new);

            let mut stream = SubsequentPathStream {
                lattice: &scratch.lattice,
                span: whole,
                viterbi: &mut scratch.viterbi,
                conn: &mut conn,
                lex: if lex_active {
                    Some(&mut scratch.lex_search)
                } else {
                    None
                },
                pass1_initialized: !lex_active,
            };

            if max_limit > 0 && self.config.nbest_paths > 0 {
                let mut taken = 1usize;
                let done = self.push_assembled_path(
                    &ctx,
                    &scratch.best_nodes,
                    best_cost,
                    &mut bufs,
                    &mut seen_count,
                    &mut out,
                );
                if need_early_snapshot && small_out.is_none() && seen_count >= min_limit {
                    small_out = Some(out.clone());
                }
                if !done {
                    while taken < self.config.nbest_paths {
                        let Some(cost) = stream.next_path_into(bufs.path_nodes) else {
                            break;
                        };
                        taken += 1;
                        let nodes = std::mem::take(bufs.path_nodes);
                        let done = self.push_assembled_path(
                            &ctx,
                            &nodes,
                            cost,
                            &mut bufs,
                            &mut seen_count,
                            &mut out,
                        );
                        *bufs.path_nodes = nodes;
                        if need_early_snapshot && small_out.is_none() && seen_count >= min_limit {
                            small_out = Some(out.clone());
                        }
                        if done {
                            break;
                        }
                    }
                }
            }

            let (mut candidates, mut seg_cands) = if sent_limit <= seg_limit {
                let s = small_out.unwrap_or_else(|| out.clone());
                (s, out)
            } else {
                let g = small_out.unwrap_or_else(|| out.clone());
                (out, g)
            };

            if sent_limit <= seg_limit && candidates.len() >= seg_cands.len().min(3) {
                // Fast shared path: top-3 candidates and reading are identical for both lists,
                // so run number/date/script rewrites once and avoid rebuilding `SeenSet` for `candidates`.
                self.finish_single_seg_pair(
                    &ctx,
                    reading,
                    &mut bufs,
                    &mut seg_cands,
                    &mut candidates,
                );
            } else {
                // Finish segment candidates first (reusing `bufs.seen` when `seg_limit >= sent_limit`).
                if sent_limit <= seg_limit {
                    self.finish_assemble(&ctx, reading, &mut bufs, &mut seg_cands);
                } else {
                    bufs.seen.clear();
                    for c in &seg_cands {
                        bufs.seen.insert_secondary(&c.surface);
                    }
                    self.finish_assemble(&ctx, reading, &mut bufs, &mut seg_cands);
                }

                // Finish sentence candidates (`whole_segment_lookup = false`).
                let sent_ctx = AssembleCtx {
                    lattice: &scratch.lattice,
                    reading,
                    span: whole,
                    limit: sent_limit,
                    whole_segment_lookup: false,
                    history: &history,
                    fullwidth_digits,
                };
                bufs.seen.clear();
                for c in &candidates {
                    bufs.seen.insert_secondary(&c.surface);
                }
                self.finish_assemble(&sent_ctx, reading, &mut bufs, &mut candidates);
            }

            let seg = Segment {
                begin: span0.begin,
                end: span0.end,
                reading: reading.to_string(),
                candidates: seg_cands,
            };
            (candidates, vec![seg])
        } else {
            // Multi-segment conversion: the whole-sentence N-best still comes from
            // the live Pass-2 stream; segment candidates are re-ranked around the
            // lexical context of the best path.
            let sent_ctx = AssembleCtx {
                lattice: &scratch.lattice,
                reading,
                span: whole,
                limit: self.config.sentence_candidates,
                whole_segment_lookup: false,
                history: &history,
                fullwidth_digits,
            };
            let mut stream = SubsequentPathStream {
                lattice: &scratch.lattice,
                span: whole,
                viterbi: &mut scratch.viterbi,
                conn: &mut conn,
                lex: if lex_active {
                    Some(&mut scratch.lex_search)
                } else {
                    None
                },
                pass1_initialized: !lex_active,
            };
            let candidates = self.assemble_stream(
                &sent_ctx,
                &mut stream,
                Some((&scratch.best_nodes, best_cost)),
                &mut bufs,
            );

            scratch.seg_paths.lex_cache.clear_conversion();
            let seg_contexts = if lex_active && !forced_boundaries {
                Some(extract_segment_contexts(
                    &self.dict,
                    &scratch.lattice,
                    reading,
                    &scratch.best_nodes,
                    &scratch.spans,
                    &self.lex_tags,
                    bufs.surf_cache,
                ))
            } else {
                None
            };

            let mut segments = Vec::with_capacity(scratch.spans.len());
            for (seg_idx, &span) in scratch.spans.iter().enumerate() {
                if !forced_boundaries && seg_idx == 0 && span.begin == 0 && span.left_rid == 0 {
                    // Forward costs and predecessor cache for pos <= span.end are identical
                    // to the whole-sentence pass already in `scratch.viterbi`.
                    scratch
                        .viterbi
                        .init_astar(&scratch.lattice, span, &mut conn);
                } else {
                    scratch
                        .viterbi
                        .compute_forward(&scratch.lattice, span, &mut conn);
                    scratch
                        .viterbi
                        .init_astar(&scratch.lattice, span, &mut conn);
                }
                let seg_ctx = AssembleCtx {
                    lattice: &scratch.lattice,
                    reading,
                    span,
                    limit: self.config.segment_candidates,
                    whole_segment_lookup: true,
                    history: &history,
                    fullwidth_digits,
                };
                let seg_cands = if let Some(contexts) = &seg_contexts {
                    self.assemble_segment_lex(
                        &seg_ctx,
                        &scratch.best_nodes,
                        &contexts[seg_idx],
                        &mut scratch.viterbi,
                        &mut conn,
                        &mut scratch.seg_paths,
                        &mut bufs,
                    )
                } else {
                    let mut stream = SubsequentPathStream {
                        lattice: &scratch.lattice,
                        span,
                        viterbi: &mut scratch.viterbi,
                        conn: &mut conn,
                        lex: None,
                        pass1_initialized: true,
                    };
                    self.assemble_stream(&seg_ctx, &mut stream, None, &mut bufs)
                };
                segments.push(Segment {
                    begin: span.begin,
                    end: span.end,
                    reading: scratch
                        .lattice
                        .reading_slice(reading, span.begin, span.end)
                        .to_string(),
                    candidates: seg_cands,
                });
            }
            (candidates, segments)
        };

        self.finish_conversion(
            reading,
            &mut candidates,
            &mut segments,
            &history,
            &mut scratch.collocation,
            forced_boundaries,
        );
        Conversion {
            reading: reading.to_string(),
            candidates,
            segments,
        }
    }

    fn convert_parallel(&self, reading: &str) -> Conversion {
        let fullwidth_digits = self.fullwidth_digits();
        let history = self.history.read().unwrap_or_else(PoisonError::into_inner);
        let user_dict = self.active_user_dict();
        let lattice = if user_dict.is_some() {
            FastLattice::build_parallel_with_user_dict(
                &self.dict,
                reading,
                &self.lattice_opts,
                user_dict.as_deref(),
            )
        } else {
            FastLattice::build_parallel(&self.dict, reading, &self.lattice_opts)
        };
        let whole = Span {
            begin: 0,
            end: lattice.len(),
            left_rid: 0,
            right_lid: 0,
        };

        let mut viterbi = ViterbiScratch::default();
        let mut conn = FastConn::new(&self.dict, &self.connector);
        let use_lex = self.dict.has_lex_bigrams() && lattice.len() >= 4;
        let mut lex_search = LexSearchScratch::default();
        let mut surf_cache = NodeSurfCache::default();
        surf_cache.reset(lattice.node_count(), lattice.homophone_count());
        let mut lex_active = false;
        let mut best_cost = 0i32;

        if use_lex {
            viterbi.compute_forward(&lattice, whole, &mut conn);
            if let Some(best_p1) =
                viterbi.compute_backward_pruned(&lattice, whole, &mut conn, PRUNE_MARGIN)
            {
                lex_active = lex_search.run(
                    self.dict.as_ref(),
                    &lattice,
                    reading,
                    whole,
                    &viterbi,
                    best_p1,
                    &mut conn,
                    &self.lex_tags,
                    &mut surf_cache,
                    self.dict.as_ref(),
                );
            }
        }

        let mut best_nodes = Vec::new();
        if lex_active {
            match lex_search.next_path_into(&mut best_nodes) {
                Some(cost) => best_cost = cost,
                None => lex_active = false,
            }
        }
        if !lex_active {
            if !use_lex {
                viterbi.compute_forward(&lattice, whole, &mut conn);
            }
            viterbi.init_astar(&lattice, whole, &mut conn);
            let Some(cost) = viterbi.next_path_into(&lattice, whole, &mut conn, &mut best_nodes)
            else {
                let mut candidates = rewriter::script_candidates(reading);
                history.rerank(&mut candidates);
                return Conversion {
                    reading: reading.to_string(),
                    candidates,
                    segments: Vec::new(),
                };
            };
            best_cost = cost;
        }

        let mut spans = Vec::with_capacity(8);
        self.segment_spans_into(&lattice, &best_nodes, &mut spans);
        let forced_boundaries =
            self.apply_boundary_history(&history, reading, &lattice, &best_nodes, &mut spans);

        let seg_contexts = (lex_active && !forced_boundaries).then(|| {
            extract_segment_contexts(
                &self.dict,
                &lattice,
                reading,
                &best_nodes,
                &spans,
                &self.lex_tags,
                &mut surf_cache,
            )
        });

        let sentence = || {
            let mut path_nodes = Vec::new();
            let mut node_surf_ends = Vec::new();
            let mut surface_buf = String::new();
            let mut lookup_buf = String::new();
            let mut seen = SeenSet::default();
            let mut surf_cache = NodeSurfCache::default();
            surf_cache.reset(lattice.node_count(), lattice.homophone_count());
            let mut knum = KnumScratch::default();
            let mut bufs = AssembleBuffers {
                path_nodes: &mut path_nodes,
                node_surf_ends: &mut node_surf_ends,
                surface_buf: &mut surface_buf,
                lookup_buf: &mut lookup_buf,
                seen: &mut seen,
                surf_cache: &mut surf_cache,
                knum: &mut knum,
                cached_today: None,
            };
            let ctx = AssembleCtx {
                lattice: &lattice,
                reading,
                span: whole,
                limit: self.config.sentence_candidates,
                whole_segment_lookup: false,
                history: &history,
                fullwidth_digits,
            };
            let mut stream = SubsequentPathStream {
                lattice: &lattice,
                span: whole,
                viterbi: &mut viterbi,
                conn: &mut conn,
                lex: if lex_active {
                    Some(&mut lex_search)
                } else {
                    None
                },
                pass1_initialized: !lex_active,
            };
            self.assemble_stream(&ctx, &mut stream, Some((&best_nodes, best_cost)), &mut bufs)
        };
        let segment = |span: &Span, context: Option<&SegmentLexContext>| {
            let mut seg_vit = ViterbiScratch::default();
            let mut seg_conn = FastConn::new(&self.dict, &self.connector);
            seg_vit.compute_forward(&lattice, *span, &mut seg_conn);
            seg_vit.init_astar(&lattice, *span, &mut seg_conn);
            let mut path_nodes = Vec::new();
            let mut node_surf_ends = Vec::new();
            let mut surface_buf = String::new();
            let mut lookup_buf = String::new();
            let mut seen = SeenSet::default();
            let mut surf_cache = NodeSurfCache::default();
            surf_cache.reset(lattice.node_count(), lattice.homophone_count());
            let mut knum = KnumScratch::default();
            let mut bufs = AssembleBuffers {
                path_nodes: &mut path_nodes,
                node_surf_ends: &mut node_surf_ends,
                surface_buf: &mut surface_buf,
                lookup_buf: &mut lookup_buf,
                seen: &mut seen,
                surf_cache: &mut surf_cache,
                knum: &mut knum,
                cached_today: None,
            };
            let ctx = AssembleCtx {
                lattice: &lattice,
                reading,
                span: *span,
                limit: self.config.segment_candidates,
                whole_segment_lookup: true,
                history: &history,
                fullwidth_digits,
            };
            let candidates = if let Some(context) = context {
                let mut seg_paths = SegPathScratch::default();
                self.assemble_segment_lex(
                    &ctx,
                    &best_nodes,
                    context,
                    &mut seg_vit,
                    &mut seg_conn,
                    &mut seg_paths,
                    &mut bufs,
                )
            } else {
                let mut stream = SubsequentPathStream {
                    lattice: &lattice,
                    span: *span,
                    viterbi: &mut seg_vit,
                    conn: &mut seg_conn,
                    lex: None,
                    pass1_initialized: true,
                };
                self.assemble_stream(&ctx, &mut stream, None, &mut bufs)
            };
            Segment {
                begin: span.begin,
                end: span.end,
                reading: lattice
                    .reading_slice(reading, span.begin, span.end)
                    .to_string(),
                candidates,
            }
        };

        let (mut candidates, mut segments) = rayon::join(sentence, || {
            if let Some(contexts) = &seg_contexts {
                spans
                    .par_iter()
                    .zip(contexts.par_iter())
                    .map(|(span, context)| segment(span, Some(context)))
                    .collect::<Vec<_>>()
            } else {
                spans
                    .par_iter()
                    .map(|span| segment(span, None))
                    .collect::<Vec<_>>()
            }
        });

        let mut coll_scratch = collocation::CollocationScratch::default();
        self.finish_conversion(
            reading,
            &mut candidates,
            &mut segments,
            &history,
            &mut coll_scratch,
            forced_boundaries,
        );
        Conversion {
            reading: reading.to_string(),
            candidates,
            segments,
        }
    }

    fn finish_conversion(
        &self,
        reading: &str,
        candidates: &mut Vec<Candidate>,
        segments: &mut [Segment],
        history: &UserHistory,
        coll_scratch: &mut collocation::CollocationScratch,
        forced_boundaries: bool,
    ) {
        let mut reranked = false;
        if self.dict.collocation_count() > 0
            && segments.len() > 1
            && collocation::rewrite_dict(
                segments,
                &self.dict,
                &self.name_ids,
                &self.adverb_ids,
                coll_scratch,
            )
        {
            reranked = true;
        }
        if reranked && !history.is_empty() {
            for s in segments.iter_mut() {
                history.rerank(&mut s.candidates);
            }
        }
        compose_segments(reading, candidates, segments, history, forced_boundaries);
    }

    /// Completions of a partly typed reading, best first, at most `limit`.
    /// Dictionary entries rank by word cost plus `PREDICT_EXTRA_CHAR_COST` per
    /// reading char beyond the first one past `prefix`; only base forms of
    /// content words are offered.
    /// Only readings longer than `prefix` count (the exact reading is what
    /// conversion is for).
    pub fn predict(&self, prefix: &str, limit: usize) -> Vec<Candidate> {
        if prefix.is_empty() || limit == 0 {
            return Vec::new();
        }

        struct TopEntry {
            cost: i32,
            seq: u64,
            surface: String,
            reading: String,
        }

        struct TopK {
            entries: Vec<TopEntry>,
            seq: u64,
            rem: usize,
        }

        impl TopK {
            /// Whether a candidate of `cand_cost` can no longer improve the
            /// bounded Top-K (later candidates have a larger `seq`).
            #[inline]
            fn is_full_at(&self, cand_cost: i32) -> bool {
                self.rem > 0
                    && self.entries.len() == self.rem
                    && cand_cost >= self.entries[self.rem - 1].cost
            }

            /// Offers one dictionary candidate to the bounded Top-K.
            fn consider_cand(
                &mut self,
                history_seen: &FxHashSet<String>,
                cand_cost: i32,
                surface: &str,
                reading: &str,
            ) {
                if self.is_full_at(cand_cost) || history_seen.contains(surface) {
                    return;
                }
                self.seq += 1;
                let seq = self.seq;
                if let Some(pos) = self.entries.iter().position(|e| e.surface == surface) {
                    if cand_cost < self.entries[pos].cost {
                        let mut entry = self.entries.remove(pos);
                        entry.cost = cand_cost;
                        entry.seq = seq;
                        entry.reading.clear();
                        entry.reading.push_str(reading);
                        let insert_at = self
                            .entries
                            .iter()
                            .position(|e| (e.cost, e.seq) > (cand_cost, seq))
                            .unwrap_or(self.entries.len());
                        self.entries.insert(insert_at, entry);
                    }
                } else {
                    let insert_at = self
                        .entries
                        .iter()
                        .position(|e| (e.cost, e.seq) > (cand_cost, seq))
                        .unwrap_or(self.entries.len());
                    self.entries.insert(
                        insert_at,
                        TopEntry {
                            cost: cand_cost,
                            seq,
                            surface: surface.to_string(),
                            reading: reading.to_string(),
                        },
                    );
                    if self.entries.len() > self.rem {
                        self.entries.pop();
                    }
                }
            }
        }

        // History candidates come first, deduplicated by surface.
        let mut results: Vec<Candidate> = Vec::new();
        let mut history_seen: FxHashSet<String> = FxHashSet::default();
        {
            let history = self.history.read().unwrap_or_else(PoisonError::into_inner);
            for (reading, surface, _) in history.starting_with_top(prefix, limit) {
                if results.len() >= limit {
                    break;
                }
                if !history_seen.insert(surface.clone()) {
                    continue;
                }
                results.push(Candidate::new(
                    surface,
                    reading,
                    0,
                    CandidateSource::History,
                ));
            }
        }
        if results.len() >= limit {
            return results;
        }

        // Fill the remaining slots with a bounded Top-K of dictionary entries.
        let rem = limit - results.len();
        let mut top = TopK {
            entries: Vec::with_capacity(rem + 1),
            seq: 0,
            rem,
        };
        let prefix_chars = prefix.chars().count();
        let mut surface_buf = String::new();
        self.dict
            .for_each_predictive(prefix, 1000, |reading, first| {
                let reading_chars = reading.chars().count();
                if reading_chars <= prefix_chars {
                    return true;
                }
                // Longer completions are less likely to be what is being typed.
                let extra_cost =
                    PREDICT_EXTRA_CHAR_COST * (reading_chars - prefix_chars - 1) as i32;
                self.dict.for_each_group_entry_while(first, |e| {
                    let cand_cost = i32::from(e.cost) + extra_cost;
                    // Entries of a group are stored in non-decreasing cost order, so
                    // neither this entry nor any later one can enter the Top-K.
                    if top.is_full_at(cand_cost) {
                        return false;
                    }
                    if !self.predict_ok(e.lid) {
                        return true;
                    }
                    surface_buf.clear();
                    self.dict
                        .push_entry_surface(reading, e.tail, &mut surface_buf);
                    top.consider_cand(&history_seen, cand_cost, &surface_buf, reading);
                    true
                });
                true
            });

        if let Some(ud) = self.active_user_dict() {
            ud.for_each_completion(prefix, |reading, entry| {
                let extra_cost =
                    PREDICT_EXTRA_CHAR_COST * (reading.chars().count() - prefix_chars - 1) as i32;
                top.consider_cand(&history_seen, entry.cost + extra_cost, &entry.word, reading);
            });
        }

        results.reserve(top.entries.len());
        for e in top.entries {
            results.push(Candidate::new(
                e.surface,
                e.reading,
                e.cost,
                CandidateSource::Conversion,
            ));
        }
        results
    }

    /// Records the bigram `prev_surface -> next_surface` in the user history.
    /// Text that looks secret (`is_sensitive_text`) is not learned.
    pub fn learn_next_word(&self, prev_surface: &str, next_surface: &str) {
        if is_sensitive_text(prev_surface) || is_sensitive_text(next_surface) {
            return;
        }
        let mut history = self.history.write().unwrap_or_else(PoisonError::into_inner);
        history.record_bigram(prev_surface, next_surface);
    }

    /// Predicts the words following `prev_surface`, best first, at most `limit`.
    ///
    /// User bigram history comes first, then the dictionary's `ZQRY` general
    /// table (matched against suffixes of `prev_surface`), and finally the
    /// number-counter table (matched against trailing digits, then `"default"`).
    pub fn predict_next(&self, prev_surface: &str, limit: usize) -> Vec<Candidate> {
        if prev_surface.is_empty() || limit == 0 {
            return Vec::new();
        }
        let mut results: Vec<Candidate> = Vec::with_capacity(limit);

        // Priority 1: user bigram history. The lock is released before touching
        // the dictionary.
        {
            let history = self.history.read().unwrap_or_else(PoisonError::into_inner);
            for (surface, _) in history.next_words(prev_surface) {
                if results.len() >= limit {
                    break;
                }
                push_prediction(&mut results, limit, &surface, 0, CandidateSource::History);
            }
        }

        let mut cost: i32 = 0;
        // Priority 2: the dictionary's general zero-query table, longest suffix
        // of `prev_surface` first.
        if results.len() < limit && self.dict.has_zero_query() {
            let max_chars = self.dict.zero_query_max_key_chars().min(16);
            if max_chars > 0 {
                // Start byte offsets of at most the last `max_chars` chars,
                // collected shortest suffix first.
                let mut starts = [0usize; 16];
                let mut count = 0;
                for (idx, _) in prev_surface.char_indices().rev() {
                    if count == max_chars {
                        break;
                    }
                    starts[count] = idx;
                    count += 1;
                }
                for &start in starts[..count].iter().rev() {
                    let suffix = &prev_surface[start..];
                    self.dict
                        .for_each_zero_query(ZeroQueryKind::General, suffix, |surface| {
                            if push_prediction(
                                &mut results,
                                limit,
                                surface,
                                cost,
                                CandidateSource::Conversion,
                            ) {
                                cost += 1;
                            }
                        });
                }
            }
        }

        // Priority 3: the number-counter zero-query table, keyed by the trailing
        // run of ASCII or full-width digits.
        if results.len() < limit && self.dict.has_zero_query() {
            let mut digit_start = prev_surface.len();
            for (idx, c) in prev_surface.char_indices().rev() {
                if c.is_ascii_digit() || matches!(c, '０'..='９') {
                    digit_start = idx;
                } else {
                    break;
                }
            }
            let mut digits = String::new();
            if digit_start < prev_surface.len() {
                digits.reserve(prev_surface.len() - digit_start);
                for c in prev_surface[digit_start..].chars() {
                    let ascii = match c {
                        '０'..='９' => {
                            char::from_u32(u32::from(c) - u32::from('０') + u32::from('0'))
                                .unwrap_or(c)
                        }
                        other => other,
                    };
                    digits.push(ascii);
                }
            }
            if !digits.is_empty() {
                if digits.len() <= 16 {
                    self.dict
                        .for_each_zero_query(ZeroQueryKind::Number, &digits, |surface| {
                            if push_prediction(
                                &mut results,
                                limit,
                                surface,
                                cost,
                                CandidateSource::Conversion,
                            ) {
                                cost += 1;
                            }
                        });
                }
                if results.len() < limit {
                    self.dict
                        .for_each_zero_query(ZeroQueryKind::Number, "default", |surface| {
                            if push_prediction(
                                &mut results,
                                limit,
                                surface,
                                cost,
                                CandidateSource::Conversion,
                            ) {
                                cost += 1;
                            }
                        });
                }
            }
        }

        results
    }

    /// A problem met while loading the user history (the engine started with an
    /// empty one), for the caller to log.
    pub fn history_warning(&self) -> Option<&str> {
        self.history_warning.as_deref()
    }

    /// Whether saves reach the history file.
    pub fn history_persisted(&self) -> bool {
        let store = self
            .save_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        store.path.is_some() && store.persist
    }

    /// Starts saving to `path` (encrypted with `cipher`) after the engine was
    /// opened without a history, for hosts that obtain the key later.
    ///
    /// The file's history replaces whatever was learned in memory meanwhile.
    /// That interim learning is discarded on purpose and never merged: only a
    /// history that was read back authenticated, plus what is learned on top
    /// of it afterwards, ever reaches the encrypted file.
    pub fn attach_history(
        &self,
        path: PathBuf,
        cipher: Option<Arc<dyn HistoryCipher>>,
    ) -> AttachedHistory {
        let mut store = self
            .save_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let outcome = load_for_engine(&path, cipher.as_deref());
        let interim = std::mem::replace(
            &mut *self.history.write().unwrap_or_else(PoisonError::into_inner),
            outcome.history,
        );
        let discarded = interim.total_len();
        drop(interim);
        *store = HistoryStore {
            path: Some(path),
            cipher,
            persist: outcome.persist,
        };
        AttachedHistory {
            note: outcome.note,
            discarded,
        }
    }

    /// A problem met while loading the user dictionary (the engine started with
    /// an empty one), for the caller to log.
    pub fn user_dictionary_warning(&self) -> Option<&str> {
        self.user_dict_warning.as_deref()
    }

    /// Replaces the live user dictionary; the change applies to subsequent
    /// conversions and predictions.
    pub fn set_user_dictionary(&self, dict: UserDictionary) {
        let resolved = ResolvedUserDict::resolve(&dict, &self.dict, self.lattice_opts.unknown_id);
        let is_empty = resolved.is_empty();
        *self
            .user_dict
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Arc::new(resolved);
        self.has_user_dict.store(!is_empty, Ordering::Release);
    }

    pub(crate) fn active_user_dict(&self) -> Option<Arc<ResolvedUserDict>> {
        if !self.has_user_dict.load(Ordering::Acquire) {
            return None;
        }
        let user_dict = self
            .user_dict
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        Some(Arc::clone(&user_dict))
    }

    /// Whether typed digits are written full-width in conversions.
    pub fn fullwidth_digits(&self) -> bool {
        self.fullwidth_digits.load(Ordering::Relaxed)
    }

    /// Changes the digit width without rebuilding the engine.
    pub fn set_fullwidth_digits(&self, enabled: bool) {
        self.fullwidth_digits.store(enabled, Ordering::Relaxed);
    }

    /// Whether emoji, symbol, and emoticon candidates are appended to
    /// segment candidates.
    pub fn emoji_candidates_enabled(&self) -> bool {
        self.emoji_candidates_enabled.load(Ordering::Relaxed)
    }

    /// Changes the emoji/symbol/emoticon candidate setting without rebuilding
    /// the engine.
    pub fn set_emoji_candidates_enabled(&self, enabled: bool) {
        self.emoji_candidates_enabled
            .store(enabled, Ordering::Relaxed);
    }

    /// Clears the history when `seq` is newer than the last applied reset and
    /// persists the result, removing the backups and temp file beside it.
    /// Replaying an old `seq` keeps what was learned since.
    pub fn apply_history_reset(&self, seq: u64) -> std::io::Result<bool> {
        let store = self
            .save_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let body = {
            let mut history = self.history.write().unwrap_or_else(PoisonError::into_inner);
            if !history.reset_if_newer(seq) {
                return Ok(false);
            }
            store
                .writable_path()
                .map(|_| history.encode_snapshot_body())
        };
        // Clearing the history also clears what it left beside the file
        // (backups of unreadable histories, a stale temp file): those hold
        // what the user typed, too.
        if let Some(path) = store.path.as_deref() {
            remove_history_leftovers(path);
        }
        if let Some(body) = body {
            store.write(body)?;
        }
        Ok(true)
    }

    /// Records a committed candidate (sentence or segment) and its words.
    /// Text that looks secret (`is_sensitive_text`) is not learned.
    pub fn learn(&self, candidate: &Candidate) {
        if is_sensitive_text(&candidate.surface) || is_sensitive_text(&candidate.reading) {
            return;
        }
        let mut history = self.history.write().unwrap_or_else(PoisonError::into_inner);
        history.record_candidate(candidate);
    }

    /// Records a user segment-boundary edit (`initial_lengths` -> `final_lengths`,
    /// both in chars summing to `reading.chars().count()`).
    /// Number of learned segment-boundary entries (diagnostics).
    pub fn boundary_count(&self) -> usize {
        self.history
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .boundary_len()
    }

    /// Number of words with learned next words (diagnostics).
    pub fn bigram_key_count(&self) -> usize {
        self.history
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .bigram_key_len()
    }

    /// Text that looks secret (`is_sensitive_text`) is not learned.
    pub fn learn_boundaries(
        &self,
        reading: &str,
        initial_lengths: &[usize],
        final_lengths: &[usize],
    ) {
        if is_sensitive_text(reading) {
            return;
        }
        let mut history = self.history.write().unwrap_or_else(PoisonError::into_inner);
        history.record_boundary_edit(reading, initial_lengths, final_lengths);
    }

    /// Writes a snapshot of the history to its file, if there is one to write.
    ///
    /// The history read lock is held only while the snapshot is encoded (well
    /// under a millisecond for a full history); the file write and fsync happen
    /// after it is released, so a concurrent `learn` does not wait for disk I/O.
    /// `save_lock` keeps concurrent saves and resets in order.
    pub fn save_history(&self) -> std::io::Result<()> {
        let store = self
            .save_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if store.writable_path().is_none() {
            return Ok(());
        }
        let body = self
            .history
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .encode_snapshot_body();
        store.write(body)
    }

    /// Initializes the calling thread's conversion scratch buffers and the
    /// typing-cost table, so the first real conversion does not pay for them.
    pub fn warm_up(&self) {
        let _ = self.convert("きょうは");
        let _ = self.typing_step_table();
    }

    /// Touches every page of the dictionary body once (without `unsafe`), so
    /// the first lookups do not take mmap page faults.
    pub fn prefault_dictionary(&self) {
        let mut acc = 0u8;
        for chunk in self.dict.raw_bytes().chunks(16_384) {
            acc = acc.wrapping_add(chunk[0]);
        }
        std::hint::black_box(acc);
    }

    fn today_cached(
        &self,
        cache: Option<&mut Option<(std::time::Instant, NaiveDate)>>,
    ) -> NaiveDate {
        if let Some(d) = self.config.today {
            return d;
        }
        if let Some(slot) = cache {
            let now = std::time::Instant::now();
            if let Some((ts, d)) = *slot
                && now.duration_since(ts).as_secs() < 1
            {
                return d;
            }
            let d = NaiveDate::today_local();
            *slot = Some((now, d));
            return d;
        }
        NaiveDate::today_local()
    }

    #[inline]
    fn pos_flags_of(&self, id: u16) -> u8 {
        self.pos_flags.get(id as usize).copied().unwrap_or(0)
    }

    /// Whether a segment boundary lies between two adjacent nodes. Uses the
    /// dictionary's segmenter rules (Mozc `segmenter.def`) when present; otherwise
    /// function words join the previous segment and a prefix joins the next one.
    fn is_boundary_fast(&self, prev: FastNode, node: FastNode) -> bool {
        if let Some(b) = self.dict.is_boundary(prev.rid, node.lid) {
            return b;
        }
        let node_func = node.is_dictionary() && (self.pos_flags_of(node.lid) & POS_FUNCTIONAL != 0);
        let prev_pref = prev.is_dictionary() && (self.pos_flags_of(prev.rid) & POS_PREFIX != 0);
        !node_func && !prev_pref
    }

    /// Groups the best path into bunsetsu, writing directly into `out`.
    fn segment_spans_into(&self, lattice: &FastLattice, best_nodes: &[u32], out: &mut Vec<Span>) {
        out.clear();
        if best_nodes.is_empty() {
            return;
        }
        let mut first = 0usize;
        let mut prev_node = lattice.node(best_nodes[0]);
        for i in 1..best_nodes.len() {
            let node = lattice.node(best_nodes[i]);
            if self.is_boundary_fast(prev_node, node) {
                let left_rid = first
                    .checked_sub(1)
                    .map_or(0, |p| lattice.node(best_nodes[p]).rid);
                out.push(Span {
                    begin: lattice.node(best_nodes[first]).begin as usize,
                    end: prev_node.end as usize,
                    left_rid,
                    right_lid: node.lid,
                });
                first = i;
            }
            prev_node = node;
        }
        let left_rid = first
            .checked_sub(1)
            .map_or(0, |p| lattice.node(best_nodes[p]).rid);
        out.push(Span {
            begin: lattice.node(best_nodes[first]).begin as usize,
            end: prev_node.end as usize,
            left_rid,
            right_lid: 0,
        });
    }

    /// Replaces or refines `spans` with a learned boundary for `reading`, if one
    /// applies. Returns whether `spans` changed (so callers can tell Pass-2
    /// context and segment composition to follow the forced boundaries).
    fn apply_boundary_history(
        &self,
        history: &UserHistory,
        reading: &str,
        lattice: &FastLattice,
        best_nodes: &[u32],
        spans: &mut Vec<Span>,
    ) -> bool {
        if !history.has_boundaries() || spans.is_empty() {
            return false;
        }

        // Step 1: an edit recorded for the whole reading wins.
        if let Some(entry) = history.get_boundary(reading) {
            let expected_len = lattice.len();
            let total: usize = entry.lengths.iter().map(|&len| len as usize).sum();
            if total == expected_len {
                let start = spans[0].begin;
                let mut forced = Vec::with_capacity(entry.lengths.len());
                if push_length_spans(&mut forced, start, &entry.lengths, expected_len) {
                    let unchanged = spans.len() == forced.len()
                        && spans
                            .iter()
                            .zip(forced.iter())
                            .all(|(a, b)| a.begin == b.begin && a.end == b.end);
                    if unchanged {
                        return false;
                    }
                    *spans = forced;
                    return true;
                }
            }
        }

        // Step 2: a substring edit (a changed region recorded from another
        // reading) may apply at a segment start.
        if lattice.len() < MIN_SUBSTRING_BOUNDARY_CHARS {
            return false;
        }

        // For each span, the end of its content words just before a run of
        // trailing functional nodes (particles/auxiliaries), if any.
        let mut seg_content_ends = vec![None; spans.len()];
        let mut first_node = 0usize;
        for (k, span) in spans.iter().enumerate() {
            let mut end_node = first_node;
            while end_node < best_nodes.len() {
                let node = lattice.node(best_nodes[end_node]);
                if node.begin as usize >= span.end {
                    break;
                }
                end_node += 1;
            }
            let mut content = end_node;
            while content > first_node {
                let node = lattice.node(best_nodes[content - 1]);
                if node.is_dictionary() && (self.pos_flags_of(node.lid) & POS_FUNCTIONAL != 0) {
                    content -= 1;
                } else {
                    break;
                }
            }
            if content < end_node && content > first_node {
                let e_content = lattice.node(best_nodes[content]).begin as usize;
                if span.begin < e_content && e_content < span.end {
                    seg_content_ends[k] = Some(e_content);
                }
            }
            first_node = end_node;
        }

        let mut new_spans = Vec::with_capacity(spans.len());
        let mut matched = false;
        let mut i = 0;
        while i < spans.len() {
            let start = spans[i].begin;
            let mut applied = false;
            for j in (i..spans.len()).rev() {
                // Longest match first: the whole span run, then a shorter one.
                let e = spans[j].end;
                let char_len = e - start;
                if (MIN_SUBSTRING_BOUNDARY_CHARS..=MAX_BOUNDARY_KEY_CHARS).contains(&char_len)
                    && let Some(entry) =
                        history.get_boundary(lattice.reading_slice(reading, start, e))
                    && push_length_spans(&mut new_spans, start, &entry.lengths, char_len)
                {
                    matched = true;
                    i = j + 1;
                    applied = true;
                    break;
                }
                if let Some(e_content) = seg_content_ends[j] {
                    let char_len = e_content - start;
                    if (MIN_SUBSTRING_BOUNDARY_CHARS..=MAX_BOUNDARY_KEY_CHARS).contains(&char_len)
                        && let Some(entry) =
                            history.get_boundary(lattice.reading_slice(reading, start, e_content))
                        && push_length_spans(&mut new_spans, start, &entry.lengths, char_len)
                    {
                        // Absorb the trailing functional words into the last
                        // forced span.
                        if let Some(last) = new_spans.last_mut() {
                            last.end = spans[j].end;
                        }
                        matched = true;
                        i = j + 1;
                        applied = true;
                        break;
                    }
                }
            }
            if !applied {
                new_spans.push(spans[i]);
                i += 1;
            }
        }

        let changed = new_spans.len() != spans.len()
            || new_spans
                .iter()
                .zip(spans.iter())
                .any(|(a, b)| a.begin != b.begin || a.end != b.end);
        if matched && changed {
            *spans = new_spans;
            return true;
        }
        false
    }

    /// Assembles the full surface for a multi-node path, returning `(has_dict_number, content_nodes)`.
    fn build_path_surface(
        &self,
        lattice: &FastLattice,
        reading: &str,
        fullwidth_digits: bool,
        nodes: &[u32],
        bufs: &mut AssembleBuffers<'_>,
    ) -> (bool, usize) {
        let out = &mut *bufs.surface_buf;
        let node_surf_ends = &mut *bufs.node_surf_ends;
        let surf_cache = &mut *bufs.surf_cache;
        out.clear();
        node_surf_ends.clear();
        let mut has_dict_number = false;
        let mut content_nodes = nodes.len();
        for (k, &i) in nodes.iter().enumerate() {
            let n = lattice.node(i);
            if n.is_dictionary() {
                let flags = self.pos_flags_of(n.lid);
                if flags & POS_NUMBER != 0 {
                    has_dict_number = true;
                }
                if k > 0 && content_nodes == nodes.len() && (flags & POS_FUNCTIONAL != 0) {
                    content_nodes = k;
                }
            }
            if n.is_reading_surface() {
                out.push_str(lattice.reading_slice(reading, n.begin as usize, n.end as usize));
            } else if fullwidth_digits && n.is_number() {
                let slice = lattice.reading_slice(reading, n.begin as usize, n.end as usize);
                for c in slice.chars() {
                    out.push(match c {
                        '!'..='~' => char::from_u32(c as u32 + 0xFEE0).unwrap_or(c),
                        ' ' => '\u{3000}',
                        _ => c,
                    });
                }
            } else {
                let s = surf_cache.get_or_decode(&self.dict, lattice, reading, i, n);
                out.push_str(s);
            }
            node_surf_ends.push(out.len());
        }
        (has_dict_number, content_nodes)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_path_candidate(
        &self,
        ctx: &AssembleCtx<'_>,
        nodes: &[u32],
        cost: i32,
        span_reading: &str,
        surface: String,
        node_surf_ends: &[usize],
        content_nodes: usize,
    ) -> Candidate {
        let mut words = Vec::with_capacity(nodes.len());
        let mut has_fullwidth_number_in_content = false;
        let mut start = 0usize;
        let mut first_lid = 0u16;
        let mut last_rid = 0u16;
        for (k, (&i, &end)) in nodes.iter().zip(node_surf_ends).enumerate() {
            let n = ctx.lattice.node(i);
            if k == 0 {
                first_lid = n.lid;
            }
            last_rid = n.rid;
            let r_slice = ctx
                .lattice
                .reading_slice(ctx.reading, n.begin as usize, n.end as usize);
            let w_surf = if n.is_number() && ctx.fullwidth_digits {
                if k < content_nodes {
                    has_fullwidth_number_in_content = true;
                }
                r_slice.to_string()
            } else {
                surface[start..end].to_string()
            };
            words.push((r_slice.to_string(), w_surf));
            start = end;
        }
        let content = if !has_fullwidth_number_in_content {
            if content_nodes == nodes.len() {
                surface.clone()
            } else if content_nodes == 0 {
                String::new()
            } else {
                surface[..node_surf_ends[content_nodes - 1]].to_string()
            }
        } else {
            let mut c = String::with_capacity(surface.len());
            for (_, w) in &words[..content_nodes] {
                c.push_str(w);
            }
            c
        };
        Candidate {
            surface,
            reading: span_reading.to_string(),
            cost,
            source: CandidateSource::Conversion,
            words,
            content,
            lid: first_lid,
            rid: last_rid,
        }
    }

    /// Computes Arabic-numeral variants of a path (known to contain at least one `PosClass::Number`
    /// dictionary node) into `knum` without allocating temporary Strings or Candidates.
    /// Returns `true` if at least one kanji numeral was converted.
    fn compute_kanji_number_variants(
        &self,
        lattice: &FastLattice,
        reading: &str,
        nodes: &[u32],
        path_surface: &str,
        node_surf_ends: &[usize],
        knum: &mut KnumScratch,
    ) -> bool {
        knum.half.clear();
        knum.full.clear();
        knum.mixed_half.clear();
        knum.mixed_full.clear();
        knum.run.clear();
        let mut changed = false;

        let push_literal = |s: &str, knum: &mut KnumScratch| {
            knum.half.push_str(s);
            knum.full.push_str(s);
            knum.mixed_half.push_str(s);
            knum.mixed_full.push_str(s);
        };

        let flush = |knum: &mut KnumScratch, changed: &mut bool| {
            if knum.run.is_empty() {
                return;
            }
            match kana::parse_kanji_number(&knum.run) {
                Some(n) => {
                    let digits = n.to_string();
                    knum.half.push_str(&digits);
                    knum.full.push_str(&kana::to_fullwidth_ascii(&digits));
                    let mixed = kana::number_to_mixed(n);
                    knum.mixed_half.push_str(&mixed);
                    knum.mixed_full.push_str(&kana::to_fullwidth_ascii(&mixed));
                    *changed = true;
                }
                None => {
                    knum.half.push_str(&knum.run);
                    knum.full.push_str(&knum.run);
                    knum.mixed_half.push_str(&knum.run);
                    knum.mixed_full.push_str(&knum.run);
                }
            }
            knum.run.clear();
        };

        let mut start = 0usize;
        for (k, &i) in nodes.iter().enumerate() {
            let node = lattice.node(i);
            let is_number = node.is_dictionary() && (self.pos_flags_of(node.lid) & POS_NUMBER != 0);
            let end = if nodes.len() == 1 {
                path_surface.len()
            } else {
                node_surf_ends[k]
            };
            let node_surf = if node.is_number() {
                lattice.reading_slice(reading, node.begin as usize, node.end as usize)
            } else {
                &path_surface[start..end]
            };
            start = end;
            // Mozc stores counter words such as 一人 or 四時 with a number lid,
            // so only the leading numerals are converted.
            let numeral_len = if is_number {
                node_surf
                    .char_indices()
                    .find(|&(_, c)| !kana::is_kanji_numeral(c))
                    .map_or(node_surf.len(), |(idx, _)| idx)
            } else {
                0
            };
            if numeral_len == node_surf.len() && is_number {
                knum.run.push_str(node_surf);
            } else if numeral_len > 0 {
                knum.run.push_str(&node_surf[..numeral_len]);
                flush(knum, &mut changed);
                push_literal(&node_surf[numeral_len..], knum);
            } else {
                flush(knum, &mut changed);
                push_literal(node_surf, knum);
            }
        }
        flush(knum, &mut changed);
        changed
    }

    fn push_knum_variants(
        &self,
        ctx: &AssembleCtx<'_>,
        nodes: &[u32],
        cost: i32,
        path: (&str, &str, &[usize]),
        state: (&mut KnumScratch, &mut SeenSet, bool),
        out: &mut Vec<Candidate>,
    ) {
        let (span_reading, path_surface, node_surf_ends) = path;
        let (knum, seen, is_duplicate_primary) = state;
        if !self.compute_kanji_number_variants(
            ctx.lattice,
            ctx.reading,
            nodes,
            path_surface,
            node_surf_ends,
            knum,
        ) {
            return;
        }
        let has_mixed = knum.mixed_half != knum.half;
        if !is_duplicate_primary {
            if has_mixed {
                if seen.insert_secondary(&knum.mixed_half) {
                    out.push(Candidate::new(
                        knum.mixed_half.as_str(),
                        span_reading,
                        cost + 1,
                        CandidateSource::Number,
                    ));
                }
                if seen.insert_secondary(&knum.mixed_full) {
                    out.push(Candidate::new(
                        knum.mixed_full.as_str(),
                        span_reading,
                        cost + 2,
                        CandidateSource::Number,
                    ));
                }
                if seen.insert_secondary(&knum.half) {
                    out.push(Candidate::new(
                        knum.half.as_str(),
                        span_reading,
                        cost + 3,
                        CandidateSource::Number,
                    ));
                }
                if seen.insert_secondary(&knum.full) {
                    out.push(Candidate::new(
                        knum.full.as_str(),
                        span_reading,
                        cost + 4,
                        CandidateSource::Number,
                    ));
                }
            } else {
                if seen.insert_secondary(&knum.half) {
                    out.push(Candidate::new(
                        knum.half.as_str(),
                        span_reading,
                        cost + 1,
                        CandidateSource::Number,
                    ));
                }
                if seen.insert_secondary(&knum.full) {
                    out.push(Candidate::new(
                        knum.full.as_str(),
                        span_reading,
                        cost + 2,
                        CandidateSource::Number,
                    ));
                }
            }
        } else {
            let mut to_insert: Vec<Candidate> = Vec::new();
            if has_mixed {
                for s in [
                    knum.mixed_half.as_str(),
                    knum.mixed_full.as_str(),
                    knum.half.as_str(),
                    knum.full.as_str(),
                ] {
                    if seen.insert_secondary(s) {
                        to_insert.push(Candidate::new(s, span_reading, 0, CandidateSource::Number));
                    }
                }
            } else {
                for s in [knum.half.as_str(), knum.full.as_str()] {
                    if seen.insert_secondary(s) {
                        to_insert.push(Candidate::new(s, span_reading, 0, CandidateSource::Number));
                    }
                }
            }
            if !to_insert.is_empty()
                && let Some(pos) = out.iter().position(|x| x.surface == path_surface)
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

    fn push_assembled_path(
        &self,
        ctx: &AssembleCtx<'_>,
        nodes: &[u32],
        cost: i32,
        bufs: &mut AssembleBuffers<'_>,
        seen_count: &mut usize,
        out: &mut Vec<Candidate>,
    ) -> bool {
        let span_reading = ctx
            .lattice
            .reading_slice(ctx.reading, ctx.span.begin, ctx.span.end);
        if nodes.len() == 1 {
            let idx = nodes[0];
            let n = ctx.lattice.node(idx);
            let has_dict_number = n.is_dictionary() && (self.pos_flags_of(n.lid) & POS_NUMBER != 0);
            let is_fw_num = ctx.fullwidth_digits && n.is_number();
            let surf: &str = if n.is_reading_surface() {
                span_reading
            } else if is_fw_num {
                bufs.surface_buf.clear();
                for c in span_reading.chars() {
                    bufs.surface_buf.push(match c {
                        '!'..='~' => char::from_u32(c as u32 + 0xFEE0).unwrap_or(c),
                        ' ' => '\u{3000}',
                        _ => c,
                    });
                }
                bufs.surface_buf.as_str()
            } else {
                bufs.surf_cache
                    .get_or_decode(&self.dict, ctx.lattice, ctx.reading, idx, n)
            };
            match bufs.seen.mark_primary(surf) {
                None => {
                    *seen_count += 1;
                    let surface = surf.to_string();
                    let reading_s = span_reading.to_string();
                    let (content, w_surf) = if is_fw_num {
                        let w = span_reading.to_string();
                        (w.clone(), w)
                    } else {
                        (surface.clone(), surface.clone())
                    };
                    out.push(Candidate {
                        surface,
                        reading: reading_s.clone(),
                        cost,
                        source: CandidateSource::Conversion,
                        words: vec![(reading_s, w_surf)],
                        content,
                        lid: n.lid,
                        rid: n.rid,
                    });
                    if has_dict_number {
                        self.push_knum_variants(
                            ctx,
                            nodes,
                            cost,
                            (span_reading, surf, &[]),
                            (bufs.knum, bufs.seen, false),
                            out,
                        );
                    }
                    return *seen_count >= ctx.limit;
                }
                Some(false) => {
                    *seen_count += 1;
                    if has_dict_number {
                        self.push_knum_variants(
                            ctx,
                            nodes,
                            cost,
                            (span_reading, surf, &[]),
                            (bufs.knum, bufs.seen, false),
                            out,
                        );
                    }
                    return *seen_count >= ctx.limit;
                }
                Some(true) => {
                    if has_dict_number {
                        self.push_knum_variants(
                            ctx,
                            nodes,
                            cost,
                            (span_reading, surf, &[]),
                            (bufs.knum, bufs.seen, true),
                            out,
                        );
                    }
                    return false;
                }
            }
        }

        let (has_dict_number, content_nodes) =
            self.build_path_surface(ctx.lattice, ctx.reading, ctx.fullwidth_digits, nodes, bufs);
        match bufs.seen.mark_primary(bufs.surface_buf) {
            None => {
                let surface = bufs.surface_buf.clone();
                *seen_count += 1;
                let c = self.build_path_candidate(
                    ctx,
                    nodes,
                    cost,
                    span_reading,
                    surface,
                    bufs.node_surf_ends,
                    content_nodes,
                );
                out.push(c);
                if has_dict_number {
                    self.push_knum_variants(
                        ctx,
                        nodes,
                        cost,
                        (span_reading, bufs.surface_buf, bufs.node_surf_ends),
                        (bufs.knum, bufs.seen, false),
                        out,
                    );
                }
                *seen_count >= ctx.limit
            }
            Some(false) => {
                *seen_count += 1;
                if has_dict_number {
                    self.push_knum_variants(
                        ctx,
                        nodes,
                        cost,
                        (span_reading, bufs.surface_buf, bufs.node_surf_ends),
                        (bufs.knum, bufs.seen, false),
                        out,
                    );
                }
                *seen_count >= ctx.limit
            }
            Some(true) => {
                if has_dict_number {
                    self.push_knum_variants(
                        ctx,
                        nodes,
                        cost,
                        (span_reading, bufs.surface_buf, bufs.node_surf_ends),
                        (bufs.knum, bufs.seen, true),
                        out,
                    );
                }
                false
            }
        }
    }

    /// Appends emoji, symbol, and emoticon candidates registered for the exact
    /// `span_reading`, skipping surfaces that are already present.
    fn append_symbol_candidates(
        &self,
        span_reading: &str,
        seen: &mut SeenSet,
        out: &mut Vec<Candidate>,
    ) {
        if !self.emoji_candidates_enabled() || !self.dict.has_symbols() {
            return;
        }
        let mut idx = 0i32;
        self.dict.for_each_symbol(span_reading, |surface, kind| {
            if !seen.insert_secondary(surface) {
                return;
            }
            let source = match kind {
                SymbolKind::Symbol => CandidateSource::Symbol,
                SymbolKind::Emoji => CandidateSource::Emoji,
                SymbolKind::Emoticon => CandidateSource::Emoticon,
            };
            out.push(Candidate::new(
                surface,
                span_reading,
                SYMBOL_COST + idx,
                source,
            ));
            idx += 1;
        });
    }

    /// Shared `finish_assemble` for single-segment conversions where `sent_cands` is a prefix of
    /// `seg_cands` (containing at least the same top-3 candidates) and `bufs.seen` holds `seg_cands`.
    fn finish_single_seg_pair(
        &self,
        ctx: &AssembleCtx<'_>,
        span_reading: &str,
        bufs: &mut AssembleBuffers<'_>,
        seg_cands: &mut Vec<Candidate>,
        sent_cands: &mut Vec<Candidate>,
    ) {
        let sent_has = |sent: &[Candidate], surf: &str| sent.iter().any(|c| c.surface == surf);

        // 1. Number rewrites for the top 3 candidates of each list. The lists can differ
        // there: kanji-number variants ("1儲け") are inserted into the segment list only.
        for c in number_rewrites(&seg_cands[..seg_cands.len().min(3)], span_reading) {
            if bufs.seen.insert_secondary(&c.surface) {
                seg_cands.push(c);
            }
        }
        for c in number_rewrites(&sent_cands[..sent_cands.len().min(3)], span_reading) {
            if !sent_has(sent_cands, &c.surface) {
                sent_cands.push(c);
            }
        }

        // 2. Date rewrites (only for the 9 date readings).
        if rewriter::is_date_reading(span_reading) {
            let today = self.today_cached(bufs.cached_today.as_deref_mut());
            for c in rewriter::date_candidates(span_reading, today) {
                let need_sent = !sent_has(sent_cands, &c.surface);
                let need_seg = bufs.seen.insert_secondary(&c.surface);
                if need_sent && need_seg {
                    sent_cands.push(c.clone());
                    seg_cands.push(c);
                } else if need_sent {
                    sent_cands.push(c);
                } else if need_seg {
                    seg_cands.push(c);
                }
            }
        }

        // 3. Script rewrites computed once for both lists.
        if !span_reading.is_empty() {
            if span_reading.bytes().any(|b| b.is_ascii_alphanumeric()) {
                for c in rewriter::script_candidates(span_reading) {
                    let need_sent = !sent_has(sent_cands, &c.surface);
                    let need_seg = bufs.seen.insert_secondary(&c.surface);
                    if need_sent && need_seg {
                        sent_cands.push(c.clone());
                        seg_cands.push(c);
                    } else if need_sent {
                        sent_cands.push(c);
                    } else if need_seg {
                        seg_cands.push(c);
                    }
                }
            } else {
                let mut script_idx = 0i32;
                if !sent_has(sent_cands, span_reading) {
                    sent_cands.push(Candidate::new(
                        span_reading,
                        span_reading,
                        rewriter::SCRIPT_COST + script_idx,
                        CandidateSource::Hiragana,
                    ));
                }
                if bufs.seen.insert_secondary(span_reading) {
                    seg_cands.push(Candidate::new(
                        span_reading,
                        span_reading,
                        rewriter::SCRIPT_COST + script_idx,
                        CandidateSource::Hiragana,
                    ));
                }
                script_idx += 1;

                bufs.lookup_buf.clear();
                for c in span_reading.chars() {
                    bufs.lookup_buf.push(match c {
                        '\u{3041}'..='\u{3096}' => char::from_u32(c as u32 + 0x60).unwrap_or(c),
                        '\u{309D}' => '\u{30FD}',
                        '\u{309E}' => '\u{30FE}',
                        _ => c,
                    });
                }
                if bufs.lookup_buf.as_str() != span_reading {
                    if !sent_has(sent_cands, bufs.lookup_buf) {
                        sent_cands.push(Candidate::new(
                            bufs.lookup_buf.as_str(),
                            span_reading,
                            rewriter::SCRIPT_COST + script_idx,
                            CandidateSource::Katakana,
                        ));
                    }
                    if bufs.seen.insert_secondary(bufs.lookup_buf) {
                        seg_cands.push(Candidate::new(
                            bufs.lookup_buf.as_str(),
                            span_reading,
                            rewriter::SCRIPT_COST + script_idx,
                            CandidateSource::Katakana,
                        ));
                    }
                    script_idx += 1;
                }

                bufs.surface_buf.clear();
                kana::push_halfwidth_from_katakana(bufs.lookup_buf, bufs.surface_buf);
                if bufs.surface_buf.as_str() != span_reading
                    && bufs.surface_buf.as_str() != bufs.lookup_buf.as_str()
                {
                    if !sent_has(sent_cands, bufs.surface_buf) {
                        sent_cands.push(Candidate::new(
                            bufs.surface_buf.as_str(),
                            span_reading,
                            rewriter::SCRIPT_COST + script_idx,
                            CandidateSource::HalfWidthKatakana,
                        ));
                    }
                    if bufs.seen.insert_secondary(bufs.surface_buf) {
                        seg_cands.push(Candidate::new(
                            bufs.surface_buf.as_str(),
                            span_reading,
                            rewriter::SCRIPT_COST + script_idx,
                            CandidateSource::HalfWidthKatakana,
                        ));
                    }
                }
            }
        }

        // 4. Exact-reading dictionary entries for `seg_cands` only.
        if ctx.whole_segment_lookup {
            let group_first = if !ctx.lattice.is_digit_at(ctx.span.begin)
                && ctx.lattice.has_recorded_prefix_groups()
            {
                ctx.lattice
                    .lookup_recorded_group(ctx.span.begin, ctx.span.end)
            } else {
                self.dict.lookup_group(span_reading)
            };
            if let Some(first) = group_first {
                let mut prev_tail = u32::MAX;
                self.dict.for_each_group_stored(first, |cost, tail| {
                    let raw_tail = tail & 0x7FFF_FFFF;
                    if raw_tail == prev_tail {
                        return;
                    }
                    prev_tail = raw_tail;
                    bufs.lookup_buf.clear();
                    self.dict
                        .push_entry_surface(span_reading, tail, bufs.lookup_buf);
                    if bufs.seen.insert_secondary(bufs.lookup_buf) {
                        let surface = bufs.lookup_buf.clone();
                        let content = surface.clone();
                        let w_surf = surface.clone();
                        seg_cands.push(Candidate {
                            surface,
                            reading: span_reading.to_string(),
                            cost: LOOKUP_COST + i32::from(cost),
                            source: CandidateSource::Conversion,
                            words: vec![(span_reading.to_string(), w_surf)],
                            content,
                            lid: 0,
                            rid: 0,
                        });
                    }
                });
            }
            self.append_symbol_candidates(span_reading, bufs.seen, seg_cands);
        }
        ctx.history.rerank(seg_cands);
        ctx.history.rerank(sent_cands);
    }

    fn finish_assemble(
        &self,
        ctx: &AssembleCtx<'_>,
        span_reading: &str,
        bufs: &mut AssembleBuffers<'_>,
        out: &mut Vec<Candidate>,
    ) {
        self.finish_assemble_inner(ctx, span_reading, bufs, out, None);
    }

    /// Like `finish_assemble`, but only runs the rewriter sections that can
    /// produce a candidate `collocation::eligible` would look at (`cost <=
    /// elig_max`). Used by the best-only path for segments without history.
    fn finish_assemble_eligible(
        &self,
        ctx: &AssembleCtx<'_>,
        span_reading: &str,
        bufs: &mut AssembleBuffers<'_>,
        out: &mut Vec<Candidate>,
        elig_max: i32,
    ) {
        self.finish_assemble_inner(ctx, span_reading, bufs, out, Some(elig_max));
    }

    fn finish_assemble_inner(
        &self,
        ctx: &AssembleCtx<'_>,
        span_reading: &str,
        bufs: &mut AssembleBuffers<'_>,
        out: &mut Vec<Candidate>,
        elig_max: Option<i32>,
    ) {
        // 1. Number rewrites for top 3 candidates.
        if elig_max.is_none_or(|max| max >= rewriter::NUMBER_COST) {
            let top_n = out.len().min(3);
            for c in number_rewrites(&out[..top_n], span_reading) {
                if bufs.seen.insert_secondary(&c.surface) {
                    out.push(c);
                }
            }
        }

        // 2. Date rewrites (only for the 9 date readings).
        if elig_max.is_none_or(|max| max >= rewriter::DATE_COST)
            && rewriter::is_date_reading(span_reading)
        {
            let today = self.today_cached(bufs.cached_today.as_deref_mut());
            for c in rewriter::date_candidates(span_reading, today) {
                if bufs.seen.insert_secondary(&c.surface) {
                    out.push(c);
                }
            }
        }

        // 3. Script rewrites without allocating already-seen candidates.
        if elig_max.is_none_or(|max| max >= rewriter::SCRIPT_COST) && !span_reading.is_empty() {
            if span_reading.bytes().any(|b| b.is_ascii_alphanumeric()) {
                for c in rewriter::script_candidates(span_reading) {
                    if bufs.seen.insert_secondary(&c.surface) {
                        out.push(c);
                    }
                }
            } else {
                let mut script_idx = 0i32;
                if bufs.seen.insert_secondary(span_reading) {
                    out.push(Candidate::new(
                        span_reading,
                        span_reading,
                        rewriter::SCRIPT_COST + script_idx,
                        CandidateSource::Hiragana,
                    ));
                }
                script_idx += 1;

                bufs.lookup_buf.clear();
                for c in span_reading.chars() {
                    bufs.lookup_buf.push(match c {
                        '\u{3041}'..='\u{3096}' => char::from_u32(c as u32 + 0x60).unwrap_or(c),
                        '\u{309D}' => '\u{30FD}',
                        '\u{309E}' => '\u{30FE}',
                        _ => c,
                    });
                }
                if bufs.lookup_buf.as_str() != span_reading {
                    if bufs.seen.insert_secondary(bufs.lookup_buf) {
                        out.push(Candidate::new(
                            bufs.lookup_buf.as_str(),
                            span_reading,
                            rewriter::SCRIPT_COST + script_idx,
                            CandidateSource::Katakana,
                        ));
                    }
                    script_idx += 1;
                }

                bufs.surface_buf.clear();
                kana::push_halfwidth_from_katakana(bufs.lookup_buf, bufs.surface_buf);
                if bufs.surface_buf.as_str() != span_reading
                    && bufs.surface_buf.as_str() != bufs.lookup_buf.as_str()
                    && bufs.seen.insert_secondary(bufs.surface_buf)
                {
                    out.push(Candidate::new(
                        bufs.surface_buf.as_str(),
                        span_reading,
                        rewriter::SCRIPT_COST + script_idx,
                        CandidateSource::HalfWidthKatakana,
                    ));
                }
            }
        }

        // 4. Exact-reading dictionary entries for segments.
        // Every KIND_READING and KIND_KATAKANA entry is already in `seen` from step 3,
        // and every single-kanji entry is covered here as well.
        if ctx.whole_segment_lookup {
            let group_first = if !ctx.lattice.is_digit_at(ctx.span.begin)
                && ctx.lattice.has_recorded_prefix_groups()
            {
                ctx.lattice
                    .lookup_recorded_group(ctx.span.begin, ctx.span.end)
            } else {
                self.dict.lookup_group(span_reading)
            };
            if let Some(first) = group_first {
                if let Some(elig_max) = elig_max {
                    // Entry costs are non-decreasing within a group, so once an
                    // entry exceeds the eligibility bound no later stored entry
                    // can be eligible either.
                    let mut prev_tail = u32::MAX;
                    self.dict.for_each_group_entry_while(first, |e| {
                        if LOOKUP_COST.saturating_add(i32::from(e.cost)) > elig_max {
                            return false;
                        }
                        if !e.is_stored() {
                            return true;
                        }
                        let raw_tail = e.tail & 0x7FFF_FFFF;
                        if raw_tail == prev_tail {
                            return true;
                        }
                        prev_tail = raw_tail;
                        bufs.lookup_buf.clear();
                        self.dict
                            .push_entry_surface(span_reading, e.tail, bufs.lookup_buf);
                        if bufs.seen.insert_secondary(bufs.lookup_buf) {
                            let surface = bufs.lookup_buf.clone();
                            let content = surface.clone();
                            let w_surf = surface.clone();
                            out.push(Candidate {
                                surface,
                                reading: span_reading.to_string(),
                                cost: LOOKUP_COST + i32::from(e.cost),
                                source: CandidateSource::Conversion,
                                words: vec![(span_reading.to_string(), w_surf)],
                                content,
                                lid: 0,
                                rid: 0,
                            });
                        }
                        true
                    });
                } else {
                    let mut prev_tail = u32::MAX;
                    self.dict.for_each_group_stored(first, |cost, tail| {
                        let raw_tail = tail & 0x7FFF_FFFF;
                        if raw_tail == prev_tail {
                            return;
                        }
                        prev_tail = raw_tail;
                        bufs.lookup_buf.clear();
                        self.dict
                            .push_entry_surface(span_reading, tail, bufs.lookup_buf);
                        if bufs.seen.insert_secondary(bufs.lookup_buf) {
                            let surface = bufs.lookup_buf.clone();
                            let content = surface.clone();
                            let w_surf = surface.clone();
                            out.push(Candidate {
                                surface,
                                reading: span_reading.to_string(),
                                cost: LOOKUP_COST + i32::from(cost),
                                source: CandidateSource::Conversion,
                                words: vec![(span_reading.to_string(), w_surf)],
                                content,
                                lid: 0,
                                rid: 0,
                            });
                        }
                    });
                }
            }
            if elig_max.is_none_or(|max| max >= SYMBOL_COST) {
                self.append_symbol_candidates(span_reading, bufs.seen, out);
            }
        }
        ctx.history.rerank(out);
    }

    fn assemble_stream<C: ConnCost>(
        &self,
        ctx: &AssembleCtx<'_>,
        stream: &mut SubsequentPathStream<'_, C>,
        first_path: Option<(&[u32], i32)>,
        bufs: &mut AssembleBuffers<'_>,
    ) -> Vec<Candidate> {
        let span_reading = ctx
            .lattice
            .reading_slice(ctx.reading, ctx.span.begin, ctx.span.end);
        let mut out = self.collect_stream_paths(ctx, stream, first_path, bufs);
        self.finish_assemble(ctx, span_reading, bufs, &mut out);
        out
    }

    /// The path-collection half of `assemble_stream`, without `finish_assemble`.
    fn collect_stream_paths<C: ConnCost>(
        &self,
        ctx: &AssembleCtx<'_>,
        stream: &mut SubsequentPathStream<'_, C>,
        first_path: Option<(&[u32], i32)>,
        bufs: &mut AssembleBuffers<'_>,
    ) -> Vec<Candidate> {
        bufs.seen.clear();
        let mut seen_count = 0usize;
        let mut out: Vec<Candidate> = Vec::with_capacity(ctx.limit + 8);
        let mut taken = 0usize;

        if let Some((nodes, cost)) = first_path {
            taken = 1;
            let done = self.push_assembled_path(ctx, nodes, cost, bufs, &mut seen_count, &mut out);
            if done {
                return out;
            }
        }

        while taken < self.config.nbest_paths {
            let Some(cost) = stream.next_path_into(bufs.path_nodes) else {
                break;
            };
            taken += 1;
            let nodes = std::mem::take(bufs.path_nodes);
            let done = self.push_assembled_path(ctx, &nodes, cost, bufs, &mut seen_count, &mut out);
            *bufs.path_nodes = nodes;
            if done {
                break;
            }
        }

        out
    }

    /// Collects one segment's Pass-1 and best-Pass-2 paths in context order,
    /// without `finish_assemble`.
    #[allow(clippy::too_many_arguments)]
    fn collect_segment_lex_paths<C: ConnCost>(
        &self,
        ctx: &AssembleCtx<'_>,
        best_nodes: &[u32],
        context: &SegmentLexContext,
        viterbi: &mut ViterbiScratch,
        conn: &mut C,
        paths: &mut SegPathScratch,
        bufs: &mut AssembleBuffers<'_>,
    ) -> Vec<Candidate> {
        let lattice = ctx.lattice;
        let span = ctx.span;
        let best_seg_nodes = &best_nodes[context.node_start..context.node_end];

        paths.clear();
        paths.lex_cache.clear_segment();
        let base = span_path_base_cost(lattice, span, best_seg_nodes, conn);
        let bonus = segment_lex_bonus_cached(
            &self.dict,
            lattice,
            ctx.reading,
            best_seg_nodes,
            context,
            &self.lex_tags,
            bufs.surf_cache,
            &mut paths.lex_cache,
        );
        paths.push(base.saturating_add(bonus), true, best_seg_nodes);

        for _ in 0..self.config.nbest_paths {
            let Some(cost) = viterbi.next_path_into(lattice, span, conn, bufs.path_nodes) else {
                break;
            };
            if bufs.path_nodes.as_slice() == best_seg_nodes {
                continue;
            }
            let bonus = segment_lex_bonus_cached(
                &self.dict,
                lattice,
                ctx.reading,
                bufs.path_nodes.as_slice(),
                context,
                &self.lex_tags,
                bufs.surf_cache,
                &mut paths.lex_cache,
            );
            paths.push(
                cost.saturating_add(bonus),
                false,
                bufs.path_nodes.as_slice(),
            );
        }

        paths.paths.sort_by_key(|p| (p.cost, !p.is_best, p.order));

        bufs.seen.clear();
        let mut seen_count = 0usize;
        let mut out: Vec<Candidate> = Vec::with_capacity(ctx.limit + 8);
        for path in &paths.paths {
            if seen_count >= ctx.limit {
                break;
            }
            self.push_assembled_path(
                ctx,
                &paths.nodes[path.start as usize..path.end as usize],
                path.cost,
                bufs,
                &mut seen_count,
                &mut out,
            );
        }
        out
    }

    /// Collects one segment's Pass-1 and best-Pass-2 paths, scores them with
    /// `segment_lex_bonus`, and assembles them in context order.
    #[allow(clippy::too_many_arguments)]
    fn assemble_segment_lex<C: ConnCost>(
        &self,
        ctx: &AssembleCtx<'_>,
        best_nodes: &[u32],
        context: &SegmentLexContext,
        viterbi: &mut ViterbiScratch,
        conn: &mut C,
        paths: &mut SegPathScratch,
        bufs: &mut AssembleBuffers<'_>,
    ) -> Vec<Candidate> {
        let span_reading = ctx
            .lattice
            .reading_slice(ctx.reading, ctx.span.begin, ctx.span.end);
        let mut out =
            self.collect_segment_lex_paths(ctx, best_nodes, context, viterbi, conn, paths, bufs);
        self.finish_assemble(ctx, span_reading, bufs, &mut out);
        out
    }
}

/// Base cost (`wcost + conn`, no lexical bigrams) of `nodes` as a path through
/// `span`.
fn span_path_base_cost<C: ConnCost>(
    lattice: &FastLattice,
    span: Span,
    nodes: &[u32],
    conn: &mut C,
) -> i32 {
    let mut prev_rid = span.left_rid;
    let mut total = 0i32;
    for &idx in nodes {
        let node = lattice.node(idx);
        total = total
            .saturating_add(conn.cost(prev_rid, node.lid))
            .saturating_add(node.wcost)
            .min(INF);
        prev_rid = node.rid;
    }
    total
        .saturating_add(conn.cost(prev_rid, span.right_lid))
        .min(INF)
}

/// Appends spans for `lengths` starting at `start`, if they are valid segment
/// lengths summing to `expected_len`.
fn push_length_spans(
    out: &mut Vec<Span>,
    start: usize,
    lengths: &[u16],
    expected_len: usize,
) -> bool {
    if lengths.is_empty() {
        return false;
    }
    let mut total = 0usize;
    for &len in lengths {
        if len == 0 {
            return false;
        }
        total += len as usize;
    }
    if total != expected_len {
        return false;
    }
    let mut begin = start;
    for &len in lengths {
        let end = begin + len as usize;
        out.push(Span {
            begin,
            end,
            left_rid: 0,
            right_lid: 0,
        });
        begin = end;
    }
    true
}

/// Puts the concatenation of each segment's top candidate first, so the sentence
/// agrees with segment-level learning. A sentence the user committed as a whole wins.
fn compose_segments(
    reading: &str,
    candidates: &mut Vec<Candidate>,
    segments: &[Segment],
    history: &UserHistory,
    forced_boundaries: bool,
) {
    let Some(first) = candidates.first() else {
        return;
    };
    if segments.is_empty() || (!forced_boundaries && history.get(reading, &first.surface).is_some())
    {
        return;
    }
    // Fast zero-allocation check: in the common case, concatenating segment tops equals `first.surface`.
    let mut rem = first.surface.as_str();
    let mut matches_first = true;
    for s in segments {
        let Some(top) = s.candidates.first() else {
            return;
        };
        if matches_first {
            if let Some(rest) = rem.strip_prefix(top.surface.as_str()) {
                rem = rest;
            } else {
                matches_first = false;
            }
        }
    }
    if matches_first && rem.is_empty() {
        return;
    }
    let total_len: usize = segments.iter().map(|s| s.candidates[0].surface.len()).sum();
    let mut surface = String::with_capacity(total_len);
    let total_words: usize = segments.iter().map(|s| s.candidates[0].words.len()).sum();
    let mut words = Vec::with_capacity(total_words);
    for s in segments {
        let top = &s.candidates[0];
        surface.push_str(&top.surface);
        words.extend(top.words.iter().cloned());
    }
    let mut composed = Candidate::new(surface, reading, first.cost, CandidateSource::Conversion);
    composed.words = words;
    candidates.insert(0, composed);
    dedup_candidates(candidates);
}

/// Number rewrites of `top`: the half-width form of typed full-width digits and the
/// digit-run variants of each candidate.
fn number_rewrites(top: &[Candidate], reading: &str) -> Vec<Candidate> {
    let mut out = Vec::new();
    for c in top {
        let flags = kana::scan_number_chars(&c.surface);
        if flags & 1 != 0 {
            let half = kana::to_halfwidth_ascii(&c.surface);
            if half != c.surface {
                out.push(Candidate::new(
                    half.clone(),
                    reading,
                    rewriter::NUMBER_COST,
                    CandidateSource::Number,
                ));
            }
            out.extend(rewriter::number_candidates(&half, reading));
        } else if flags & 2 != 0 {
            out.extend(rewriter::number_candidates(&c.surface, reading));
        }
    }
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
    use crate::user_dict::{USER_DICT_COST, UserDictEntry, UserPos};

    #[derive(Debug)]
    struct XorCipher;

    fn test_fnv1a64(bytes: &[u8]) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for &byte in bytes {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash
    }

    impl HistoryCipher for XorCipher {
        fn seal(&self, aad: &[u8], plain: &[u8]) -> std::io::Result<Vec<u8>> {
            let mut sealed: Vec<u8> = plain.iter().map(|byte| byte ^ 0x5A).collect();
            let mut tagged = Vec::with_capacity(aad.len() + sealed.len());
            tagged.extend_from_slice(aad);
            tagged.extend_from_slice(&sealed);
            sealed.extend_from_slice(&test_fnv1a64(&tagged).to_le_bytes());
            Ok(sealed)
        }

        fn open(&self, aad: &[u8], sealed: &[u8]) -> std::io::Result<Vec<u8>> {
            if sealed.len() < 8 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "short sealed history",
                ));
            }
            let (ciphertext, stored) = sealed.split_at(sealed.len() - 8);
            let mut tagged = Vec::with_capacity(aad.len() + ciphertext.len());
            tagged.extend_from_slice(aad);
            tagged.extend_from_slice(ciphertext);
            let mut stored_tag = [0u8; 8];
            stored_tag.copy_from_slice(stored);
            if test_fnv1a64(&tagged) != u64::from_le_bytes(stored_tag) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "history authentication failed",
                ));
            }
            Ok(ciphertext.iter().map(|byte| byte ^ 0x5A).collect())
        }
    }

    fn unique_temp_dir(name: &str) -> PathBuf {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        std::env::temp_dir().join(format!(
            "kajiki-engine-{}-{name}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ))
    }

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
        assert!(
            s.contains(&"きょうはいいてんきです"),
            "hiragana rewriter: {s:?}"
        );
        assert!(
            s.contains(&"キョウハイイテンキデス"),
            "katakana rewriter: {s:?}"
        );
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

    fn segment_readings(conv: &Conversion) -> Vec<String> {
        conv.segments.iter().map(|s| s.reading.clone()).collect()
    }

    #[test]
    fn learned_exact_boundary_splits_and_merges_segments() {
        let e = engine();
        let reading = "きょうはいいてんきです";
        assert_eq!(
            segment_readings(&e.convert(reading)),
            ["きょうは", "いい", "てんきです"]
        );

        e.learn_boundaries(reading, &[4, 2, 5], &[3, 3, 5]);
        let conv = e.convert(reading);
        assert_eq!(segment_readings(&conv), ["きょう", "はいい", "てんきです"]);
        let composed: String = conv
            .segments
            .iter()
            .map(|s| s.candidates[0].surface.as_str())
            .collect();
        assert_eq!(conv.candidates[0].surface, composed);

        e.learn_boundaries(reading, &[3, 3, 5], &[6, 5]);
        assert_eq!(
            segment_readings(&e.convert(reading)),
            ["きょうはいい", "てんきです"]
        );

        e.learn_boundaries(reading, &[6, 5], &[11]);
        let merged = e.convert(reading);
        assert_eq!(merged.segments.len(), 1);
        assert_eq!(segment_readings(&merged), [reading]);

        e.learn_boundaries(reading, &[11], &[4, 2, 5]);
        assert_eq!(
            segment_readings(&e.convert(reading)),
            ["きょうは", "いい", "てんきです"]
        );
    }

    #[test]
    fn learned_substring_boundary_applies_at_segment_start_only() {
        // The first two segments change from "きょうは / いい" to "きょう / はいい",
        // recording the changed substring "きょうはいい" (6 chars).
        let e = engine();
        e.learn_boundaries("きょうはいいてんきです", &[4, 2, 5], &[3, 3, 5]);

        // The learned substring starts and ends at segment boundaries, so it
        // splits another sentence at the same position.
        assert_eq!(
            segment_readings(&e.convert("きょうはいいてんきですね")),
            ["きょう", "はいい", "てんきですね"]
        );

        // The same substring appears only in the middle of the first segment
        // here, so it must not be applied.
        let prefixed = "とうきょうはいいてんきです";
        assert!(prefixed.contains("きょうはいい"));
        let learned = e.convert(prefixed);
        let plain = engine().convert(prefixed);
        assert_eq!(segment_readings(&learned), segment_readings(&plain));
        assert_eq!(segment_readings(&plain)[0], "とうきょうは");

        // A 9-char changed substring ending just before the trailing particles
        // is learned; applying it absorbs those particles into the last span.
        let closed = engine();
        closed.learn_boundaries("きょうはいいてんきです", &[4, 2, 3, 2], &[5, 4, 2]);
        assert_eq!(
            segment_readings(&closed.convert("きょうはいいてんきですね")),
            ["きょうはい", "いてんきですね"]
        );
    }

    #[test]
    fn learned_boundary_works_in_parallel_path() {
        let reading = "きょうはいいてんきです";
        let make = |parallel_min_chars| {
            Engine::new(
                subset_dictionary(),
                EngineConfig {
                    parallel_min_chars,
                    ..EngineConfig::default()
                },
            )
            .expect("engine")
        };
        let parallel = make(4);
        let sequential = make(usize::MAX);
        for e in [&parallel, &sequential] {
            e.learn_boundaries(reading, &[4, 2, 5], &[3, 3, 5]);
        }

        let a = parallel.convert(reading);
        let b = sequential.convert(reading);
        assert_eq!(segment_readings(&a), ["きょう", "はいい", "てんきです"]);
        assert_eq!(segment_readings(&a), segment_readings(&b));

        // A merge to one segment also works through the parallel path.
        for e in [&parallel, &sequential] {
            e.learn_boundaries(reading, &[3, 3, 5], &[11]);
        }
        let a = parallel.convert(reading);
        let b = sequential.convert(reading);
        assert_eq!(segment_readings(&a), [reading]);
        assert_eq!(segment_readings(&a), segment_readings(&b));
    }

    #[test]
    fn empty_boundary_history_preserves_conversion() {
        let reading = "きょうはいいてんきです";
        let plain = engine();
        let untouched = engine();
        // An edit with identical initial and final lengths records nothing.
        untouched.learn_boundaries(reading, &[4, 2, 5], &[4, 2, 5]);
        assert_eq!(untouched.history.read().unwrap().boundary_len(), 0);
        assert_eq!(untouched.convert(reading), plain.convert(reading));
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
    fn fullwidth_digits_can_change_without_rebuilding() {
        let e = engine();
        e.set_fullwidth_digits(false);
        assert!(!e.fullwidth_digits());
        assert_eq!(e.convert_romaji("100en").candidates[0].surface, "100円");

        e.set_fullwidth_digits(true);
        assert!(e.fullwidth_digits());
        assert_eq!(e.convert_romaji("100en").candidates[0].surface, "１００円");
    }

    #[test]
    fn history_reset_applies_once_and_clears_memory_and_file() {
        let dir = std::env::temp_dir().join(format!("kajiki-engine-reset-{}", std::process::id()));
        let path = dir.join("history.json");
        let config = EngineConfig {
            history_path: Some(path.clone()),
            ..EngineConfig::default()
        };
        let e = Engine::new(subset_dictionary(), config.clone()).expect("engine");
        e.learn(&Candidate::new(
            "教",
            "きょう",
            0,
            CandidateSource::Conversion,
        ));
        assert_eq!(e.history.read().unwrap().len(), 1);

        assert!(e.apply_history_reset(1).expect("reset"));
        assert!(e.history.read().unwrap().is_empty());
        assert!(UserHistory::load(&path).expect("load").is_empty());

        e.learn(&Candidate::new(
            "京",
            "きょう",
            0,
            CandidateSource::Conversion,
        ));
        e.save_history().expect("save");
        assert_eq!(e.history.read().unwrap().len(), 1);
        // Replaying the same reset must not discard what was learned since.
        assert!(!e.apply_history_reset(1).expect("reset"));
        assert_eq!(e.history.read().unwrap().len(), 1);

        // Restart: the old reset is already recorded in the file.
        let reloaded = Engine::new(subset_dictionary(), config).expect("engine");
        assert!(!reloaded.apply_history_reset(1).expect("reset"));
        assert_eq!(reloaded.history.read().unwrap().len(), 1);
        assert!(
            reloaded
                .history
                .read()
                .unwrap()
                .get("きょう", "京")
                .is_some()
        );

        // A reset requested while the engine was not running clears the rest.
        assert!(reloaded.apply_history_reset(2).expect("reset"));
        assert!(reloaded.history.read().unwrap().is_empty());
        assert!(UserHistory::load(&path).expect("load").is_empty());

        std::fs::remove_dir_all(&dir).expect("cleanup");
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
    fn sensitive_text_is_not_learned() {
        let e = engine();
        e.learn(&Candidate::new(
            "1234",
            "せんにひゃくさんじゅうよん",
            0,
            CandidateSource::Conversion,
        ));
        assert!(
            e.history
                .read()
                .unwrap()
                .get("せんにひゃくさんじゅうよん", "1234")
                .is_none()
        );

        e.learn(&Candidate::new(
            "京",
            "きょう",
            0,
            CandidateSource::Conversion,
        ));
        assert!(e.history.read().unwrap().get("きょう", "京").is_some());

        e.learn_next_word("今日", "1234");
        assert_eq!(e.bigram_key_count(), 0);
    }

    #[test]
    fn learned_words_do_not_resegment_other_text() {
        let e = engine();
        let reading = "きょうはいいてんきです";
        let before = e.convert(reading).candidates[0].surface.clone();

        let mut first = Candidate::new("した", "した", 0, CandidateSource::Conversion);
        first.words = vec![
            ("し".to_string(), "し".to_string()),
            ("た".to_string(), "た".to_string()),
        ];
        e.learn(&first);

        let mut second = Candidate::new("きが", "きが", 0, CandidateSource::Conversion);
        second.words = vec![
            ("き".to_string(), "来".to_string()),
            ("が".to_string(), "が".to_string()),
        ];
        e.learn(&second);

        assert_eq!(e.convert(reading).candidates[0].surface, before);
    }

    #[test]
    fn history_persists() {
        let dir = std::env::temp_dir().join(format!("kajiki-engine-test-{}", std::process::id()));
        let path = dir.join("history.json");
        let config = EngineConfig {
            history_path: Some(path.clone()),
            ..EngineConfig::default()
        };
        let e = Engine::new(subset_dictionary(), config.clone()).expect("engine");
        e.learn(&Candidate::new(
            "教",
            "きょう",
            0,
            CandidateSource::Conversion,
        ));
        e.save_history().expect("save");
        let reloaded = Engine::new(subset_dictionary(), config).expect("engine");
        assert_eq!(reloaded.convert("きょう").candidates[0].surface, "教");
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn encrypted_history_roundtrip_hides_the_words() {
        let dir = unique_temp_dir("encrypted-roundtrip");
        let path = dir.join("history.json");
        let config = EngineConfig {
            history_path: Some(path.clone()),
            history_cipher: Some(Arc::new(XorCipher)),
            ..EngineConfig::default()
        };
        let engine = Engine::new(subset_dictionary(), config.clone()).expect("engine");
        assert!(engine.apply_history_reset(5).expect("reset"));
        engine.learn(&Candidate::new(
            "今日",
            "きょう",
            0,
            CandidateSource::Conversion,
        ));
        engine.save_history().expect("save");

        let bytes = std::fs::read(&path).expect("snapshot");
        assert!(bytes.starts_with(b"RMZCHIST"));
        assert_eq!(
            u32::from_le_bytes(bytes[8..12].try_into().expect("version")),
            crate::history::SNAPSHOT_VERSION_ENCRYPTED
        );
        assert_eq!(
            u64::from_le_bytes(bytes[12..20].try_into().expect("reset seq")),
            5
        );
        assert!(
            !bytes
                .windows("きょう".len())
                .any(|window| window == "きょう".as_bytes()),
            "the reading must not appear in the clear"
        );

        let reloaded = Engine::new(subset_dictionary(), config).expect("reload");
        assert!(
            reloaded
                .history
                .read()
                .unwrap()
                .get("きょう", "今日")
                .is_some()
        );
        assert!(reloaded.history_persisted());

        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    fn corrupt_backups(dir: &Path) -> usize {
        std::fs::read_dir(dir)
            .expect("directory")
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("history.json.corrupt-")
            })
            .count()
    }

    #[test]
    fn plaintext_history_is_refused_when_a_key_is_present() {
        // Both plain forms (binary snapshot, legacy JSON) are unauthenticated:
        // with a key they are moved aside, never loaded.
        for (name, json) in [("plain-binary", false), ("plain-json", true)] {
            let dir = unique_temp_dir(name);
            let path = dir.join("history.json");
            std::fs::create_dir_all(&dir).expect("temp dir");
            let mut plain = UserHistory::new();
            plain.record("きょう", "今日");
            if json {
                std::fs::write(&path, serde_json::to_vec(&plain).expect("json")).expect("write");
            } else {
                plain.save(&path).expect("plain save");
            }
            // Without a key it is still readable (tools, tests).
            assert!(
                UserHistory::load(&path)
                    .expect("plain")
                    .get("きょう", "今日")
                    .is_some()
            );
            let err = UserHistory::load_with(&path, Some(&XorCipher)).expect_err("refused");
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);

            let config = EngineConfig {
                history_path: Some(path.clone()),
                history_cipher: Some(Arc::new(XorCipher)),
                ..EngineConfig::default()
            };
            let engine = Engine::new(subset_dictionary(), config).expect("engine");
            assert!(engine.history.read().unwrap().is_empty(), "{name}");
            assert!(engine.history_persisted(), "{name}");
            assert_eq!(corrupt_backups(&dir), 1, "{name}: moved aside");
            assert!(!path.exists(), "{name}");

            std::fs::remove_dir_all(&dir).expect("cleanup");
        }
    }

    #[test]
    fn reset_removes_backups_and_the_temp_file() {
        let dir = unique_temp_dir("reset-leftovers");
        let path = dir.join("history.json");
        let config = EngineConfig {
            history_path: Some(path.clone()),
            history_cipher: Some(Arc::new(XorCipher)),
            ..EngineConfig::default()
        };
        let engine = Engine::new(subset_dictionary(), config).expect("engine");
        engine.learn(&Candidate::new(
            "今日",
            "きょう",
            0,
            CandidateSource::Conversion,
        ));
        engine.save_history().expect("save");
        std::fs::write(dir.join("history.json.corrupt-100"), b"old words").expect("backup");
        std::fs::write(dir.join("history.json.corrupt-200"), b"old words").expect("backup");
        std::fs::write(dir.join("history.json.tmp"), b"half written").expect("temp");
        std::fs::write(dir.join("settings.json"), b"{}").expect("unrelated");

        // An old sequence clears nothing and removes nothing.
        assert!(!engine.apply_history_reset(0).expect("no reset"));
        assert_eq!(corrupt_backups(&dir), 2);

        assert!(engine.apply_history_reset(1).expect("reset"));
        assert_eq!(corrupt_backups(&dir), 0);
        assert!(!dir.join("history.json.tmp").exists());
        assert!(dir.join("settings.json").exists(), "other files are kept");
        let reloaded = UserHistory::load_with(&path, Some(&XorCipher)).expect("cleared file");
        assert!(reloaded.is_empty());
        assert_eq!(reloaded.reset_seq(), 1);

        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn encrypted_history_without_a_key_is_left_alone() {
        let dir = unique_temp_dir("encrypted-no-key");
        let path = dir.join("history.json");
        let encrypted_config = EngineConfig {
            history_path: Some(path.clone()),
            history_cipher: Some(Arc::new(XorCipher)),
            ..EngineConfig::default()
        };
        let encrypted = Engine::new(subset_dictionary(), encrypted_config).expect("engine");
        encrypted.learn(&Candidate::new(
            "今日",
            "きょう",
            0,
            CandidateSource::Conversion,
        ));
        encrypted.save_history().expect("save");
        let before = std::fs::read(&path).expect("snapshot");

        let config = EngineConfig {
            history_path: Some(path.clone()),
            ..EngineConfig::default()
        };
        let engine = Engine::new(subset_dictionary(), config).expect("engine starts without key");
        assert!(engine.history.read().unwrap().is_empty());
        assert!(!engine.history_persisted());
        engine.save_history().expect("save is a no-op");
        assert_eq!(std::fs::read(&path).expect("snapshot"), before);
        assert!(engine.apply_history_reset(1).expect("reset"));
        assert_eq!(std::fs::read(&path).expect("snapshot"), before);

        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn tampered_encrypted_history_is_moved_aside() {
        let dir = unique_temp_dir("encrypted-tampered");
        let path = dir.join("history.json");
        let config = EngineConfig {
            history_path: Some(path.clone()),
            history_cipher: Some(Arc::new(XorCipher)),
            ..EngineConfig::default()
        };
        let engine = Engine::new(subset_dictionary(), config.clone()).expect("engine");
        engine.learn(&Candidate::new(
            "今日",
            "きょう",
            0,
            CandidateSource::Conversion,
        ));
        engine.save_history().expect("save");

        let mut bytes = std::fs::read(&path).expect("snapshot");
        bytes[crate::history::ENCRYPTED_HEADER_LEN] ^= 0x01;
        std::fs::write(&path, &bytes).expect("tamper");

        let reloaded = Engine::new(subset_dictionary(), config).expect("engine");
        assert!(reloaded.history.read().unwrap().is_empty());
        assert!(reloaded.history_persisted());
        let corrupt = std::fs::read_dir(&dir)
            .expect("directory")
            .filter_map(|entry| entry.ok())
            .any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("history.json.corrupt-")
            });
        assert!(corrupt, "the tampered file should be kept as a backup");

        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn history_attached_later_is_loaded_and_saved_encrypted() {
        let dir = unique_temp_dir("attach-later");
        let path = dir.join("history.json");
        let first = Engine::new(
            subset_dictionary(),
            EngineConfig {
                history_path: Some(path.clone()),
                history_cipher: Some(Arc::new(XorCipher)),
                ..EngineConfig::default()
            },
        )
        .expect("engine");
        first.learn(&Candidate::new(
            "今日",
            "きょう",
            0,
            CandidateSource::Conversion,
        ));
        first.save_history().expect("save");

        // Opened without a history (the key was not available yet).
        let engine = Engine::new(subset_dictionary(), EngineConfig::default()).expect("engine");
        assert!(!engine.history_persisted());
        engine.learn(&Candidate::new(
            "強",
            "きょう",
            0,
            CandidateSource::Conversion,
        ));
        engine.save_history().expect("no file yet");
        let attached = engine.attach_history(path.clone(), Some(Arc::new(XorCipher)));
        assert_eq!(attached.note, None);
        assert_eq!(attached.discarded, 1, "the interim learning is discarded");
        assert!(engine.history_persisted());
        {
            let history = engine.history.read().unwrap();
            assert!(
                history.get("きょう", "今日").is_some(),
                "the file's history is loaded"
            );
            assert!(
                history.get("きょう", "強").is_none(),
                "it replaces the interim one"
            );
        }
        // The discarded learning does not come back through a save either.
        engine.save_history().expect("save right after attach");
        let saved = UserHistory::load_with(&path, Some(&XorCipher)).expect("encrypted file");
        assert!(saved.get("きょう", "強").is_none());
        assert!(saved.get("きょう", "今日").is_some());
        engine.learn(&Candidate::new(
            "京",
            "きょう",
            0,
            CandidateSource::Conversion,
        ));
        engine.save_history().expect("save after attach");
        let reloaded = UserHistory::load_with(&path, Some(&XorCipher)).expect("encrypted file");
        assert!(reloaded.get("きょう", "京").is_some());

        // Attaching a file that is encrypted, without the key: nothing is written.
        let no_key = Engine::new(subset_dictionary(), EngineConfig::default()).expect("engine");
        let before = std::fs::read(&path).expect("snapshot");
        assert!(no_key.attach_history(path.clone(), None).note.is_some());
        assert!(!no_key.history_persisted());
        no_key.save_history().expect("no-op");
        assert_eq!(std::fs::read(&path).expect("snapshot"), before);

        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn changed_clear_reset_seq_is_rejected() {
        let dir = unique_temp_dir("encrypted-clear-reset");
        let path = dir.join("history.json");
        let config = EngineConfig {
            history_path: Some(path.clone()),
            history_cipher: Some(Arc::new(XorCipher)),
            ..EngineConfig::default()
        };
        let engine = Engine::new(subset_dictionary(), config).expect("engine");
        engine.learn(&Candidate::new(
            "今日",
            "きょう",
            0,
            CandidateSource::Conversion,
        ));
        engine.save_history().expect("save");

        let mut bytes = std::fs::read(&path).expect("snapshot");
        bytes[12] ^= 0x01;
        std::fs::write(&path, &bytes).expect("tamper");
        let err = UserHistory::load_with(&path, Some(&XorCipher)).expect_err("rejected");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);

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
    fn convert_best_matches_convert_for_basic_inputs() {
        let e = engine();
        for reading in [
            "",
            "き",
            "きょう",
            "100en",
            "ひゃくえん",
            "きょうはいいてんきです",
            "きょうはぬぬです",
        ] {
            assert_eq!(
                e.convert_best(reading),
                e.convert(reading).candidates.into_iter().next(),
                "{reading:?}"
            );
        }
    }

    #[test]
    fn convert_best_matches_convert_after_learning() {
        let e = engine();

        // Single-segment learning.
        let kyou = e.convert("きょう");
        let kyou_cand = kyou.segments[0]
            .candidates
            .iter()
            .find(|c| c.surface == "京")
            .expect("京")
            .clone();
        e.learn(&kyou_cand);
        assert_eq!(
            e.convert_best("きょう"),
            e.convert("きょう").candidates.into_iter().next()
        );
        assert_eq!(e.convert_best("きょう").expect("best").surface, "京");

        // Learning inside a segment (no entry for the whole sentence).
        let reading = "きょうはいいてんきです";
        let seg_cand = e.convert(reading).segments[0]
            .candidates
            .iter()
            .find(|c| c.surface == "強は")
            .expect("強は")
            .clone();
        e.learn(&seg_cand);
        assert_eq!(
            e.convert_best(reading),
            e.convert(reading).candidates.into_iter().next()
        );
        assert_eq!(
            e.convert_best(reading).expect("best").surface,
            "強はいい天気です"
        );

        // Whole-sentence learning.
        let sent_cand = e.convert(reading).candidates[0].clone();
        e.learn(&sent_cand);
        assert_eq!(
            e.convert_best(reading),
            e.convert(reading).candidates.into_iter().next()
        );
    }

    #[test]
    fn convert_best_matches_convert_with_forced_boundaries() {
        let e = engine();
        let reading = "きょうはいいてんきです";
        e.learn_boundaries(reading, &[4, 2, 5], &[3, 3, 5]);
        assert_eq!(
            e.convert_best(reading),
            e.convert(reading).candidates.into_iter().next()
        );

        // A merge back to a single segment exercises the full-path fallback.
        e.learn_boundaries(reading, &[3, 3, 5], &[11]);
        assert_eq!(
            e.convert_best(reading),
            e.convert(reading).candidates.into_iter().next()
        );
    }

    #[test]
    fn convert_best_matches_convert_after_history_reset() {
        let e = engine();
        e.learn(&Candidate::new(
            "教",
            "きょう",
            0,
            CandidateSource::Conversion,
        ));
        assert!(e.apply_history_reset(1).expect("reset"));
        assert_eq!(
            e.convert_best("きょう"),
            e.convert("きょう").candidates.into_iter().next()
        );
    }

    #[test]
    fn convert_best_matches_convert_broadly() {
        let readings = [
            "あ",
            "き",
            "きょう",
            "きょうは",
            "てんき",
            "にほん",
            "あした",
            "ひとり",
            "いちえん",
            "100en",
            "ひゃくえん",
            "きょうはいいてんきです",
            "きょうはぬぬです",
            "きかいがとまる",
            "かぜをひく",
            "こっちにこい",
            "きのうここではきものをぬいだ",
            "きしゃをみる",
            "とうきょうにいく",
            "すしをたべる",
            "がっこうへいく",
            "きょうはあめです",
            "きょうはいいてんきですきょうはいいてんきですきょうはいいてんきですきょうはいいてんきですきょうはいいてんきですきょうはいいてんきです",
        ];
        let check = |e: &Engine, step: &str| {
            for reading in readings {
                assert_eq!(
                    e.convert_best(reading),
                    e.convert(reading).candidates.into_iter().next(),
                    "{step}: {reading:?}"
                );
            }
        };

        let e = engine();
        check(&e, "no history");
        for reading in readings {
            let conv = e.convert(reading);
            if let Some(top) = conv.candidates.first() {
                e.learn(top);
            }
            for segment in &conv.segments {
                if let Some(top) = segment.candidates.first() {
                    e.learn(top);
                }
            }
        }
        check(&e, "after learning");

        assert!(e.apply_history_reset(1).expect("reset"));
        check(&e, "after reset");
    }

    #[test]
    fn counter_words_get_arabic_variants() {
        // 一人-style words: number lid, counter rid; only the numeral changes.
        let e = engine();
        let s = |r: &str| -> Vec<String> {
            e.convert(r)
                .candidates
                .iter()
                .map(|c| c.surface.clone())
                .collect()
        };
        assert!(
            s("いちえん").contains(&"1円".to_string()),
            "{:?}",
            s("いちえん")
        );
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

    #[test]
    fn predict_completes_longer_readings() {
        let e = engine();
        let cands = e.predict("にほ", 10);
        assert_eq!(surfaces(&cands), vec!["日本", "日本語"]);
    }

    #[test]
    fn predict_skips_the_exact_reading() {
        let e = engine();
        let cands = e.predict("てん", 10);
        assert_eq!(surfaces(&cands), vec!["天気", "転機"]);
    }

    #[test]
    fn predict_orders_by_cost_and_limits() {
        let e = engine();
        let cands = e.predict("きか", 1);
        assert_eq!(surfaces(&cands), vec!["機会"]);
    }

    #[test]
    fn predict_empty_inputs() {
        let e = engine();
        assert!(e.predict("", 5).is_empty());
        assert!(e.predict("にほ", 0).is_empty());
        assert!(e.predict("ぬぬ", 5).is_empty());
    }

    #[test]
    fn predict_puts_history_first() {
        let e = engine();
        e.learn(&Candidate::new(
            "転機",
            "てんき",
            0,
            CandidateSource::Conversion,
        ));
        let cands = e.predict("てん", 10);
        assert_eq!(surfaces(&cands), vec!["転機", "天気"]);
        assert_eq!(cands[0].source, CandidateSource::History);
    }

    fn zero_query_engine(with_zero_query: bool) -> Engine {
        use ime_dict::zero_query::{RawZeroQueryEntry, ZeroQueryKind};

        let mut b = ime_dict::DictionaryBuilder::new();
        b.add_entries(vec![ime_dict::RawEntry {
            reading: "よろしく".into(),
            lid: 1,
            rid: 1,
            cost: 1000,
            surface: "宜しく".into(),
        }]);
        b.set_connection(ime_dict::ConnectionMatrix {
            size: 2,
            costs: vec![0; 4],
        });
        b.set_pos_names(vec!["BOS/EOS,*".into(), "名詞,一般".into()]);
        if with_zero_query {
            b.add_zero_query(vec![
                RawZeroQueryEntry {
                    kind: ZeroQueryKind::General,
                    key: "よろしく".into(),
                    values: vec!["お願いします".into(), "お願いいたします".into()],
                },
                RawZeroQueryEntry {
                    kind: ZeroQueryKind::General,
                    key: "@".into(),
                    values: vec!["gmail.com".into(), "example.com".into()],
                },
                RawZeroQueryEntry {
                    kind: ZeroQueryKind::Number,
                    key: "3".into(),
                    values: vec!["人".into(), "つ".into()],
                },
                RawZeroQueryEntry {
                    kind: ZeroQueryKind::Number,
                    key: "default".into(),
                    values: vec!["個".into(), "円".into(), "人".into()],
                },
            ]);
        }
        Engine::new(
            Dictionary::from_bytes(b.build().expect("build zero query test dict"))
                .expect("load zero query test dict"),
            EngineConfig::default(),
        )
        .expect("zero query engine")
    }

    #[test]
    fn predict_next_merges_history_before_static_without_duplicates() {
        let e = zero_query_engine(true);
        e.learn_next_word("よろしく", "お願いします");
        e.learn_next_word("よろしく", "ありがとうございます");

        let cands = e.predict_next("よろしく", 10);
        assert_eq!(
            surfaces(&cands),
            vec!["ありがとうございます", "お願いします", "お願いいたします"]
        );
        assert_eq!(cands[0].source, CandidateSource::History);
        assert_eq!(cands[1].source, CandidateSource::History);
        assert_eq!(cands[2].source, CandidateSource::Conversion);
    }

    #[test]
    fn predict_next_matches_general_exact_and_suffix() {
        let e = zero_query_engine(true);
        assert_eq!(
            surfaces(&e.predict_next("よろしく", 10)),
            vec!["お願いします", "お願いいたします"]
        );
        assert_eq!(
            surfaces(&e.predict_next("今後ともよろしく", 10)),
            vec!["お願いします", "お願いいたします"]
        );
        assert_eq!(
            surfaces(&e.predict_next("user@", 10)),
            vec!["gmail.com", "example.com"]
        );
    }

    #[test]
    fn predict_next_matches_number_halfwidth_fullwidth_and_default() {
        let e = zero_query_engine(true);
        for prev in ["3", "３", "合計3"] {
            assert_eq!(
                surfaces(&e.predict_next(prev, 10)),
                vec!["人", "つ", "個", "円"],
                "prev={prev:?}"
            );
        }
        assert_eq!(surfaces(&e.predict_next("42", 10)), vec!["個", "円", "人"]);
    }

    #[test]
    fn predict_next_empty_and_no_zqry() {
        let e = zero_query_engine(true);
        assert!(e.predict_next("", 5).is_empty());
        assert!(e.predict_next("よろしく", 0).is_empty());

        let e = zero_query_engine(false);
        assert!(!e.dictionary().has_zero_query());
        e.learn_next_word("今日", "は");
        assert_eq!(surfaces(&e.predict_next("今日", 10)), vec!["は"]);
    }

    fn build_lex_test_dict(with_lex: bool) -> Dictionary {
        use ime_dict::lex::{LEX_TAG_NOUN, LEX_TAG_VERB, lex_pair_hash};
        use ime_dict::segmenter::BoundaryTable;
        use ime_dict::{ConnectionMatrix, DictionaryBuilder, RawEntry};

        // POS ids:
        // 0: BOS/EOS
        // 1: 名詞,一般
        // 2: 助詞,格助詞,一般,*
        // 3: 副詞,一般,*,*,*,*
        // 4: 動詞,自立,*,*,五段・ラ行,基本形
        let pos_names = vec![
            "BOS/EOS,*,*,*".to_string(),
            "名詞,一般,*,*,*,*".to_string(),
            "助詞,格助詞,一般,*".to_string(),
            "副詞,一般,*,*,*,*".to_string(),
            "動詞,自立,*,*,五段・ラ行,基本形".to_string(),
        ];
        let mut b = DictionaryBuilder::new();
        b.add_entries(vec![
            RawEntry {
                reading: "あめ".into(),
                lid: 1,
                rid: 1,
                cost: 1000,
                surface: "雨".into(),
            },
            RawEntry {
                reading: "が".into(),
                lid: 2,
                rid: 2,
                cost: 500,
                surface: "が".into(),
            },
            RawEntry {
                reading: "よく".into(),
                lid: 3,
                rid: 3,
                cost: 1000,
                surface: "よく".into(),
            },
            RawEntry {
                reading: "ふる".into(),
                lid: 4,
                rid: 4,
                cost: 1000,
                surface: "振る".into(),
            },
            RawEntry {
                reading: "ふる".into(),
                lid: 4,
                rid: 4,
                cost: 1200,
                surface: "降る".into(),
            },
        ]);
        let n = pos_names.len();
        b.set_connection(ConnectionMatrix {
            size: n,
            costs: vec![100; n * n],
        });
        // Segment boundaries: split after 助詞(2)->動詞(4), 助詞(2)->副詞(3), 副詞(3)->動詞(4).
        let mut bits = vec![0u8; (n * n).div_ceil(8)];
        for (r, l) in [(2, 4), (2, 3), (3, 4)] {
            let idx = r * n + l;
            bits[idx / 8] |= 1 << (idx % 8);
        }
        b.set_boundaries(BoundaryTable { size: n, bits });
        b.set_pos_names(pos_names);
        if with_lex {
            let h = lex_pair_hash(LEX_TAG_NOUN, "雨", LEX_TAG_VERB, "降");
            b.set_lex_bigrams(vec![(h, -800)], 16);
        }
        Dictionary::from_bytes(b.build().expect("build lex test dict")).expect("load lex test dict")
    }

    #[test]
    fn lex_bigram_reranks_homophone_and_skips_adverb() {
        let base_engine = Engine::new(build_lex_test_dict(false), EngineConfig::default()).unwrap();
        let lex_engine = Engine::new(build_lex_test_dict(true), EngineConfig::default()).unwrap();

        assert!(!base_engine.dictionary().has_lex_bigrams());
        assert!(lex_engine.dictionary().has_lex_bigrams());

        // Without LEXB: "振る" (cost 1000) beats "降る" (cost 1200).
        assert_eq!(
            base_engine.convert("あめがふる").best().unwrap().surface,
            "雨が振る"
        );
        assert_eq!(
            base_engine
                .convert("あめがよくふる")
                .best()
                .unwrap()
                .surface,
            "雨がよく振る"
        );

        // With LEXB: (N,"雨") -> (V,"降") (-800) flips both direct and adverb-skipped cases.
        assert_eq!(
            lex_engine.convert("あめがふる").best().unwrap().surface,
            "雨が降る"
        );
        assert_eq!(
            lex_engine.convert("あめがよくふる").best().unwrap().surface,
            "雨がよく降る"
        );
    }

    fn entry(reading: &str, lid: u16, rid: u16, cost: i32, surface: &str) -> ime_dict::RawEntry {
        ime_dict::RawEntry {
            reading: reading.to_string(),
            lid,
            rid,
            cost: cost as i16,
            surface: surface.to_string(),
        }
    }

    fn build_engine_dict(
        entries: Vec<ime_dict::RawEntry>,
        lex: Option<Vec<(u64, i32)>>,
        pos_names: Vec<String>,
    ) -> Dictionary {
        build_engine_dict_with_boundaries(entries, lex, pos_names, None)
    }

    fn build_engine_dict_with_boundaries(
        entries: Vec<ime_dict::RawEntry>,
        lex: Option<Vec<(u64, i32)>>,
        pos_names: Vec<String>,
        boundaries: Option<ime_dict::segmenter::BoundaryTable>,
    ) -> Dictionary {
        let mut b = ime_dict::DictionaryBuilder::new();
        b.add_entries(entries);
        let n = pos_names.len();
        b.set_connection(ime_dict::ConnectionMatrix {
            size: n,
            costs: vec![0; n * n],
        });
        if let Some(boundaries) = boundaries {
            b.set_boundaries(boundaries);
        }
        if let Some(lex) = lex {
            // A fine scale keeps the test deltas exact inside the i8 quantization.
            b.set_lex_bigrams(lex, 100);
        }
        b.set_pos_names(pos_names);
        Dictionary::from_bytes(b.build().expect("build test dict")).expect("load test dict")
    }

    #[test]
    fn lex_bigram_rescues_homophone_buried_past_nbest_60() {
        use ime_dict::lex::{LEX_TAG_NOUN, lex_pair_hash};

        let pos_names = vec![
            "BOS/EOS,*,*,*,*,*,*".to_string(),
            "名詞,一般,*,*,*,*,*".to_string(),
        ];
        let readings = ["あ", "い", "う", "え", "お", "か", "き", "く"];
        let cheap = ["亜", "伊", "宇", "江", "尾", "加", "紀", "区"];
        let dear = ["阿", "夷", "雨", "恵", "夫", "家", "木", "句"];
        let mut entries = Vec::new();
        for i in 0..readings.len() {
            entries.push(entry(readings[i], 1, 1, 1000, cheap[i]));
            entries.push(entry(readings[i], 1, 1, 1100, dear[i]));
        }
        entries.push(entry("へい", 1, 1, 1000, "瓶"));
        entries.push(entry("へい", 1, 1, 2000, "便"));

        let lex = vec![
            (lex_pair_hash(LEX_TAG_NOUN, "区", LEX_TAG_NOUN, "便"), -1400),
            (lex_pair_hash(LEX_TAG_NOUN, "句", LEX_TAG_NOUN, "便"), -1400),
        ];
        let base_engine = Engine::new(
            build_engine_dict(entries.clone(), None, pos_names.clone()),
            EngineConfig::default(),
        )
        .expect("base engine");
        let lex_engine = Engine::new(
            build_engine_dict(entries, Some(lex), pos_names),
            EngineConfig::default(),
        )
        .expect("lex engine");

        let reading = "あいうえおかきくへい";
        let base = base_engine.convert(reading);
        assert!(
            base.candidates[0].surface.ends_with('瓶'),
            "{:?}",
            surfaces(&base.candidates)
        );
        // With 2^8 paths before the 便 branch, neither the old top-12 nor top-60
        // rerank ever sees it.
        assert!(
            !base.candidates.iter().any(|c| c.surface.ends_with('便')),
            "{:?}",
            surfaces(&base.candidates)
        );

        let conv = lex_engine.convert(reading);
        let expected = format!("{}便", cheap.iter().copied().collect::<String>());
        assert_eq!(conv.candidates[0].surface, expected);
        let last = conv.segments.last().expect("last segment");
        assert_eq!(last.reading, "へい");
        assert_eq!(last.candidates[0].surface, "便");
        assert!(
            last.candidates.iter().any(|c| c.surface == "瓶"),
            "{:?}",
            surfaces(&last.candidates)
        );
    }

    #[test]
    fn lex_bigram_flips_segment_boundary() {
        use ime_dict::lex::{LEX_TAG_NOUN, lex_pair_hash};

        let pos_names = vec![
            "BOS/EOS,*,*,*,*,*,*".to_string(),
            "名詞,一般,*,*,*,*,*".to_string(),
            "助詞,格助詞,一般,*,*,*,*".to_string(),
            "動詞,自立,*,*,五段・ラ行,基本形,*".to_string(),
        ];
        let entries = vec![
            entry("きかい", 1, 1, 1000, "機械"),
            entry("き", 1, 1, 1200, "木"),
            entry("かい", 1, 1, 1100, "絵画"),
            entry("が", 2, 2, 500, "が"),
            entry("とまる", 3, 3, 1000, "止まる"),
        ];
        let lex = vec![(
            lex_pair_hash(LEX_TAG_NOUN, "木", LEX_TAG_NOUN, "絵画"),
            -1500,
        )];
        let base_engine = Engine::new(
            build_engine_dict(entries.clone(), None, pos_names.clone()),
            EngineConfig::default(),
        )
        .expect("base engine");
        let lex_engine = Engine::new(
            build_engine_dict(entries, Some(lex), pos_names),
            EngineConfig::default(),
        )
        .expect("lex engine");

        let reading = "きかいがとまる";
        let base = base_engine.convert(reading);
        assert_eq!(base.candidates[0].surface, "機械が止まる");
        assert_eq!(
            base.segments
                .iter()
                .map(|s| s.reading.as_str())
                .collect::<Vec<_>>(),
            ["きかいが", "とまる"]
        );

        // The fixed-boundary reranker could only reorder 機械が / とまる; the
        // context bigram instead promotes a different split.
        let conv = lex_engine.convert(reading);
        assert_eq!(conv.candidates[0].surface, "木絵画が止まる");
        assert_eq!(
            conv.segments
                .iter()
                .map(|s| s.reading.as_str())
                .collect::<Vec<_>>(),
            ["き", "かいが", "とまる"]
        );
        assert_eq!(conv.segments[0].candidates[0].surface, "木");
        assert_eq!(conv.segments[1].candidates[0].surface, "絵画が");
    }

    #[test]
    fn lex_bigram_positive_penalty_suppresses_wrong_homophone() {
        use ime_dict::lex::{LEX_TAG_NOUN, LEX_TAG_VERB, lex_pair_hash};

        let pos_names = vec![
            "BOS/EOS,*,*,*,*,*,*".to_string(),
            "名詞,一般,*,*,*,*,*".to_string(),
            "助詞,格助詞,一般,*,*,*,*".to_string(),
            "動詞,自立,*,*,五段・ラ行,基本形,*".to_string(),
        ];
        let entries = vec![
            entry("あめ", 1, 1, 1200, "雨"),
            entry("あめ", 1, 1, 1000, "飴"),
            entry("が", 2, 2, 500, "が"),
            entry("ふる", 3, 3, 1000, "降る"),
            entry("ふる", 3, 3, 1200, "振る"),
        ];
        let lex = vec![(lex_pair_hash(LEX_TAG_NOUN, "飴", LEX_TAG_VERB, "降"), 800)];
        let base_engine = Engine::new(
            build_engine_dict(entries.clone(), None, pos_names.clone()),
            EngineConfig::default(),
        )
        .expect("base engine");
        let lex_engine = Engine::new(
            build_engine_dict(entries, Some(lex), pos_names),
            EngineConfig::default(),
        )
        .expect("lex engine");

        let reading = "あめがふる";
        assert_eq!(
            base_engine.convert(reading).candidates[0].surface,
            "飴が降る"
        );
        assert_eq!(
            lex_engine.convert(reading).candidates[0].surface,
            "雨が降る"
        );
    }

    #[test]
    fn learning_beats_strong_lex_bigram() {
        use ime_dict::lex::{LEX_TAG_NOUN, LEX_TAG_VERB, lex_pair_hash};

        let pos_names = vec![
            "BOS/EOS,*,*,*,*,*,*".to_string(),
            "名詞,一般,*,*,*,*,*".to_string(),
            "助詞,格助詞,一般,*,*,*,*".to_string(),
            "動詞,自立,*,*,五段・ラ行,基本形,*".to_string(),
        ];

        // (a)/(c): the learned verb is protected from both the -2000 competitor
        // bonus and the +1000 penalty configured on itself.
        let entries = vec![
            entry("あめ", 1, 1, 1000, "雨"),
            entry("が", 2, 2, 500, "が"),
            entry("ふる", 3, 3, 400, "降る"),
            entry("ふる", 3, 3, 1000, "振る"),
        ];
        let lex = vec![
            (lex_pair_hash(LEX_TAG_NOUN, "雨", LEX_TAG_VERB, "降"), -2000),
            (lex_pair_hash(LEX_TAG_NOUN, "雨", LEX_TAG_VERB, "振"), 1000),
        ];
        let e = Engine::new(
            build_engine_dict(entries, Some(lex), pos_names.clone()),
            EngineConfig::default(),
        )
        .expect("lex engine");
        assert_eq!(e.convert("あめがふる").candidates[0].surface, "雨が降る");
        e.learn(&Candidate::new(
            "振る",
            "ふる",
            0,
            CandidateSource::Conversion,
        ));
        assert_eq!(e.convert("あめがふる").candidates[0].surface, "雨が振る");

        // (b): learning the 機会が segment reranks it ahead of the competing 機械が
        // segment, so 機会が止まる stays first despite 機械's -2000 pair.
        let entries = vec![
            entry("きかい", 1, 1, 1000, "機会"),
            entry("きかい", 1, 1, 1100, "機械"),
            entry("が", 2, 2, 500, "が"),
            entry("とまる", 3, 3, 1000, "止まる"),
        ];
        let lex = vec![(
            lex_pair_hash(LEX_TAG_NOUN, "機械", LEX_TAG_VERB, "止"),
            -2000,
        )];
        let e = Engine::new(
            build_engine_dict(entries, Some(lex), pos_names),
            EngineConfig::default(),
        )
        .expect("lex engine");
        assert_eq!(
            e.convert("きかいがとまる").candidates[0].surface,
            "機械が止まる"
        );
        e.learn(&Candidate::new(
            "機会が",
            "きかいが",
            0,
            CandidateSource::Conversion,
        ));
        assert_eq!(
            e.convert("きかいがとまる").candidates[0].surface,
            "機会が止まる"
        );
    }

    #[test]
    fn long_input_with_lexb_matches_sequential() {
        let parallel = Engine::new(
            build_lex_test_dict(true),
            EngineConfig {
                parallel_min_chars: 1,
                ..EngineConfig::default()
            },
        )
        .expect("engine");
        let sequential = Engine::new(
            build_lex_test_dict(true),
            EngineConfig {
                parallel_min_chars: usize::MAX,
                ..EngineConfig::default()
            },
        )
        .expect("engine");
        let reading = "あめがよくふる".repeat(4);
        let a = parallel.convert(&reading);
        let b = sequential.convert(&reading);
        assert_eq!(a, b);

        // Single-segment conversions go through the same Pass-2 stream.
        use ime_dict::lex::{LEX_TAG_NOUN, LEX_TAG_VERB, lex_pair_hash};
        use ime_dict::segmenter::BoundaryTable;

        let pos_names = vec![
            "BOS/EOS,*,*,*,*,*,*".to_string(),
            "名詞,一般,*,*,*,*,*".to_string(),
            "助詞,格助詞,一般,*,*,*,*".to_string(),
            "動詞,自立,*,*,五段・ラ行,基本形,*".to_string(),
        ];
        let entries = vec![
            entry("あめ", 1, 1, 1200, "雨"),
            entry("あめ", 1, 1, 1000, "飴"),
            entry("が", 2, 2, 500, "が"),
            entry("ふる", 3, 3, 1000, "降る"),
            entry("ふる", 3, 3, 1200, "振る"),
        ];
        let lex = vec![(lex_pair_hash(LEX_TAG_NOUN, "飴", LEX_TAG_VERB, "降"), 800)];
        // No boundaries at all: the whole reading is one bunsetsu.
        let n = pos_names.len();
        let boundaries = BoundaryTable {
            size: n,
            bits: vec![0u8; (n * n).div_ceil(8)],
        };
        let make = |parallel_min_chars| {
            Engine::new(
                build_engine_dict_with_boundaries(
                    entries.clone(),
                    Some(lex.clone()),
                    pos_names.clone(),
                    Some(boundaries.clone()),
                ),
                EngineConfig {
                    parallel_min_chars,
                    ..EngineConfig::default()
                },
            )
            .expect("engine")
        };
        let single_parallel = make(1);
        let single_sequential = make(usize::MAX);
        let single = single_parallel.convert("あめがふる");
        assert_eq!(single.segments.len(), 1);
        assert_eq!(single.candidates[0].surface, "雨が降る");
        assert_eq!(single, single_sequential.convert("あめがふる"));
    }

    fn build_symbol_test_dict(
        entries: Vec<ime_dict::RawEntry>,
        symbols: Vec<(&str, &str, SymbolKind)>,
    ) -> Dictionary {
        use ime_dict::RawSymbolEntry;

        let pos_names = vec![
            "BOS/EOS,*,*,*,*,*,*".to_string(),
            "名詞,一般,*,*,*,*,*".to_string(),
        ];
        let mut b = ime_dict::DictionaryBuilder::new();
        b.add_entries(entries);
        let n = pos_names.len();
        b.set_connection(ime_dict::ConnectionMatrix {
            size: n,
            costs: vec![0; n * n],
        });
        b.set_pos_names(pos_names);
        b.add_symbols(
            symbols
                .into_iter()
                .map(|(reading, surface, kind)| RawSymbolEntry {
                    reading: reading.to_string(),
                    surface: surface.to_string(),
                    kind,
                })
                .collect(),
        );
        Dictionary::from_bytes(b.build().expect("build symbol test dict"))
            .expect("load symbol test dict")
    }

    fn symbol_engine() -> Engine {
        let entries = vec![entry("えがお", 1, 1, 1000, "笑顔")];
        let symbols = vec![
            ("えがお", "😀", SymbolKind::Emoji),
            ("えがお", "→", SymbolKind::Symbol),
            ("えがお", "(^^)", SymbolKind::Emoticon),
        ];
        Engine::new(
            build_symbol_test_dict(entries, symbols),
            EngineConfig::default(),
        )
        .expect("engine")
    }

    #[test]
    fn symbol_candidates_follow_conversion_candidates() {
        let e = symbol_engine();
        assert!(e.emoji_candidates_enabled());
        let conv = e.convert("えがお");

        // Sentence candidates never receive symbols.
        assert_eq!(conv.candidates[0].surface, "笑顔");
        for surface in ["😀", "→", "(^^)"] {
            assert!(
                !conv.candidates.iter().any(|c| c.surface == surface),
                "unexpected sentence candidate {surface}: {:?}",
                surfaces(&conv.candidates)
            );
        }

        let seg = &conv.segments[0].candidates;
        assert_eq!(
            seg[0].surface,
            "笑顔",
            "best candidate changed: {:?}",
            surfaces(seg)
        );
        let last_conversion = seg
            .iter()
            .rposition(|c| {
                !matches!(
                    c.source,
                    CandidateSource::Emoji | CandidateSource::Symbol | CandidateSource::Emoticon
                )
            })
            .expect("conversion candidate");
        for (surface, source) in [
            ("😀", CandidateSource::Emoji),
            ("→", CandidateSource::Symbol),
            ("(^^)", CandidateSource::Emoticon),
        ] {
            let pos = seg
                .iter()
                .position(|c| c.surface == surface)
                .unwrap_or_else(|| panic!("missing {surface}: {:?}", surfaces(seg)));
            assert_eq!(seg[pos].source, source, "{surface}");
            assert_eq!(seg[pos].reading, "えがお");
            assert!(pos > last_conversion, "{surface} before normal candidates");
        }
    }

    #[test]
    fn emoji_candidates_can_be_toggled_without_rebuilding() {
        let e = symbol_engine();
        e.set_emoji_candidates_enabled(false);
        assert!(!e.emoji_candidates_enabled());
        let off = e.convert("えがお");
        assert!(
            !off.segments[0].candidates.iter().any(|c| matches!(
                c.source,
                CandidateSource::Emoji | CandidateSource::Symbol | CandidateSource::Emoticon
            )),
            "{:?}",
            surfaces(&off.segments[0].candidates)
        );

        e.set_emoji_candidates_enabled(true);
        assert!(e.emoji_candidates_enabled());
        let on = e.convert("えがお");
        assert!(
            on.segments[0]
                .candidates
                .iter()
                .any(|c| c.source == CandidateSource::Emoji),
            "{:?}",
            surfaces(&on.segments[0].candidates)
        );
    }

    #[test]
    fn duplicate_symbol_surfaces_are_not_appended_twice() {
        let entries = vec![entry("やじるし", 1, 1, 1000, "→")];
        let symbols = vec![
            ("やじるし", "→", SymbolKind::Symbol),
            ("やじるし", "⇒", SymbolKind::Symbol),
        ];
        let e = Engine::new(
            build_symbol_test_dict(entries, symbols),
            EngineConfig::default(),
        )
        .expect("engine");
        let conv = e.convert("やじるし");
        let seg = &conv.segments[0].candidates;
        let arrows: Vec<&Candidate> = seg.iter().filter(|c| c.surface == "→").collect();
        assert_eq!(arrows.len(), 1, "{:?}", surfaces(seg));
        assert_eq!(arrows[0].source, CandidateSource::Conversion);
        // The symbol table itself is active: the non-duplicate entry is appended.
        assert!(
            seg.iter()
                .any(|c| c.surface == "⇒" && c.source == CandidateSource::Symbol),
            "{:?}",
            surfaces(seg)
        );
    }

    #[test]
    fn learned_emoji_is_promoted_and_keeps_its_source() {
        let e = symbol_engine();
        let emoji = e.convert("えがお").segments[0]
            .candidates
            .iter()
            .find(|c| c.surface == "😀")
            .expect("😀")
            .clone();
        e.learn(&emoji);

        let again = e.convert("えがお");
        assert_eq!(again.candidates[0].surface, "😀");
        let top = &again.segments[0].candidates[0];
        assert_eq!(top.surface, "😀");
        assert_eq!(top.source, CandidateSource::Emoji);
    }

    fn user_entry(reading: &str, word: &str, pos: UserPos) -> UserDictEntry {
        UserDictEntry {
            reading: reading.to_string(),
            word: word.to_string(),
            pos,
        }
    }

    fn user_dictionary(entries: Vec<UserDictEntry>) -> UserDictionary {
        UserDictionary {
            entries,
            ..UserDictionary::default()
        }
    }

    fn engine_with_user_dict(entries: Vec<UserDictEntry>, parallel_min_chars: usize) -> Engine {
        let config = EngineConfig {
            today: NaiveDate::from_ymd_opt(2026, 12, 11),
            parallel_min_chars,
            ..EngineConfig::default()
        };
        let engine = Engine::new(subset_dictionary(), config).expect("engine");
        engine.set_user_dictionary(user_dictionary(entries));
        engine
    }

    #[test]
    fn user_dictionary_normal_pos_wins_single_sentence_and_parallel() {
        let cases = [
            (UserPos::Noun, "鏡"),
            (UserPos::PersonalName, "山田"),
            (UserPos::PlaceName, "東都"),
            (UserPos::ProperNoun, "日本橋"),
        ];
        let long = "きょうはいいてんきですね".repeat(2);
        assert!(long.chars().count() >= 24, "{long:?}");

        for (pos, word) in cases {
            let entries = vec![user_entry("きょう", word, pos)];
            let sequential = engine_with_user_dict(entries.clone(), usize::MAX);
            let parallel = engine_with_user_dict(entries, 24);

            for engine in [&sequential, &parallel] {
                assert_eq!(
                    engine.convert("きょう").candidates[0].surface,
                    word,
                    "{pos:?}"
                );
                assert!(
                    engine.convert("きょうはいいてんきです").candidates[0]
                        .surface
                        .starts_with(word),
                    "{pos:?}"
                );
                let long_surface = &engine.convert(&long).candidates[0].surface;
                assert!(long_surface.starts_with(word), "{pos:?}");
                assert_eq!(
                    long_surface.matches(word).count(),
                    2,
                    "{pos:?}: {long_surface}"
                );
            }
        }
    }

    #[test]
    fn user_dictionary_abbreviation_only_matches_the_whole_reading() {
        let e = engine_with_user_dict(
            vec![
                user_entry("めあど", "mail@example.com", UserPos::Abbreviation),
                user_entry("い", "info@example.com", UserPos::Abbreviation),
            ],
            usize::MAX,
        );
        assert_eq!(
            e.convert("めあど").candidates[0].surface,
            "mail@example.com"
        );
        assert_eq!(e.convert("い").candidates[0].surface, "info@example.com");

        let conv = e.convert("いいてんきです");
        assert_eq!(conv.candidates[0].surface, "いい天気です");
        assert!(!surfaces(&conv.candidates).contains(&"info@example.com"));
        assert!(!surfaces(&conv.segments[0].candidates).contains(&"info@example.com"));
    }

    #[test]
    fn user_dictionary_predictions_rank_between_history_and_dictionary() {
        let e = engine_with_user_dict(
            vec![
                user_entry("てんき", "天気予報", UserPos::Noun),
                user_entry("てんき", "tenki@example.com", UserPos::Abbreviation),
            ],
            usize::MAX,
        );
        e.learn(&Candidate::new(
            "転機",
            "てんき",
            0,
            CandidateSource::Conversion,
        ));
        let cands = e.predict("てん", 10);
        let s = surfaces(&cands);
        let history = s
            .iter()
            .position(|surface| *surface == "転機")
            .expect("history candidate");
        let noun = s
            .iter()
            .position(|surface| *surface == "天気予報")
            .expect("noun candidate");
        let abbreviation = s
            .iter()
            .position(|surface| *surface == "tenki@example.com")
            .expect("abbreviation candidate");
        let dictionary = s
            .iter()
            .position(|surface| *surface == "天気")
            .expect("dictionary candidate");
        assert!(history < noun, "{s:?}");
        assert!(history < abbreviation, "{s:?}");
        assert!(noun < dictionary, "{s:?}");
        assert!(abbreviation < dictionary, "{s:?}");
    }

    #[test]
    fn set_user_dictionary_updates_conversion_immediately() {
        let e = engine();
        assert!(e.user_dictionary_warning().is_none());
        assert_eq!(e.convert("きょう").candidates[0].surface, "今日");

        e.set_user_dictionary(user_dictionary(vec![user_entry(
            "きょう",
            "鏡",
            UserPos::Noun,
        )]));
        assert_eq!(e.convert("きょう").candidates[0].surface, "鏡");

        e.set_user_dictionary(UserDictionary::default());
        assert_eq!(e.convert("きょう").candidates[0].surface, "今日");
        assert!(
            e.convert("きょう")
                .candidates
                .iter()
                .all(|c| c.surface != "鏡")
        );
    }

    /// The original all-collect + stable-sort + dedup implementation, used as
    /// the reference for the bounded Top-K `Engine::predict`.
    fn predict_reference(e: &Engine, prefix: &str, limit: usize) -> Vec<Candidate> {
        if prefix.is_empty() || limit == 0 {
            return Vec::new();
        }
        let mut results: Vec<Candidate> = {
            let history = e.history.read().unwrap_or_else(PoisonError::into_inner);
            history
                .starting_with(prefix)
                .into_iter()
                .map(|(reading, surface, _)| {
                    Candidate::new(surface, reading, 0, CandidateSource::History)
                })
                .collect()
        };

        let prefix_chars = prefix.chars().count();
        let mut dict_cands = Vec::new();
        let mut surface = String::new();
        for (reading, m) in e.dict.predictive_search(prefix, 1000) {
            if reading.chars().count() <= prefix_chars {
                continue;
            }
            let extra = (reading.chars().count() - prefix_chars - 1) as i32;
            e.dict.for_each_group_entry(m.first, |entry| {
                if !e.predict_ok(entry.lid) {
                    return;
                }
                surface.clear();
                e.dict
                    .push_entry_surface(&reading, entry.tail, &mut surface);
                dict_cands.push(Candidate::new(
                    surface.as_str(),
                    reading.as_str(),
                    entry.cost as i32 + PREDICT_EXTRA_CHAR_COST * extra,
                    CandidateSource::Conversion,
                ));
            });
        }
        if let Some(ud) = e.active_user_dict() {
            ud.for_each_completion(prefix, |reading, entry| {
                let extra = (reading.chars().count() - prefix_chars - 1) as i32;
                dict_cands.push(Candidate::new(
                    entry.word.as_str(),
                    reading,
                    entry.cost + PREDICT_EXTRA_CHAR_COST * extra,
                    CandidateSource::Conversion,
                ));
            });
        }
        dict_cands.sort_by_key(|c| c.cost);

        results.extend(dict_cands);
        let mut seen = std::collections::HashSet::with_capacity(results.len());
        results.retain(|c| seen.insert(c.surface.clone()));
        results.truncate(limit);
        results
    }

    fn predict_scenario_engine() -> Engine {
        let pos_names = vec![
            "BOS/EOS,*,*,*,*,*,*".to_string(),
            "名詞,一般,*,*,*,*,*".to_string(),
        ];
        let entries = vec![
            // The exact reading is not a completion.
            entry("あ", 1, 1, 1, "亜"),
            // Same-cost tie inside one reading group (builder order is by surface).
            entry("あい", 1, 1, 5000, "愛"),
            entry("あい", 1, 1, 5000, "藍"),
            // Longer readings for the 2- and 3-char prefixes.
            entry("あいう", 1, 1, 1000, "愛宇"),
            entry("あいえ", 1, 1, 1000, "愛絵"),
            entry("あいか", 1, 1, 100, "藍花"),
            entry("あいこ", 1, 1, 100, "愛子"),
            entry("あお", 1, 1, 300, "青"),
            entry("あき", 1, 1, 100, "秋"),
            // Same surface as the earlier "あい" entry, but cheaper.
            entry("あめ", 1, 1, 100, "愛"),
            entry("あめ", 1, 1, 100, "雨"),
            entry("あいうえ", 1, 1, 100, "愛上"),
            entry("あいうお", 1, 1, 100, "愛魚"),
            entry("あいうか", 1, 1, 50, "愛宇花"),
            // A 5-char reading pays the extra-character cost.
            entry("あいうえお", 1, 1, 10, "愛上魚"),
        ];
        Engine::new(
            build_engine_dict(entries, None, pos_names),
            EngineConfig::default(),
        )
        .expect("predict scenario engine")
    }

    #[test]
    fn predict_matches_reference_for_prefixes_limits_and_sources() {
        let e = predict_scenario_engine();
        // Two readings of the same surface exercise history dedup; the newer
        // one must win.
        e.learn(&Candidate::new(
            "愛",
            "あい",
            0,
            CandidateSource::Conversion,
        ));
        e.learn(&Candidate::new(
            "愛",
            "あめ",
            0,
            CandidateSource::Conversion,
        ));
        e.set_user_dictionary(user_dictionary(vec![
            // Cheaper duplicate of a dictionary surface.
            user_entry("あい", "藍", UserPos::Noun),
            user_entry("あお", "青空", UserPos::Noun),
            user_entry("あき", "秋風", UserPos::Noun),
            user_entry("あめ", "雨粒", UserPos::Noun),
        ]));

        for prefix in ["あ", "あい", "あいう"] {
            for limit in [1, 3, 5, 10] {
                let got = e.predict(prefix, limit);
                let want = predict_reference(&e, prefix, limit);
                assert_eq!(got, want, "prefix={prefix:?} limit={limit}");
                assert!(got.len() <= limit, "prefix={prefix:?} limit={limit}");
            }
        }

        // Newest history entry wins the surface dedup and short-circuits the
        // dictionary scan when it already fills the limit.
        let history_only = e.predict("あ", 1);
        assert_eq!(history_only.len(), 1);
        assert_eq!(history_only[0].surface, "愛");
        assert_eq!(history_only[0].reading, "あめ");
        assert_eq!(history_only[0].source, CandidateSource::History);

        // The user dictionary entry replaces the dearer same-surface entry.
        let completed = e.predict("あ", 10);
        let ran = completed
            .iter()
            .find(|c| c.surface == "藍")
            .expect("user dictionary completion");
        assert_eq!(ran.reading, "あい");
        assert_eq!(ran.cost, USER_DICT_COST);
        assert_eq!(ran.source, CandidateSource::Conversion);
    }

    #[test]
    fn predict_orders_ties_and_later_cheaper_duplicate_surface() {
        let pos_names = vec![
            "BOS/EOS,*,*,*,*,*,*".to_string(),
            "名詞,一般,*,*,*,*,*".to_string(),
        ];
        let entries = vec![
            // Same cost, same group: builder order is by surface.
            entry("あい", 1, 1, 100, "愛"),
            entry("あい", 1, 1, 100, "藍"),
            // Same cost, later readings keep their encounter order.
            entry("あお", 1, 1, 100, "青"),
            entry("あき", 1, 1, 100, "秋"),
            // The same surface appears later with a lower cost.
            entry("あめ", 1, 1, 50, "愛"),
        ];
        let e = Engine::new(
            build_engine_dict(entries, None, pos_names),
            EngineConfig::default(),
        )
        .expect("predict tie engine");

        let got = e.predict("あ", 10);
        let want = predict_reference(&e, "あ", 10);
        assert_eq!(got, want);
        assert_eq!(
            surfaces(&got),
            vec!["愛", "藍", "青", "秋"],
            "later cheaper 愛 must keep the first slot"
        );
        assert_eq!(got[0].reading, "あめ");
        assert_eq!(got[0].cost, 50);
        assert_eq!(got[1].reading, "あい");
    }

    #[test]
    fn concurrent_save_and_learn_keep_both_results() {
        let dir = unique_temp_dir("concurrent-save-learn");
        let path = dir.join("history.json");
        let config = EngineConfig {
            history_path: Some(path.clone()),
            ..EngineConfig::default()
        };
        let engine = Arc::new(Engine::new(subset_dictionary(), config.clone()).expect("engine"));
        // Letter-only indices: digit runs would look like secrets and be skipped.
        let index = |mut n: usize| {
            let mut code = String::with_capacity(3);
            for _ in 0..3 {
                code.push((b'a' + (n % 26) as u8) as char);
                n /= 26;
            }
            code
        };
        for i in 0..5_000 {
            let code = index(i);
            engine.learn(&Candidate::new(
                format!("京{code}"),
                format!("きょう{code}"),
                0,
                CandidateSource::Conversion,
            ));
        }
        engine.save_history().expect("initial save");

        let saver = Arc::clone(&engine);
        let save = std::thread::spawn(move || saver.save_history());
        // Let the save start copying the snapshot, then learn concurrently.
        std::thread::sleep(std::time::Duration::from_micros(500));
        let learned = Candidate::new("学習", "がくしゅう", 0, CandidateSource::Conversion);
        engine.learn(&learned);
        save.join().expect("save thread").expect("save");

        // The learn raced with the snapshot; it stays in memory and the next
        // save persists it without losing the 5,000 pre-existing entries.
        assert!(
            engine
                .history
                .read()
                .unwrap()
                .get("がくしゅう", "学習")
                .is_some()
        );
        engine.save_history().expect("second save");
        assert_eq!(
            UserHistory::load(&path).expect("load"),
            *engine.history.read().unwrap()
        );
        drop(engine);

        let reloaded = Engine::new(subset_dictionary(), config).expect("reload");
        let history = reloaded.history.read().unwrap();
        assert_eq!(history.len(), 5_001);
        assert!(history.get("がくしゅう", "学習").is_some());
        let last = index(4_999);
        assert!(
            history
                .get(&format!("きょう{last}"), &format!("京{last}"))
                .is_some()
        );
        drop(history);

        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn save_history_replaces_the_snapshot_and_reloads_every_entry() {
        let dir = unique_temp_dir("two-saves");
        let path = dir.join("history.json");
        let config = EngineConfig {
            history_path: Some(path.clone()),
            ..EngineConfig::default()
        };
        let engine = Engine::new(subset_dictionary(), config.clone()).expect("engine");
        for i in 0..50 {
            engine.learn(&Candidate::new(
                format!("語{i:02}"),
                format!("ご{i:02}"),
                0,
                CandidateSource::Conversion,
            ));
        }
        engine.save_history().expect("first save");
        let first = std::fs::read(&path).expect("first snapshot");
        assert!(first.starts_with(b"RMZCHIST"));

        engine.learn(&Candidate::new(
            "追加",
            "ついか",
            0,
            CandidateSource::Conversion,
        ));
        engine.learn_boundaries("きょうは", &[3, 1], &[2, 2]);
        engine.learn_next_word("今日", "は");
        engine.save_history().expect("second save");
        let second = std::fs::read(&path).expect("second snapshot");
        assert!(second.starts_with(b"RMZCHIST"));
        assert!(second.len() > first.len(), "the snapshot grew by one entry");
        assert_eq!(
            UserHistory::load(&path).expect("load"),
            *engine.history.read().unwrap()
        );

        let mut wal = path.as_os_str().to_owned();
        wal.push(".wal");
        assert!(!PathBuf::from(wal).exists(), "no WAL is written");
        drop(engine);

        let reloaded = Engine::new(subset_dictionary(), config).expect("reload");
        let history = reloaded.history.read().unwrap();
        assert_eq!(history.len(), 51);
        assert!(history.get("ついか", "追加").is_some());
        assert!(history.get("ご49", "語49").is_some());
        assert_eq!(
            history.get_boundary("きょうは").expect("boundary").lengths,
            vec![2, 2]
        );
        assert_eq!(history.next_words("今日").len(), 1);
        drop(history);

        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn history_reset_is_saved_and_keeps_the_reset_sequence() {
        let dir = unique_temp_dir("reset-wal");
        let path = dir.join("history.json");
        let config = EngineConfig {
            history_path: Some(path.clone()),
            ..EngineConfig::default()
        };
        let engine = Engine::new(subset_dictionary(), config.clone()).expect("engine");
        engine.learn(&Candidate::new(
            "京",
            "きょう",
            0,
            CandidateSource::Conversion,
        ));
        engine.save_history().expect("save");

        assert!(engine.apply_history_reset(7).expect("reset"));
        assert!(engine.history.read().unwrap().is_empty());
        drop(engine);

        let reloaded = Engine::new(subset_dictionary(), config).expect("reload");
        let history = reloaded.history.read().unwrap();
        assert!(history.is_empty());
        assert_eq!(history.reset_seq(), 7);
        drop(history);
        assert!(!reloaded.apply_history_reset(7).expect("replayed reset"));

        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn warm_up_and_prefault_dictionary_do_not_change_conversion() {
        let engine = engine();
        let before = engine.convert("きょうは");
        engine.warm_up();
        engine.prefault_dictionary();
        let after = engine.convert("きょうは");
        assert_eq!(before, after);
        assert_eq!(
            engine.convert_best("きょうは"),
            after.candidates.first().cloned()
        );
    }
}
