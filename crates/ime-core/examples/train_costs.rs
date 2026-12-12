//! Trains discriminative word (and optional connection) cost deltas using
//! Exact Forced-Alignment Averaged Passive-Aggressive (PA-I) with an
//! orthography-drift guard for Tanaka/Tatoeba corpus training.
//!
//! cargo run --release -p ime-core --example train_costs -- <dict> <train.tsv> \
//!     --out-word word_deltas.tsv [--out-conn conn_deltas.tsv]
//!
//! Multiple weighted inputs may be given with repeated `--input` options:
//! `--input path`, `--input path:weight`, or `--input path:weight:max_lines`.

use std::collections::hash_map::Entry;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};

use ime_core::connector::{Connector, PARTICLE_OMISSION_BONUS};
use ime_core::lattice::LatticeOptions;
use ime_dict::{Dictionary, Kana2Cache};
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};

#[derive(Debug, Clone, PartialEq)]
struct InputSpec {
    path: String,
    weight: f32,
    max_lines: usize,
}

struct Options {
    dict: String,
    inputs: Vec<InputSpec>,
    out_word: String,
    out_conn: Option<String>,
    epochs: usize,
    step_cap: f64,
    conn_step_cap: f64,
    margin: f64,
    max_word_delta: f32,
    max_conn_delta: f64,
    min_updates: u32,
    min_abs_delta: f64,
    l2_decay: f32,
    top_print: usize,
    min_margin: i32,
    batch_size: usize,
    max_word_exports: usize,
    max_conn_exports: usize,
}

fn parse_weight(raw: &str) -> Result<f32, String> {
    let weight: f32 = raw
        .parse()
        .map_err(|_| format!("invalid input weight: {raw}"))?;
    if !weight.is_finite() || weight < 0.0 {
        return Err(format!("invalid input weight: {raw}"));
    }
    Ok(weight)
}

fn parse_input_spec(spec: &str) -> Result<InputSpec, String> {
    let parts: Vec<&str> = spec.split(':').collect();
    let (path, weight, max_lines) = match parts.as_slice() {
        [path] => (*path, 1.0f32, 0usize),
        [path, weight] => (*path, parse_weight(weight)?, 0usize),
        [path, weight, max_lines] => (
            *path,
            parse_weight(weight)?,
            max_lines
                .parse()
                .map_err(|_| format!("invalid input max_lines: {max_lines}"))?,
        ),
        _ => return Err(format!("invalid --input spec: {spec}")),
    };
    if path.is_empty() {
        return Err(format!("invalid --input spec (empty path): {spec}"));
    }
    Ok(InputSpec {
        path: path.to_string(),
        weight,
        max_lines,
    })
}

fn parse_margin(field: Option<&str>) -> Result<Option<i32>, String> {
    match field {
        None => Ok(None),
        Some(raw) => raw
            .trim()
            .parse::<i32>()
            .map(Some)
            .map_err(|_| format!("invalid margin: {raw}")),
    }
}

fn parse_args() -> Result<Options, Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut positional = Vec::new();
    let mut input_specs = Vec::new();
    let mut out_word = None;
    let mut out_conn = None;
    let mut epochs = 4usize;
    let mut step_cap = 80.0f64;
    let mut conn_step_cap = 20.0f64;
    let mut margin = 300.0f64;
    let mut max_word_delta = 1500.0f32;
    let mut max_conn_delta = 400.0f64;
    let mut min_updates = 3u32;
    let mut min_abs_delta = 50.0f64;
    let mut l2_decay = 0.95f32;
    let mut top_print = 40usize;
    let mut min_margin = 0i32;
    let mut batch_size = 512usize;
    let mut max_word_exports = 0usize;
    let mut max_conn_exports = 0usize;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out-word" => out_word = Some(args.next().ok_or("--out-word requires a path")?),
            "--out-conn" => out_conn = Some(args.next().ok_or("--out-conn requires a path")?),
            "--input" => {
                let spec = args.next().ok_or("--input requires a spec")?;
                input_specs.push(parse_input_spec(&spec)?);
            }
            "--epochs" => epochs = args.next().ok_or("--epochs requires a value")?.parse()?,
            "--step-cap" => step_cap = args.next().ok_or("--step-cap requires a value")?.parse()?,
            "--conn-step-cap" => {
                conn_step_cap = args
                    .next()
                    .ok_or("--conn-step-cap requires a value")?
                    .parse()?
            }
            "--margin" => margin = args.next().ok_or("--margin requires a value")?.parse()?,
            "--max-word-delta" => {
                max_word_delta = args
                    .next()
                    .ok_or("--max-word-delta requires a value")?
                    .parse()?
            }
            "--max-conn-delta" => {
                max_conn_delta = args
                    .next()
                    .ok_or("--max-conn-delta requires a value")?
                    .parse()?
            }
            "--min-updates" => {
                min_updates = args
                    .next()
                    .ok_or("--min-updates requires a value")?
                    .parse()?
            }
            "--min-abs-delta" => {
                min_abs_delta = args
                    .next()
                    .ok_or("--min-abs-delta requires a value")?
                    .parse()?
            }
            "--l2-decay" => l2_decay = args.next().ok_or("--l2-decay requires a value")?.parse()?,
            "--top-print" => {
                top_print = args.next().ok_or("--top-print requires a value")?.parse()?
            }
            "--min-margin" => {
                min_margin = args
                    .next()
                    .ok_or("--min-margin requires a value")?
                    .parse()?
            }
            "--batch-size" => {
                batch_size = args
                    .next()
                    .ok_or("--batch-size requires a value")?
                    .parse()?
            }
            "--max-word-exports" => {
                max_word_exports = args
                    .next()
                    .ok_or("--max-word-exports requires a value")?
                    .parse()?
            }
            "--max-conn-exports" => {
                max_conn_exports = args
                    .next()
                    .ok_or("--max-conn-exports requires a value")?
                    .parse()?
            }
            s if s.starts_with("--") => return Err(format!("unknown option: {s}").into()),
            _ => positional.push(arg),
        }
    }

    let dict = positional
        .first()
        .ok_or(
            "usage: train_costs <dict> [<train.tsv>] --out-word <path> [--input <spec>]... \
             [--out-conn <path>] [--epochs 4] [--step-cap 80] [--conn-step-cap 20] \
             [--margin 300] [--max-word-delta 1500] [--max-conn-delta 400] \
             [--min-updates 3] [--min-abs-delta 50] [--l2-decay 0.95] [--top-print 40] \
             [--min-margin 0] [--batch-size 512] [--max-word-exports 0] \
             [--max-conn-exports 0]",
        )?
        .clone();
    if positional.len() > 2 {
        return Err(
            "usage: train_costs <dict> [<train.tsv>] ... (too many positional arguments)".into(),
        );
    }
    let mut inputs = Vec::new();
    if positional.len() == 2 {
        inputs.push(InputSpec {
            path: positional[1].clone(),
            weight: 1.0,
            max_lines: 0,
        });
    }
    inputs.extend(input_specs);
    if inputs.is_empty() {
        return Err(
            "at least one training input is required (positional <train.tsv> or --input)".into(),
        );
    }
    let out_word = out_word.ok_or("--out-word is required")?;

    Ok(Options {
        dict,
        inputs,
        out_word,
        out_conn,
        epochs,
        step_cap,
        conn_step_cap,
        margin,
        max_word_delta,
        max_conn_delta,
        min_updates,
        min_abs_delta,
        l2_decay,
        top_print,
        min_margin,
        batch_size,
        max_word_exports,
        max_conn_exports,
    })
}

#[derive(Clone, Copy)]
struct SentenceRef {
    read_off: u64,
    read_len: u16,
    surf_off: u64,
    surf_len: u16,
    weight: f32,
}

#[derive(Default)]
struct LoadStats {
    data_lines: usize,
    kept: usize,
    hiragana_only_skipped: usize,
    too_long_skipped: usize,
    margin_skipped: usize,
    malformed_skipped: usize,
    empty_skipped: usize,
}

#[derive(Clone, Copy)]
struct TrainNode {
    begin: usize,
    end: usize,
    lid: u16,
    rid: u16,
    entry_idx: u32,
    surf_off: u32,
    surf_len: u16,
    cost: f64,
}

#[inline]
fn node_surface<'a>(node: &TrainNode, surf_blob: &'a str) -> &'a str {
    let start = node.surf_off as usize;
    &surf_blob[start..start + node.surf_len as usize]
}

#[derive(Clone, Copy, Default)]
struct FreeState {
    prev_pos: usize,
    prev_rid: u16,
    node_pos: usize,
    node_idx: usize,
}

#[derive(Clone, Copy, Default)]
struct ForcedState {
    cost: f64,
    prev_pos: usize,
    prev_gold_byte: usize,
    prev_rid: u16,
    node_pos: usize,
    node_idx: usize,
}

#[derive(Default, Clone, Copy)]
struct ConnState {
    delta: f64,
    sum: f64,
    last: u64,
    updates: u32,
}

struct MetaEntry {
    idx: u32,
    reading: String,
    lid: u16,
    rid: u16,
    surface: String,
}

enum BatchOutcome {
    Oov,
    Correct {
        ortho_spans_skipped: u32,
    },
    Update {
        gold_only: Vec<u32>,
        pred_only: Vec<u32>,
        gold_conn_only: Vec<(u16, u16)>,
        pred_conn_only: Vec<(u16, u16)>,
        tau: f64,
        tau_c: f64,
        meta_entries: Vec<MetaEntry>,
        ortho_spans_skipped: u32,
    },
}

type EntryMetaMap = FxHashMap<u32, (String, u16, u16, String)>;

struct TrainContext<'a> {
    dict: &'a Dictionary,
    connector: &'a Connector,
    lattice_opts: &'a LatticeOptions,
    key_entry_offsets: &'a [u32],
    w_delta: &'a [f32],
    c_map: Option<&'a FxHashMap<(u16, u16), ConnState>>,
    entry_meta: &'a EntryMetaMap,
    text_blob: &'a [u8],
    is_person_name: &'a [bool],
    is_functional_pos_id: &'a [bool],
    major_pos_id: &'a [u8],
    use_conn: bool,
    margin: f64,
    step_cap: f64,
    conn_step_cap: f64,
}

impl TrainContext<'_> {
    #[inline]
    fn is_person_node(&self, node: &TrainNode) -> bool {
        self.is_person_name
            .get(node.lid as usize)
            .copied()
            .unwrap_or(false)
            || self
                .is_person_name
                .get(node.rid as usize)
                .copied()
                .unwrap_or(false)
    }
}

fn is_pure_hiragana(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| ('\u{3041}'..='\u{3096}').contains(&c) || matches!(c, 'ー' | 'ゝ' | 'ゞ'))
}

fn has_kanji(s: &str) -> bool {
    s.chars().any(|c| {
        ('\u{4E00}'..='\u{9FFF}').contains(&c)
            || ('\u{3400}'..='\u{4DBF}').contains(&c)
            || ('\u{F900}'..='\u{FAFF}').contains(&c)
            || c == '々'
    })
}

fn has_katakana(s: &str) -> bool {
    s.chars().any(|c| {
        ('\u{30A1}'..='\u{30F6}').contains(&c) || matches!(c, 'ヴ' | 'ヵ' | 'ヶ' | 'ヽ' | 'ヾ')
    })
}

fn is_tanaka_kanji_mixed(pred_str: &str, gold_str: &str) -> bool {
    if matches!(pred_str, "かけ" | "おろ") {
        return true;
    }
    if gold_str == "友達" && pred_str == "友だち" {
        return true;
    }
    if gold_str == "独り" && matches!(pred_str, "ひとり" | "一人") {
        return true;
    }
    if gold_str == "我々" && pred_str == "われわれ" {
        return true;
    }
    matches!(
        gold_str,
        "私達"
            | "彼等"
            | "俺達"
            | "僕達"
            | "君達"
            | "子供達"
            | "出来ない"
            | "出来"
            | "下さい"
            | "下さ"
            | "掛け"
            | "掛か"
            | "下ろ"
            | "下り"
            | "捜し"
            | "捜す"
            | "為"
            | "迄"
            | "筈"
            | "訳"
            | "程"
            | "位"
            | "居る"
            | "居た"
            | "居て"
            | "有る"
            | "無い"
            | "良い"
            | "欲しい"
            | "呉れる"
            | "貰う"
            | "仕舞う"
            | "有難う"
            | "沢山"
            | "迚も"
            | "既に"
            | "様々"
            | "於い"
            | "於け"
            | "及び"
            | "並びに"
            | "所謂"
            | "尚"
            | "但し"
            | "即ち"
            | "或いは"
            | "且つ"
            | "殆ど"
            | "全て"
            | "頂く"
            | "頂き"
            | "後で"
            | "分かる"
            | "分かり"
    )
}

fn is_tanaka_kanji_functional(s: &str) -> bool {
    matches!(
        s,
        "下さい"
            | "私達"
            | "貴方"
            | "彼等"
            | "何処"
            | "何時"
            | "何故"
            | "其れ"
            | "此れ"
            | "彼れ"
            | "為"
            | "事"
            | "時"
            | "物"
            | "所"
            | "訳"
            | "筈"
            | "程"
            | "迄"
            | "位"
            | "丈"
            | "出来る"
            | "出来"
            | "居る"
            | "居"
            | "有る"
            | "成る"
            | "無い"
            | "良い"
            | "欲しい"
            | "呉れる"
            | "貰う"
            | "上げる"
            | "仕舞う"
            | "置く"
            | "有難う"
            | "沢山"
            | "迚も"
            | "既に"
            | "様々"
            | "如何"
    )
}

fn is_functional_pos(dict: &Dictionary, lid: u16) -> bool {
    if dict.pos_class(lid).is_functional() {
        return true;
    }
    let name = dict.pos_name(lid);
    name.contains("非自立")
        || name.contains("副詞")
        || name.contains("代名詞")
        || name.contains("接続詞")
        || name.contains("感動詞")
}

fn xorshift64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

#[inline]
fn ref_str(text_blob: &[u8], off: u64, len: u16) -> &str {
    let start = off as usize;
    std::str::from_utf8(&text_blob[start..start + len as usize])
        .expect("corpus text is valid UTF-8")
}

type Corpus = (Vec<u8>, Vec<SentenceRef>, LoadStats);

fn load_corpus(
    inputs: &[InputSpec],
    min_margin: i32,
) -> Result<Corpus, Box<dyn std::error::Error>> {
    let mut text_blob: Vec<u8> = Vec::new();
    let mut pairs: Vec<SentenceRef> = Vec::new();
    let mut stats = LoadStats::default();
    for input in inputs {
        let file = File::open(&input.path)?;
        let mut reader = BufReader::new(file);
        let mut line = String::new();
        let mut data_lines = 0usize;
        loop {
            line.clear();
            if reader.read_line(&mut line)? == 0 {
                break;
            }
            let raw = line.trim_end_matches(['\r', '\n']);
            if raw.trim().is_empty() || raw.starts_with('#') {
                continue;
            }
            if input.max_lines > 0 && data_lines >= input.max_lines {
                break;
            }
            data_lines += 1;
            stats.data_lines += 1;
            let mut columns = raw.split('\t');
            let Some(reading_raw) = columns.next() else {
                stats.malformed_skipped += 1;
                continue;
            };
            let Some(surface_raw) = columns.next() else {
                stats.malformed_skipped += 1;
                continue;
            };
            let reading = reading_raw.trim();
            let surface = surface_raw.trim();
            if reading.is_empty() || surface.is_empty() {
                stats.empty_skipped += 1;
                continue;
            }
            let margin = match parse_margin(columns.next()) {
                Ok(margin) => margin,
                Err(_) => {
                    stats.malformed_skipped += 1;
                    continue;
                }
            };
            if !margin.is_none_or(|margin| margin >= min_margin) {
                stats.margin_skipped += 1;
                continue;
            }
            if reading.len() > u16::MAX as usize || surface.len() > u16::MAX as usize {
                stats.too_long_skipped += 1;
                continue;
            }
            if !has_kanji(surface) {
                stats.hiragana_only_skipped += 1;
                continue;
            }
            let read_off = text_blob.len() as u64;
            text_blob.extend_from_slice(reading.as_bytes());
            let surf_off = text_blob.len() as u64;
            text_blob.extend_from_slice(surface.as_bytes());
            pairs.push(SentenceRef {
                read_off,
                read_len: reading.len() as u16,
                surf_off,
                surf_len: surface.len() as u16,
                weight: input.weight,
            });
            stats.kept += 1;
        }
    }
    Ok((text_blob, pairs, stats))
}

#[inline]
fn transition_cost(
    dict: &Dictionary,
    connector: &Connector,
    c_map: Option<&FxHashMap<(u16, u16), ConnState>>,
    rid: u16,
    lid: u16,
) -> f64 {
    let base = f64::from(connector.cost(dict, rid, lid));
    let delta = c_map
        .and_then(|m| m.get(&(rid, lid)))
        .map_or(0.0, |s| s.delta);
    base + delta
}

struct FreeDp {
    pos_gen: u32,
    stamp: Vec<u32>,
    cost: Vec<f64>,
    state: Vec<FreeState>,
    active_rids: Vec<u16>,
}

impl FreeDp {
    fn new(state_count: usize) -> Self {
        Self {
            pos_gen: 0,
            stamp: vec![0; state_count],
            cost: vec![0.0; state_count],
            state: vec![FreeState::default(); state_count],
            active_rids: Vec::new(),
        }
    }

    #[inline]
    fn reset(&mut self, generation: u32) {
        if self.pos_gen != generation {
            self.pos_gen = generation;
            self.active_rids.clear();
        }
    }
}

struct ViterbiScratch {
    state_count: usize,
    free_dp: Vec<FreeDp>,
    free_gen: u32,
    rep_map: FxHashMap<(usize, u16, u16), usize>,
    rep_nodes: Vec<usize>,
    forced_dp: Vec<FxHashMap<(usize, u16), ForcedState>>,
    forced_prev: Vec<((usize, u16), ForcedState)>,
}

impl ViterbiScratch {
    fn new(state_count: usize) -> Self {
        let state_count = state_count.max(1);
        Self {
            state_count,
            free_dp: Vec::new(),
            free_gen: 0,
            rep_map: FxHashMap::default(),
            rep_nodes: Vec::new(),
            forced_dp: Vec::new(),
            forced_prev: Vec::new(),
        }
    }

    fn begin_free(&mut self) {
        self.free_gen = self.free_gen.wrapping_add(1);
        if self.free_gen == 0 {
            for dp in &mut self.free_dp {
                dp.pos_gen = 0;
                dp.stamp.fill(0);
            }
            self.free_gen = 1;
        }
    }

    fn ensure_free(&mut self, len: usize) {
        let state_count = self.state_count;
        if self.free_dp.len() < len {
            self.free_dp.resize_with(len, || FreeDp::new(state_count));
        }
    }

    fn ensure_forced(&mut self, len: usize) {
        if self.forced_dp.len() < len {
            self.forced_dp.resize_with(len, FxHashMap::default);
        }
    }
}

struct TrainScratch {
    kana2: Kana2Cache,
    kana2_ready: bool,
    surf_blob: String,
    nodes_at: Vec<Vec<TrainNode>>,
    chars: Vec<char>,
    offsets: Vec<usize>,
    viterbi: ViterbiScratch,
    pred_path: Vec<TrainNode>,
    gold_path: Vec<TrainNode>,
    pred_buf: String,
    gold_buf: String,
    gold_set: FxHashSet<u32>,
    pred_set: FxHashSet<u32>,
    gold_conn: FxHashSet<(u16, u16)>,
    pred_conn: FxHashSet<(u16, u16)>,
    entry_nodes: FxHashMap<u32, TrainNode>,
}

impl TrainScratch {
    fn new(pos_count: usize) -> Self {
        Self {
            kana2: Kana2Cache::default(),
            kana2_ready: false,
            surf_blob: String::new(),
            nodes_at: Vec::new(),
            chars: Vec::new(),
            offsets: Vec::new(),
            viterbi: ViterbiScratch::new(pos_count),
            pred_path: Vec::new(),
            gold_path: Vec::new(),
            pred_buf: String::new(),
            gold_buf: String::new(),
            gold_set: FxHashSet::default(),
            pred_set: FxHashSet::default(),
            gold_conn: FxHashSet::default(),
            pred_conn: FxHashSet::default(),
            entry_nodes: FxHashMap::default(),
        }
    }
}

fn build_lattice(ctx: &TrainContext<'_>, reading: &str, scratch: &mut TrainScratch) {
    let TrainScratch {
        kana2,
        kana2_ready,
        surf_blob,
        nodes_at,
        chars,
        offsets,
        ..
    } = scratch;
    if !*kana2_ready {
        kana2.prepare(1);
        *kana2_ready = true;
    }
    chars.clear();
    offsets.clear();
    for (byte_idx, ch) in reading.char_indices() {
        offsets.push(byte_idx);
        chars.push(ch);
    }
    offsets.push(reading.len());
    let char_len = chars.len();
    if nodes_at.len() < char_len {
        nodes_at.resize_with(char_len, Vec::new);
    }
    for nodes in &mut nodes_at[..char_len] {
        nodes.clear();
    }
    surf_blob.clear();

    let dict = ctx.dict;
    let lattice_opts = ctx.lattice_opts;
    for begin in 0..char_len {
        let rest = &reading[offsets[begin]..];
        let mut covered_one = false;
        let mut cur_end = begin;
        dict.for_each_prefix_group_cached(rest, kana2, |byte_len, key_id| {
            let target_byte = offsets[begin] + byte_len;
            while offsets[cur_end] < target_byte {
                cur_end += 1;
            }
            let end = cur_end;
            let key = &rest[..byte_len];
            if end == begin + 1 {
                covered_one = true;
            }
            let base = ctx.key_entry_offsets[key_id as usize];
            let mut off = 0u32;
            dict.for_each_group_entry(key_id, |meta| {
                let global_idx = base + off;
                off += 1;
                let mut wcost = i32::from(meta.cost);
                if meta.lid == lattice_opts.number_id
                    && dict.entry_surface_has_ascii_digit(key, meta.tail)
                {
                    wcost += lattice_opts.arabic_entry_penalty;
                }
                if lattice_opts.boundary_penalties && dict.has_penalties() {
                    if begin == 0 {
                        wcost += dict.prefix_penalty(meta.lid);
                    }
                    if end == char_len {
                        wcost += dict.suffix_penalty(meta.rid);
                    }
                }
                let surf_off = surf_blob.len();
                dict.push_entry_surface(key, meta.tail, surf_blob);
                let surf_len = surf_blob.len() - surf_off;
                if surf_len <= u16::MAX as usize {
                    let idx = global_idx as usize;
                    debug_assert!(idx < ctx.w_delta.len());
                    nodes_at[begin].push(TrainNode {
                        begin,
                        end,
                        lid: meta.lid,
                        rid: meta.rid,
                        entry_idx: global_idx,
                        surf_off: surf_off as u32,
                        surf_len: surf_len as u16,
                        cost: f64::from(wcost) + f64::from(ctx.w_delta[idx]),
                    });
                } else {
                    surf_blob.truncate(surf_off);
                }
            });
        });
        if !covered_one {
            let mut wcost = lattice_opts.unknown_cost;
            if lattice_opts.boundary_penalties && dict.has_penalties() {
                if begin == 0 {
                    wcost += dict.prefix_penalty(lattice_opts.unknown_id);
                }
                if begin + 1 == char_len {
                    wcost += dict.suffix_penalty(lattice_opts.unknown_id);
                }
            }
            let surf_off = surf_blob.len();
            let ch = chars[begin];
            surf_blob.push(ch);
            nodes_at[begin].push(TrainNode {
                begin,
                end: begin + 1,
                lid: lattice_opts.unknown_id,
                rid: lattice_opts.unknown_id,
                entry_idx: u32::MAX,
                surf_off: surf_off as u32,
                surf_len: ch.len_utf8() as u16,
                cost: f64::from(wcost),
            });
        }
    }
}

fn free_viterbi(
    ctx: &TrainContext<'_>,
    nodes_at: &[Vec<TrainNode>],
    char_len: usize,
    viterbi: &mut ViterbiScratch,
    path: &mut Vec<TrainNode>,
) -> Option<f64> {
    viterbi.begin_free();
    viterbi.ensure_free(char_len + 1);
    let ViterbiScratch {
        free_dp,
        free_gen,
        rep_map,
        rep_nodes,
        ..
    } = viterbi;
    let generation = *free_gen;
    {
        let start = &mut free_dp[0];
        start.reset(generation);
        start.stamp[0] = generation;
        start.cost[0] = 0.0;
        start.state[0] = FreeState::default();
        start.active_rids.push(0);
    }

    for begin in 0..char_len {
        if free_dp[begin].active_rids.is_empty() {
            continue;
        }
        rep_map.clear();
        rep_nodes.clear();
        {
            let nodes = &nodes_at[begin];
            for (idx, node) in nodes.iter().enumerate() {
                match rep_map.entry((node.end, node.lid, node.rid)) {
                    Entry::Vacant(slot) => {
                        slot.insert(idx);
                    }
                    Entry::Occupied(mut slot) => {
                        let current = *slot.get();
                        if node.cost < nodes[current].cost {
                            slot.insert(idx);
                        }
                    }
                }
            }
            rep_nodes.extend(rep_map.values().copied());
            rep_nodes.sort_unstable();
        }
        for &node_idx in rep_nodes.iter() {
            let node = nodes_at[begin][node_idx];
            let mut best_cost = f64::INFINITY;
            let mut best_prev_rid = 0u16;
            {
                let (before, _) = free_dp.split_at_mut(begin + 1);
                let prev = &before[begin];
                for &prev_rid in &prev.active_rids {
                    let candidate = prev.cost[prev_rid as usize]
                        + transition_cost(ctx.dict, ctx.connector, ctx.c_map, prev_rid, node.lid)
                        + node.cost;
                    if candidate < best_cost {
                        best_cost = candidate;
                        best_prev_rid = prev_rid;
                    }
                }
            }
            if !best_cost.is_finite() {
                continue;
            }
            let (_, after) = free_dp.split_at_mut(node.end);
            let current = &mut after[0];
            current.reset(generation);
            let rid = node.rid as usize;
            let state = FreeState {
                prev_pos: begin,
                prev_rid: best_prev_rid,
                node_pos: begin,
                node_idx,
            };
            if current.stamp[rid] != generation {
                current.stamp[rid] = generation;
                current.cost[rid] = best_cost;
                current.state[rid] = state;
                current.active_rids.push(node.rid);
            } else if best_cost < current.cost[rid] {
                current.cost[rid] = best_cost;
                current.state[rid] = state;
            }
        }
    }

    let end = &free_dp[char_len];
    if end.active_rids.is_empty() {
        path.clear();
        return None;
    }
    let mut best: Option<(f64, u16)> = None;
    for &rid in &end.active_rids {
        let total =
            end.cost[rid as usize] + transition_cost(ctx.dict, ctx.connector, ctx.c_map, rid, 0);
        let replace = match best {
            None => true,
            Some((best_total, best_rid)) => total
                .total_cmp(&best_total)
                .then_with(|| rid.cmp(&best_rid))
                .is_lt(),
        };
        if replace {
            best = Some((total, rid));
        }
    }
    let (total, best_rid) = best?;

    path.clear();
    let mut pos = char_len;
    let mut rid = best_rid;
    while pos > 0 {
        let state = free_dp[pos].state[rid as usize];
        path.push(nodes_at[state.node_pos][state.node_idx]);
        pos = state.prev_pos;
        rid = state.prev_rid;
    }
    path.reverse();
    Some(total)
}

fn forced_viterbi(
    ctx: &TrainContext<'_>,
    nodes_at: &[Vec<TrainNode>],
    char_len: usize,
    gold_surface: &str,
    surf_blob: &str,
    viterbi: &mut ViterbiScratch,
    path: &mut Vec<TrainNode>,
) -> Option<f64> {
    viterbi.ensure_forced(char_len + 1);
    let ViterbiScratch {
        forced_dp,
        forced_prev,
        ..
    } = viterbi;
    for map in &mut forced_dp[..=char_len] {
        map.clear();
    }
    forced_dp[0].insert(
        (0, 0),
        ForcedState {
            cost: 0.0,
            prev_pos: 0,
            prev_gold_byte: 0,
            prev_rid: 0,
            node_pos: 0,
            node_idx: 0,
        },
    );

    for begin in 0..char_len {
        if forced_dp[begin].is_empty() {
            continue;
        }
        forced_prev.clear();
        forced_prev.extend(forced_dp[begin].iter().map(|(&key, &state)| (key, state)));
        forced_prev.sort_unstable_by_key(|entry| entry.0);
        for (node_idx, node) in nodes_at[begin].iter().enumerate() {
            let node_surf = node_surface(node, surf_blob);
            let mut group_start = 0usize;
            let (_, after) = forced_dp.split_at_mut(node.end);
            let current = &mut after[0];
            while group_start < forced_prev.len() {
                let gold_byte = forced_prev[group_start].0.0;
                let mut group_end = group_start + 1;
                while group_end < forced_prev.len() && forced_prev[group_end].0.0 == gold_byte {
                    group_end += 1;
                }
                let group_begin = group_start;
                group_start = group_end;
                let Some(rest) = gold_surface.get(gold_byte..) else {
                    continue;
                };
                if !rest.starts_with(node_surf) {
                    continue;
                }
                let next_byte = gold_byte + node_surf.len();
                let mut best_cost = f64::INFINITY;
                let mut best_prev_rid = 0u16;
                for &((_, prev_rid), prev_state) in &forced_prev[group_begin..group_end] {
                    let candidate = prev_state.cost
                        + transition_cost(ctx.dict, ctx.connector, ctx.c_map, prev_rid, node.lid)
                        + node.cost;
                    if candidate < best_cost {
                        best_cost = candidate;
                        best_prev_rid = prev_rid;
                    }
                }
                if !best_cost.is_finite() {
                    continue;
                }
                let state = ForcedState {
                    cost: best_cost,
                    prev_pos: begin,
                    prev_gold_byte: gold_byte,
                    prev_rid: best_prev_rid,
                    node_pos: begin,
                    node_idx,
                };
                match current.entry((next_byte, node.rid)) {
                    Entry::Vacant(slot) => {
                        slot.insert(state);
                    }
                    Entry::Occupied(mut slot) => {
                        if best_cost < slot.get().cost {
                            slot.insert(state);
                        }
                    }
                }
            }
        }
    }

    let mut best: Option<((f64, usize, u16), ForcedState)> = None;
    for (&(gold_byte, rid), &state) in &forced_dp[char_len] {
        if gold_byte != gold_surface.len() {
            continue;
        }
        let total = state.cost + transition_cost(ctx.dict, ctx.connector, ctx.c_map, rid, 0);
        let key = (total, gold_byte, rid);
        let replace = match &best {
            None => true,
            Some((best_key, _)) => key
                .0
                .total_cmp(&best_key.0)
                .then_with(|| key.1.cmp(&best_key.1))
                .then_with(|| key.2.cmp(&best_key.2))
                .is_lt(),
        };
        if replace {
            best = Some((key, state));
        }
    }
    let ((total, end_byte, best_rid), _) = best?;

    path.clear();
    let mut pos = char_len;
    let mut gold_byte = end_byte;
    let mut rid = best_rid;
    while pos > 0 {
        let state = forced_dp[pos][&(gold_byte, rid)];
        path.push(nodes_at[state.node_pos][state.node_idx]);
        pos = state.prev_pos;
        gold_byte = state.prev_gold_byte;
        rid = state.prev_rid;
    }
    path.reverse();
    Some(total)
}

fn collect_conn_pairs(nodes: &[TrainNode], out: &mut FxHashSet<(u16, u16)>) {
    out.clear();
    let mut prev_rid = 0u16;
    for node in nodes {
        out.insert((prev_rid, node.lid));
        prev_rid = node.rid;
    }
    out.insert((prev_rid, 0));
}

fn path_matches(gold: &str, path: &[TrainNode], surf_blob: &str) -> bool {
    let mut rest = gold;
    for node in path {
        let surface = node_surface(node, surf_blob);
        let Some(next) = rest.strip_prefix(surface) else {
            return false;
        };
        rest = next;
    }
    rest.is_empty()
}

fn evaluate(ctx: &TrainContext<'_>, sref: SentenceRef, scratch: &mut TrainScratch) -> BatchOutcome {
    let reading = ref_str(ctx.text_blob, sref.read_off, sref.read_len);
    let gold_surface = ref_str(ctx.text_blob, sref.surf_off, sref.surf_len);
    build_lattice(ctx, reading, scratch);
    let char_len = scratch.chars.len();
    if char_len == 0 {
        return BatchOutcome::Oov;
    }

    let TrainScratch {
        surf_blob,
        nodes_at,
        offsets,
        viterbi,
        pred_path,
        gold_path,
        pred_buf,
        gold_buf,
        gold_set,
        pred_set,
        gold_conn,
        pred_conn,
        entry_nodes,
        ..
    } = scratch;

    let Some(pred_cost) = free_viterbi(ctx, nodes_at, char_len, viterbi, pred_path) else {
        return BatchOutcome::Oov;
    };
    if path_matches(gold_surface, pred_path, surf_blob) {
        return BatchOutcome::Correct {
            ortho_spans_skipped: 0,
        };
    }
    let Some(gold_cost) = forced_viterbi(
        ctx,
        nodes_at,
        char_len,
        gold_surface,
        surf_blob,
        viterbi,
        gold_path,
    ) else {
        return BatchOutcome::Oov;
    };

    gold_set.clear();
    pred_set.clear();
    entry_nodes.clear();
    let mut ortho_spans_skipped = 0u32;

    let mut pi = 0usize;
    let mut gi = 0usize;
    while pi < pred_path.len() && gi < gold_path.len() {
        let pred_node = pred_path[pi];
        let gold_node = gold_path[gi];
        if pred_node.begin == gold_node.begin
            && pred_node.end == gold_node.end
            && pred_node.entry_idx == gold_node.entry_idx
            && node_surface(&pred_node, surf_blob) == node_surface(&gold_node, surf_blob)
        {
            pi += 1;
            gi += 1;
            continue;
        }

        let pred_start = pi;
        let gold_start = gi;
        let mut pred_end = pred_node.end;
        let mut gold_end = gold_node.end;
        pi += 1;
        gi += 1;
        while pred_end != gold_end {
            if pred_end < gold_end {
                if pi >= pred_path.len() {
                    break;
                }
                pred_end = pred_path[pi].end;
                pi += 1;
            } else {
                if gi >= gold_path.len() {
                    break;
                }
                gold_end = gold_path[gi].end;
                gi += 1;
            }
        }
        if pred_end != gold_end {
            break;
        }

        let pred_span = &pred_path[pred_start..pi];
        let gold_span = &gold_path[gold_start..gi];
        if pred_span
            .iter()
            .chain(gold_span.iter())
            .any(|node| ctx.is_person_node(node))
        {
            ortho_spans_skipped += 1;
            continue;
        }

        pred_buf.clear();
        for node in pred_span {
            pred_buf.push_str(node_surface(node, surf_blob));
        }
        gold_buf.clear();
        for node in gold_span {
            gold_buf.push_str(node_surface(node, surf_blob));
        }

        if is_tanaka_kanji_mixed(pred_buf.as_str(), gold_buf.as_str()) {
            ortho_spans_skipped += 1;
            continue;
        }

        if is_pure_hiragana(pred_buf.as_str())
            && (is_tanaka_kanji_functional(gold_buf.as_str())
                || pred_span.iter().all(|node| {
                    ctx.is_functional_pos_id
                        .get(node.lid as usize)
                        .copied()
                        .unwrap_or(false)
                }))
        {
            ortho_spans_skipped += 1;
            continue;
        }

        if is_pure_hiragana(gold_buf.as_str())
            && !has_katakana(pred_buf.as_str())
            && !pred_span.is_empty()
            && !gold_span.is_empty()
            && ctx.major_pos_id.get(pred_span[0].lid as usize)
                == ctx.major_pos_id.get(gold_span[0].lid as usize)
        {
            ortho_spans_skipped += 1;
            continue;
        }

        for node in gold_span {
            if node.entry_idx != u32::MAX && !ctx.is_person_node(node) {
                gold_set.insert(node.entry_idx);
                entry_nodes.entry(node.entry_idx).or_insert(*node);
            }
        }
        for node in pred_span {
            if node.entry_idx != u32::MAX && !ctx.is_person_node(node) {
                pred_set.insert(node.entry_idx);
                entry_nodes.entry(node.entry_idx).or_insert(*node);
            }
        }
    }

    let mut gold_only: Vec<u32> = gold_set.difference(pred_set).copied().collect();
    gold_only.sort_unstable();
    let mut pred_only: Vec<u32> = pred_set.difference(gold_set).copied().collect();
    pred_only.sort_unstable();
    if gold_only.is_empty() && pred_only.is_empty() {
        return BatchOutcome::Correct {
            ortho_spans_skipped,
        };
    }

    let (gold_conn_only, pred_conn_only) = if ctx.use_conn {
        collect_conn_pairs(gold_path, gold_conn);
        collect_conn_pairs(pred_path, pred_conn);
        let mut gold_only_conn: Vec<(u16, u16)> =
            gold_conn.difference(pred_conn).copied().collect();
        gold_only_conn.sort_unstable();
        let mut pred_only_conn: Vec<(u16, u16)> =
            pred_conn.difference(gold_conn).copied().collect();
        pred_only_conn.sort_unstable();
        (gold_only_conn, pred_only_conn)
    } else {
        (Vec::new(), Vec::new())
    };

    let loss = (gold_cost - pred_cost).max(0.0) + ctx.margin;
    let mut denom = (gold_only.len() + pred_only.len()) as f64;
    if ctx.use_conn {
        denom += (gold_conn_only.len() + pred_conn_only.len()) as f64;
    }
    let weight = f64::from(sref.weight);
    let tau = (loss / denom.max(1.0)).min(ctx.step_cap) * weight;
    let tau_c = (tau * 0.25).min(ctx.conn_step_cap * weight);

    let mut meta_entries = Vec::new();
    for (&idx, node) in entry_nodes.iter() {
        if ctx.entry_meta.contains_key(&idx) {
            continue;
        }
        meta_entries.push(MetaEntry {
            idx,
            reading: reading[offsets[node.begin]..offsets[node.end]].to_string(),
            lid: node.lid,
            rid: node.rid,
            surface: node_surface(node, surf_blob).to_string(),
        });
    }
    meta_entries.sort_unstable_by_key(|meta| meta.idx);

    BatchOutcome::Update {
        gold_only,
        pred_only,
        gold_conn_only,
        pred_conn_only,
        tau,
        tau_c,
        meta_entries,
        ortho_spans_skipped,
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let opts = parse_args()?;
    let dict = Dictionary::open(std::path::Path::new(&opts.dict))?;
    let key_entry_offsets = dict.key_entry_offsets();
    let connector = Connector::new(&dict, PARTICLE_OMISSION_BONUS);
    let lattice_opts = LatticeOptions::for_dictionary(&dict);
    let (text_blob, mut pairs, load_stats) = load_corpus(&opts.inputs, opts.min_margin)?;
    if pairs.is_empty() {
        return Err("no training pairs found after filtering pure-hiragana sentences".into());
    }

    let pos_count = dict.pos_count();
    let mut major_pos_id = vec![0u8; pos_count];
    let mut is_person_name = vec![false; pos_count];
    let mut is_functional_pos_id = vec![false; pos_count];
    let mut major_map: FxHashMap<String, u8> = FxHashMap::default();
    for id in 0..pos_count {
        let pid = id as u16;
        let name = dict.pos_name(pid);
        let major = name.split(',').next().unwrap_or("");
        let next_id = major_map.len() as u8;
        let mid = *major_map.entry(major.to_string()).or_insert(next_id);
        major_pos_id[id] = mid;
        is_person_name[id] = name.starts_with("名詞,固有名詞,人名");
        is_functional_pos_id[id] = is_functional_pos(&dict, pid);
    }

    let entry_count = dict.entry_count();
    let mut w_delta = vec![0.0f32; entry_count];
    let mut w_sum = vec![0.0f64; entry_count];
    let mut w_last = vec![0u64; entry_count];
    let mut w_updates = vec![0u32; entry_count];
    let mut entry_meta: EntryMetaMap = FxHashMap::default();

    let use_conn = opts.out_conn.is_some() && opts.conn_step_cap > 0.0;
    let mut c_map: Option<FxHashMap<(u16, u16), ConnState>> =
        opts.out_conn.as_ref().map(|_| FxHashMap::default());

    let mut step = 0u64;
    let mut oov_skipped = 0usize;
    let mut ortho_spans_skipped = 0usize;
    let mut updates_applied = 0usize;

    for epoch in 0..opts.epochs {
        let mut rng = 0x9E37_79B9_7F4A_7C15u64
            ^ (epoch as u64)
                .wrapping_add(1)
                .wrapping_mul(0xBF58_476D_1CE4_E5B9);
        for i in (1..pairs.len()).rev() {
            let j = (xorshift64(&mut rng) as usize) % (i + 1);
            pairs.swap(i, j);
        }

        let mut epoch_updates = 0usize;
        for chunk in pairs.chunks(opts.batch_size.max(1)) {
            let outcomes: Vec<BatchOutcome> = {
                let ctx = TrainContext {
                    dict: &dict,
                    connector: &connector,
                    lattice_opts: &lattice_opts,
                    key_entry_offsets: &key_entry_offsets,
                    w_delta: &w_delta,
                    c_map: c_map.as_ref(),
                    entry_meta: &entry_meta,
                    text_blob: &text_blob,
                    is_person_name: &is_person_name,
                    is_functional_pos_id: &is_functional_pos_id,
                    major_pos_id: &major_pos_id,
                    use_conn,
                    margin: opts.margin,
                    step_cap: opts.step_cap,
                    conn_step_cap: opts.conn_step_cap,
                };
                chunk
                    .par_iter()
                    .map_init(
                        || TrainScratch::new(pos_count),
                        |scratch, sref| evaluate(&ctx, *sref, scratch),
                    )
                    .collect()
            };

            for outcome in outcomes {
                match outcome {
                    BatchOutcome::Oov => {
                        oov_skipped += 1;
                    }
                    BatchOutcome::Correct {
                        ortho_spans_skipped: skipped,
                    } => {
                        ortho_spans_skipped += skipped as usize;
                        step += 1;
                    }
                    BatchOutcome::Update {
                        gold_only,
                        pred_only,
                        gold_conn_only,
                        pred_conn_only,
                        tau,
                        tau_c,
                        meta_entries,
                        ortho_spans_skipped: skipped,
                    } => {
                        ortho_spans_skipped += skipped as usize;
                        for meta in meta_entries {
                            entry_meta.entry(meta.idx).or_insert((
                                meta.reading,
                                meta.lid,
                                meta.rid,
                                meta.surface,
                            ));
                        }
                        for idx in gold_only {
                            let i = idx as usize;
                            w_sum[i] += f64::from(w_delta[i]) * (step - w_last[i]) as f64;
                            w_last[i] = step;
                            w_delta[i] = (w_delta[i] - tau as f32)
                                .clamp(-opts.max_word_delta, opts.max_word_delta);
                            w_updates[i] += 1;
                        }
                        for idx in pred_only {
                            let i = idx as usize;
                            w_sum[i] += f64::from(w_delta[i]) * (step - w_last[i]) as f64;
                            w_last[i] = step;
                            w_delta[i] = (w_delta[i] + tau as f32)
                                .clamp(-opts.max_word_delta, opts.max_word_delta);
                            w_updates[i] += 1;
                        }

                        if let Some(cmap) = c_map.as_mut()
                            && use_conn
                        {
                            for pair in gold_conn_only {
                                let st = cmap.entry(pair).or_default();
                                st.sum += st.delta * (step - st.last) as f64;
                                st.last = step;
                                st.delta = (st.delta - tau_c)
                                    .clamp(-opts.max_conn_delta, opts.max_conn_delta);
                                st.updates += 1;
                            }
                            for pair in pred_conn_only {
                                let st = cmap.entry(pair).or_default();
                                st.sum += st.delta * (step - st.last) as f64;
                                st.last = step;
                                st.delta = (st.delta + tau_c)
                                    .clamp(-opts.max_conn_delta, opts.max_conn_delta);
                                st.updates += 1;
                            }
                        }

                        step += 1;
                        updates_applied += 1;
                        epoch_updates += 1;
                    }
                }
            }
        }

        if opts.l2_decay < 1.0 {
            for &idx in entry_meta.keys() {
                let i = idx as usize;
                w_sum[i] += f64::from(w_delta[i]) * (step - w_last[i]) as f64;
                w_last[i] = step;
                w_delta[i] *= opts.l2_decay;
            }
            if let Some(cmap) = c_map.as_mut() {
                let decay = f64::from(opts.l2_decay);
                for st in cmap.values_mut() {
                    st.sum += st.delta * (step - st.last) as f64;
                    st.last = step;
                    st.delta *= decay;
                }
            }
        }
        eprintln!(
            "epoch {}/{}: {} updates, total steps={}, oov_skipped={}, ortho_spans_skipped={}",
            epoch + 1,
            opts.epochs,
            epoch_updates,
            step,
            oov_skipped,
            ortho_spans_skipped
        );
    }

    let total_steps = step.max(1);
    struct WordExport {
        reading: String,
        lid: u16,
        rid: u16,
        surface: String,
        delta: i32,
        updates: u32,
        abs_avg: f64,
    }
    let mut exported_words: Vec<WordExport> = Vec::new();
    for (&idx, (reading, lid, rid, surface)) in &entry_meta {
        let i = idx as usize;
        if w_updates[i] < opts.min_updates {
            continue;
        }
        let avg = (w_sum[i] + f64::from(w_delta[i]) * (total_steps - w_last[i]) as f64)
            / total_steps as f64;
        if avg.abs() < opts.min_abs_delta {
            continue;
        }
        let rounded = avg.round() as i32;
        if rounded != 0 {
            exported_words.push(WordExport {
                reading: reading.clone(),
                lid: *lid,
                rid: *rid,
                surface: surface.clone(),
                delta: rounded,
                updates: w_updates[i],
                abs_avg: avg.abs(),
            });
        }
    }
    if opts.max_word_exports > 0 && exported_words.len() > opts.max_word_exports {
        exported_words.sort_by(|a, b| {
            b.abs_avg
                .total_cmp(&a.abs_avg)
                .then_with(|| a.reading.cmp(&b.reading))
                .then_with(|| a.surface.cmp(&b.surface))
                .then_with(|| a.lid.cmp(&b.lid))
                .then_with(|| a.rid.cmp(&b.rid))
        });
        exported_words.truncate(opts.max_word_exports);
    }
    exported_words.sort_by(|a, b| {
        a.reading
            .cmp(&b.reading)
            .then_with(|| a.surface.cmp(&b.surface))
            .then_with(|| a.lid.cmp(&b.lid))
            .then_with(|| a.rid.cmp(&b.rid))
    });

    {
        let mut w = BufWriter::new(File::create(&opts.out_word)?);
        for word in &exported_words {
            writeln!(
                w,
                "{}\t{}\t{}\t{}\t{}",
                word.reading, word.lid, word.rid, word.surface, word.delta
            )?;
        }
        w.flush()?;
    }

    struct ConnExport {
        rid: u16,
        lid: u16,
        delta: i32,
        abs_avg: f64,
    }
    let mut exported_conn_count = 0usize;
    if let (Some(out_conn_path), Some(cmap)) = (&opts.out_conn, c_map.as_ref()) {
        let mut exported_conn: Vec<ConnExport> = Vec::new();
        for (&(rid, lid), st) in cmap {
            if st.updates < opts.min_updates {
                continue;
            }
            let avg = (st.sum + st.delta * (total_steps - st.last) as f64) / total_steps as f64;
            if avg.abs() < opts.min_abs_delta {
                continue;
            }
            let rounded = avg.round() as i32;
            if rounded != 0 {
                exported_conn.push(ConnExport {
                    rid,
                    lid,
                    delta: rounded,
                    abs_avg: avg.abs(),
                });
            }
        }
        if opts.max_conn_exports > 0 && exported_conn.len() > opts.max_conn_exports {
            exported_conn.sort_by(|a, b| {
                b.abs_avg
                    .total_cmp(&a.abs_avg)
                    .then_with(|| a.rid.cmp(&b.rid))
                    .then_with(|| a.lid.cmp(&b.lid))
            });
            exported_conn.truncate(opts.max_conn_exports);
        }
        exported_conn.sort_by(|a, b| a.rid.cmp(&b.rid).then_with(|| a.lid.cmp(&b.lid)));
        exported_conn_count = exported_conn.len();
        let mut w = BufWriter::new(File::create(out_conn_path)?);
        for conn in &exported_conn {
            writeln!(w, "{}\t{}\t{}", conn.rid, conn.lid, conn.delta)?;
        }
        w.flush()?;
    }

    println!(
        "summary: epochs={} data_lines={} kept_pairs={} hiragana_only_skipped={} too_long_skipped={} margin_skipped={} malformed_skipped={} empty_skipped={} total_steps={} updates_applied={} oov_skipped={} ortho_spans_skipped={} exported_word_deltas={} exported_conn_deltas={}",
        opts.epochs,
        load_stats.data_lines,
        load_stats.kept,
        load_stats.hiragana_only_skipped,
        load_stats.too_long_skipped,
        load_stats.margin_skipped,
        load_stats.malformed_skipped,
        load_stats.empty_skipped,
        step,
        updates_applied,
        oov_skipped,
        ortho_spans_skipped,
        exported_words.len(),
        exported_conn_count
    );

    if opts.top_print > 0 && !exported_words.is_empty() {
        let mut by_delta: Vec<&WordExport> = exported_words.iter().collect();
        by_delta.sort_by(|a, b| {
            a.delta
                .cmp(&b.delta)
                .then_with(|| a.reading.cmp(&b.reading))
        });

        println!("\n--- Top {} most negative (boosted) ---", opts.top_print);
        for word in by_delta.iter().take(opts.top_print) {
            println!(
                "{:>6}  ({:>4}x)  {}\t{}\tlid={} rid={}",
                word.delta, word.updates, word.reading, word.surface, word.lid, word.rid
            );
        }

        println!("\n--- Top {} most positive (penalized) ---", opts.top_print);
        for word in by_delta.iter().rev().take(opts.top_print) {
            println!(
                "{:>6}  ({:>4}x)  {}\t{}\tlid={} rid={}",
                word.delta, word.updates, word.reading, word.surface, word.lid, word.rid
            );
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_input_spec_variants() {
        let plain = parse_input_spec("tatoeba.tsv").expect("plain input spec");
        assert_eq!(plain.path, "tatoeba.tsv");
        assert!((plain.weight - 1.0).abs() < 1e-6);
        assert_eq!(plain.max_lines, 0);

        let weighted = parse_input_spec("wiki.tsv:0.25").expect("weighted input spec");
        assert_eq!(weighted.path, "wiki.tsv");
        assert!((weighted.weight - 0.25).abs() < 1e-6);
        assert_eq!(weighted.max_lines, 0);

        let capped = parse_input_spec("wiki.tsv:0.25:500000").expect("capped input spec");
        assert_eq!(capped.path, "wiki.tsv");
        assert!((capped.weight - 0.25).abs() < 1e-6);
        assert_eq!(capped.max_lines, 500_000);
    }

    #[test]
    fn rejects_invalid_input_specs() {
        assert!(parse_input_spec("").is_err());
        assert!(parse_input_spec(":1.0").is_err());
        assert!(parse_input_spec("wiki.tsv:abc").is_err());
        assert!(parse_input_spec("wiki.tsv:1.0:abc").is_err());
        assert!(parse_input_spec("wiki.tsv:1.0:2:3").is_err());
        assert!(parse_input_spec("wiki.tsv:-1.0").is_err());
        assert!(parse_input_spec("wiki.tsv:inf").is_err());
    }

    #[test]
    fn parses_optional_margin_column() {
        assert_eq!(parse_margin(None).expect("missing margin"), None);
        assert_eq!(parse_margin(Some("5")).expect("positive margin"), Some(5));
        assert_eq!(parse_margin(Some("-2")).expect("negative margin"), Some(-2));
        assert!(parse_margin(Some("not-an-int")).is_err());
    }
}
