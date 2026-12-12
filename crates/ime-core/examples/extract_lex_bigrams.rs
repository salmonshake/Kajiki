//! Extracts high-signal content-word stem bigrams from forced-aligned `train.tsv`
//! into the TSV format expected by `ime-dictc build --lex-bigrams`.
//!
//! cargo run --release -p ime-core --example extract_lex_bigrams -- <dict> <train.tsv> \
//!     --out lex_bigrams.tsv [--min-count 3] [--min-pmi 1.0] [--k0 5.0] \
//!     [--pmi-scale 220.0] [--max-bonus 1200] [--max-entries 80000]
//!
//! Corpora can also be supplied with `--input <path>[:<weight>[:<max_lines>]]`
//! (repeatable). The first positional argument is always the dictionary path;
//! the legacy second positional `<train.tsv>` is treated as `--input` with
//! `weight = 1.0`.

use std::collections::hash_map::Entry;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::Path;

use ime_core::connector::{Connector, PARTICLE_OMISSION_BONUS};
use ime_core::lattice::LatticeOptions;
use ime_dict::lex::{
    LEX_TAG_ADJ, LEX_TAG_ADV, LEX_TAG_IGNORE, LEX_TAG_NOUN, LEX_TAG_VERB, is_kanji, lex_pos_tag,
    lex_stem,
};
use ime_dict::{Dictionary, Kana2Cache};
use rayon::prelude::*;
use rustc_hash::FxHashMap;

const USAGE: &str = "usage: extract_lex_bigrams <dict> [<train.tsv>] --out <path> \
    [--input <path[:weight[:max_lines]]>]... [--min-count 3] [--min-pmi 1.0] [--k0 5.0] \
    [--pmi-scale 220.0] [--max-bonus 1200] [--max-entries 80000] [--min-margin 0] \
    [--chunk-size 32768] [--skip-suru]";

#[derive(Debug, Clone)]
struct InputSpec {
    path: String,
    weight: f64,
    max_lines: usize,
}

struct Options {
    dict: String,
    inputs: Vec<InputSpec>,
    out: String,
    min_count: u64,
    min_pmi: f64,
    k0: f64,
    pmi_scale: f64,
    max_bonus: i32,
    max_entries: usize,
    min_margin: i32,
    chunk_size: usize,
    /// Drop `noun -> する` pairs (verb stems し/す/さ/せ/しよ/する).
    skip_suru: bool,
}

fn parse_input_weight(raw: &str) -> Result<f64, String> {
    let weight: f64 = raw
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
        [path] => (*path, 1.0f64, 0usize),
        [path, weight] => (*path, parse_input_weight(weight)?, 0usize),
        [path, weight, max_lines] => (
            *path,
            parse_input_weight(weight)?,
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

fn parse_args() -> Result<Options, Box<dyn std::error::Error>> {
    parse_args_from(std::env::args().skip(1))
}

fn parse_args_from<I>(args: I) -> Result<Options, Box<dyn std::error::Error>>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut positional: Vec<String> = Vec::new();
    let mut inputs: Vec<InputSpec> = Vec::new();
    let mut out = None;
    let mut min_count = 3u64;
    let mut min_pmi = 1.0f64;
    let mut k0 = 5.0f64;
    let mut pmi_scale = 220.0f64;
    let mut max_bonus = 1200i32;
    let mut max_entries = 80000usize;
    let mut min_margin = 0i32;
    let mut chunk_size = 32768usize;
    let mut skip_suru = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => out = Some(args.next().ok_or("--out requires a path")?),
            "--input" => {
                let spec = args.next().ok_or("--input requires a path")?;
                inputs.push(parse_input_spec(&spec)?);
            }
            "--min-count" => {
                min_count = args.next().ok_or("--min-count requires a value")?.parse()?
            }
            "--min-pmi" => min_pmi = args.next().ok_or("--min-pmi requires a value")?.parse()?,
            "--k0" => k0 = args.next().ok_or("--k0 requires a value")?.parse()?,
            "--pmi-scale" => {
                pmi_scale = args.next().ok_or("--pmi-scale requires a value")?.parse()?
            }
            "--max-bonus" => {
                max_bonus = args.next().ok_or("--max-bonus requires a value")?.parse()?
            }
            "--max-entries" => {
                max_entries = args
                    .next()
                    .ok_or("--max-entries requires a value")?
                    .parse()?
            }
            "--min-margin" => {
                min_margin = args
                    .next()
                    .ok_or("--min-margin requires a value")?
                    .parse()?
            }
            "--chunk-size" => {
                chunk_size = args
                    .next()
                    .ok_or("--chunk-size requires a value")?
                    .parse()?
            }
            "--skip-suru" => skip_suru = true,
            s if s.starts_with("--") => return Err(format!("unknown option: {s}").into()),
            _ => positional.push(arg),
        }
    }

    if chunk_size == 0 {
        return Err("--chunk-size must be greater than zero".into());
    }

    let (dict, legacy) = match positional.as_slice() {
        [dict] => (dict, None),
        [dict, train_tsv] => (dict, Some(train_tsv)),
        _ => return Err(USAGE.into()),
    };
    if legacy.is_none() && inputs.is_empty() {
        return Err("--input is required when <train.tsv> is omitted".into());
    }
    let out = out.ok_or("--out is required")?;

    let mut all_inputs = Vec::with_capacity(inputs.len() + usize::from(legacy.is_some()));
    if let Some(train_tsv) = legacy {
        all_inputs.push(InputSpec {
            path: train_tsv.clone(),
            weight: 1.0,
            max_lines: 0,
        });
    }
    all_inputs.extend(inputs);

    Ok(Options {
        dict: dict.clone(),
        inputs: all_inputs,
        out,
        min_count,
        min_pmi,
        k0,
        pmi_scale,
        max_bonus,
        max_entries,
        min_margin,
        chunk_size,
        skip_suru,
    })
}

/// Verb stems of the light verb する as `lex_stem` produces them.
fn is_suru_stem(stem: &str) -> bool {
    matches!(stem, "し" | "す" | "さ" | "せ" | "しよ" | "する")
}

fn is_tanaka_archaic_stem(stem: &str) -> bool {
    matches!(
        stem,
        "下さい"
            | "下さ"
            | "私達"
            | "彼等"
            | "俺達"
            | "僕達"
            | "君達"
            | "貴方"
            | "何処"
            | "何時"
            | "何故"
            | "其れ"
            | "此れ"
            | "彼れ"
            | "出来"
            | "居"
            | "有"
            | "無"
            | "欲し"
            | "呉れ"
            | "貰"
            | "仕舞"
            | "有難"
            | "沢山"
            | "迚も"
            | "既"
            | "様々"
            | "為"
            | "迄"
            | "筈"
            | "訳"
            | "程"
            | "位"
            | "掛"
            | "捜"
            | "独り"
            // Wikipedia-derived stiff stems (`分` is intentionally omitted because
            // it overlaps with the common verb `分ける`).
            | "於"
            | "及"
            | "並"
            | "殆"
            | "凡"
            | "頗"
            | "即"
            | "且"
            | "尚"
            | "但"
            | "或"
            | "頂"
    )
}

fn tag_char(tag: u8) -> char {
    match tag {
        LEX_TAG_ADJ => 'A',
        LEX_TAG_VERB => 'V',
        LEX_TAG_ADV => 'D',
        LEX_TAG_NOUN => 'N',
        _ => '?',
    }
}

#[derive(Clone, Copy)]
struct Node {
    end: usize,
    lid: u16,
    rid: u16,
    surf_off: u32,
    surf_len: u16,
    cost: i64,
}

#[inline]
fn node_surface<'a>(node: &Node, surf_blob: &'a str) -> &'a str {
    let start = node.surf_off as usize;
    &surf_blob[start..start + node.surf_len as usize]
}

#[derive(Clone, Copy)]
struct ForcedState {
    cost: i64,
    prev_pos: usize,
    prev_gold_byte: usize,
    prev_rid: u16,
    node_pos: usize,
    node_idx: usize,
}

struct ForcedScratch {
    kana2: Kana2Cache,
    kana2_ready: bool,
    surf_blob: String,
    nodes_at: Vec<Vec<Node>>,
    chars: Vec<char>,
    offsets: Vec<usize>,
    dp: Vec<FxHashMap<(usize, u16), ForcedState>>,
    prev_states: Vec<((usize, u16), ForcedState)>,
}

impl ForcedScratch {
    fn new() -> Self {
        Self {
            kana2: Kana2Cache::default(),
            kana2_ready: false,
            surf_blob: String::new(),
            nodes_at: Vec::new(),
            chars: Vec::new(),
            offsets: Vec::new(),
            dp: Vec::new(),
            prev_states: Vec::new(),
        }
    }
}

struct AlignContext<'a> {
    dict: &'a Dictionary,
    connector: &'a Connector,
    lattice_opts: &'a LatticeOptions,
    lex_tags: &'a [u8],
    is_person_name: &'a [bool],
}

fn build_lattice(reading: &str, scratch: &mut ForcedScratch, ctx: &AlignContext<'_>) {
    let ForcedScratch {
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
            dict.for_each_group_entry(key_id, |meta| {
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
                    nodes_at[begin].push(Node {
                        end,
                        lid: meta.lid,
                        rid: meta.rid,
                        surf_off: surf_off as u32,
                        surf_len: surf_len as u16,
                        cost: i64::from(wcost),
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
            surf_blob.push(chars[begin]);
            nodes_at[begin].push(Node {
                end: begin + 1,
                lid: lattice_opts.unknown_id,
                rid: lattice_opts.unknown_id,
                surf_off: surf_off as u32,
                surf_len: chars[begin].len_utf8() as u16,
                cost: i64::from(wcost),
            });
        }
    }
}

fn forced_viterbi<'a>(
    nodes_at: &'a [Vec<Node>],
    surf_blob: &str,
    char_len: usize,
    gold_surface: &str,
    ctx: &AlignContext<'_>,
    dp: &mut Vec<FxHashMap<(usize, u16), ForcedState>>,
    prev_states: &mut Vec<((usize, u16), ForcedState)>,
) -> Option<Vec<&'a Node>> {
    if dp.len() < char_len + 1 {
        dp.resize_with(char_len + 1, FxHashMap::default);
    }
    for map in &mut dp[..=char_len] {
        map.clear();
    }
    dp[0].insert(
        (0, 0),
        ForcedState {
            cost: 0,
            prev_pos: 0,
            prev_gold_byte: 0,
            prev_rid: 0,
            node_pos: 0,
            node_idx: 0,
        },
    );

    let dict = ctx.dict;
    let connector = ctx.connector;

    for begin in 0..char_len {
        if dp[begin].is_empty() {
            continue;
        }
        prev_states.clear();
        prev_states.extend(dp[begin].iter().map(|(&key, &state)| (key, state)));
        prev_states.sort_unstable_by_key(|entry| entry.0);

        for (node_idx, node) in nodes_at[begin].iter().enumerate() {
            let node_surf = node_surface(node, surf_blob);
            let (_, after) = dp.split_at_mut(node.end);
            let current = &mut after[0];

            let mut group_start = 0usize;
            while group_start < prev_states.len() {
                let gold_byte = prev_states[group_start].0.0;
                let mut group_end = group_start + 1;
                while group_end < prev_states.len() && prev_states[group_end].0.0 == gold_byte {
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
                let mut best_cost = i64::MAX;
                let mut best_prev_rid = 0u16;
                for &((_, prev_rid), prev_state) in &prev_states[group_begin..group_end] {
                    let candidate =
                        prev_state.cost + i64::from(connector.cost(dict, prev_rid, node.lid));
                    if candidate < best_cost {
                        best_cost = candidate;
                        best_prev_rid = prev_rid;
                    }
                }
                if best_cost == i64::MAX {
                    continue;
                }
                let state = ForcedState {
                    cost: best_cost + node.cost,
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
                        if state.cost < slot.get().cost {
                            slot.insert(state);
                        }
                    }
                }
            }
        }
    }

    let mut best: Option<((i64, usize, u16), ForcedState)> = None;
    for (&(gold_byte, rid), state) in &dp[char_len] {
        if gold_byte != gold_surface.len() {
            continue;
        }
        let total = state.cost + i64::from(connector.cost(dict, rid, 0));
        let key = (total, gold_byte, rid);
        let replace = match &best {
            None => true,
            Some((best_key, _)) => key < *best_key,
        };
        if replace {
            best = Some((key, *state));
        }
    }
    let ((_, end_byte, best_rid), _) = best?;

    let mut path = Vec::new();
    let mut pos = char_len;
    let mut gold_byte = end_byte;
    let mut rid = best_rid;
    while pos > 0 {
        let state = dp[pos][&(gold_byte, rid)];
        path.push(&nodes_at[state.node_pos][state.node_idx]);
        pos = state.prev_pos;
        gold_byte = state.prev_gold_byte;
        rid = state.prev_rid;
    }
    path.reverse();
    Some(path)
}

fn align_line(
    line: &TrainLine,
    scratch: &mut ForcedScratch,
    ctx: &AlignContext<'_>,
) -> Option<Vec<(u8, String)>> {
    build_lattice(&line.reading, scratch, ctx);
    let char_len = scratch.chars.len();
    let path = forced_viterbi(
        &scratch.nodes_at,
        &scratch.surf_blob,
        char_len,
        &line.gold,
        ctx,
        &mut scratch.dp,
        &mut scratch.prev_states,
    )?;

    let mut items = Vec::with_capacity(path.len());
    for node in path {
        let person = ctx
            .is_person_name
            .get(node.lid as usize)
            .copied()
            .unwrap_or(false)
            || ctx
                .is_person_name
                .get(node.rid as usize)
                .copied()
                .unwrap_or(false);
        if person {
            items.push((LEX_TAG_IGNORE, String::new()));
            continue;
        }
        let tag = ctx
            .lex_tags
            .get(node.lid as usize)
            .copied()
            .unwrap_or(LEX_TAG_IGNORE);
        if tag == LEX_TAG_IGNORE {
            continue;
        }
        let stem = lex_stem(tag, node_surface(node, &scratch.surf_blob));
        if is_tanaka_archaic_stem(stem) {
            items.push((LEX_TAG_IGNORE, String::new()));
            continue;
        }
        items.push((tag, stem.to_string()));
    }
    Some(items)
}

#[derive(Default, Clone, Copy)]
struct BiCount {
    raw: u32,
    weighted: f32,
}

struct StemInterner {
    map: FxHashMap<(u8, String), u32>,
    stems: Vec<(u8, String)>,
}

impl StemInterner {
    fn new() -> Self {
        Self {
            map: FxHashMap::default(),
            stems: Vec::new(),
        }
    }

    fn intern(&mut self, tag: u8, stem: &str) -> u32 {
        match self.map.entry((tag, stem.to_string())) {
            Entry::Occupied(slot) => *slot.get(),
            Entry::Vacant(slot) => {
                let id = self.stems.len() as u32;
                self.stems.push((tag, stem.to_string()));
                slot.insert(id);
                id
            }
        }
    }
}

struct Accumulator {
    interner: StemInterner,
    c_uni: Vec<f64>,
    c_bi: FxHashMap<u64, BiCount>,
    total_uni: u64,
    total_bi: u64,
    total_w_bi: f64,
    aligned_sentences: usize,
    oov_skipped: usize,
}

impl Accumulator {
    fn new() -> Self {
        Self {
            interner: StemInterner::new(),
            c_uni: Vec::new(),
            c_bi: FxHashMap::default(),
            total_uni: 0,
            total_bi: 0,
            total_w_bi: 0.0,
            aligned_sentences: 0,
            oov_skipped: 0,
        }
    }

    fn add_bi(&mut self, id1: u32, id2: u32, weight: f64) {
        let key = (u64::from(id1) << 32) | u64::from(id2);
        let count = self.c_bi.entry(key).or_default();
        count.raw += 1;
        count.weighted += weight as f32;
        self.total_bi += 1;
        self.total_w_bi += weight;
    }

    fn add_sentence(&mut self, items: &[(u8, String)], weight: f64) {
        let mut prev: Option<(u8, u32)> = None;
        let mut prev_non_adv: Option<u32> = None;

        for (tag, stem) in items {
            if *tag == LEX_TAG_IGNORE {
                prev = None;
                prev_non_adv = None;
                continue;
            }
            let id = self.interner.intern(*tag, stem);
            let idx = id as usize;
            if idx >= self.c_uni.len() {
                self.c_uni.resize(idx + 1, 0.0);
            }
            self.c_uni[idx] += weight;
            self.total_uni += 1;

            if let Some((prev_tag, prev_id)) = prev {
                self.add_bi(prev_id, id, weight);
                if prev_tag == LEX_TAG_ADV
                    && let Some(non_adv_id) = prev_non_adv
                {
                    self.add_bi(non_adv_id, id, weight);
                }
            }

            if *tag != LEX_TAG_ADV {
                prev_non_adv = Some(id);
            }
            prev = Some((*tag, id));
        }
    }
}

struct TrainLine {
    reading: String,
    gold: String,
}

fn parse_train_line(line: &str, min_margin: i32) -> Option<TrainLine> {
    let mut cols = line.split('\t');
    let reading = cols.next()?.trim();
    let gold = cols.next()?.trim();
    if let Some(margin) = cols.next()
        && let Ok(margin) = margin.trim().parse::<i32>()
        && margin < min_margin
    {
        return None;
    }
    if reading.is_empty() || !gold.chars().any(is_kanji) {
        return None;
    }
    Some(TrainLine {
        reading: reading.to_string(),
        gold: gold.to_string(),
    })
}

fn align_chunk(lines: &[TrainLine], ctx: &AlignContext<'_>) -> Vec<Option<Vec<(u8, String)>>> {
    lines
        .par_iter()
        .map_init(ForcedScratch::new, |scratch, line| {
            align_line(line, scratch, ctx)
        })
        .collect()
}

fn process_chunk(lines: &[TrainLine], ctx: &AlignContext<'_>, acc: &mut Accumulator, weight: f64) {
    let outcomes = align_chunk(lines, ctx);
    for outcome in outcomes {
        match outcome {
            Some(items) => {
                acc.aligned_sentences += 1;
                acc.add_sentence(&items, weight);
            }
            None => acc.oov_skipped += 1,
        }
    }
}

#[inline]
fn passes_min_count(count: &BiCount, min_count: u64) -> bool {
    u64::from(count.raw) >= min_count
}

fn lexb_capacity(count: usize) -> usize {
    let mut capacity = 16usize;
    while count * 10 > capacity * 6 {
        capacity *= 2;
    }
    capacity
}

struct ScoredPair {
    t1: u8,
    s1: String,
    t2: u8,
    s2: String,
    bonus: i32,
    count: u64,
    pmi: f64,
    rank_score: f64,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let opts = parse_args()?;
    let dict = Dictionary::open(Path::new(&opts.dict))?;
    let connector = Connector::new(&dict, PARTICLE_OMISSION_BONUS);
    let lattice_opts = LatticeOptions::for_dictionary(&dict);

    let pos_count = dict.pos_count();
    let mut lex_tags = vec![LEX_TAG_IGNORE; pos_count];
    let mut is_person_name = vec![false; pos_count];
    dict.for_each_pos_name(|id, name| {
        let idx = id as usize;
        if idx < pos_count {
            lex_tags[idx] = lex_pos_tag(dict.pos_class(id), name);
            is_person_name[idx] = name.starts_with("名詞,固有名詞,人名");
        }
    });

    let ctx = AlignContext {
        dict: &dict,
        connector: &connector,
        lattice_opts: &lattice_opts,
        lex_tags: &lex_tags,
        is_person_name: &is_person_name,
    };

    let mut acc = Accumulator::new();
    let mut chunk: Vec<TrainLine> = Vec::with_capacity(opts.chunk_size);

    for spec in &opts.inputs {
        let mut reader = BufReader::new(File::open(&spec.path)?);
        let mut line = String::new();
        let mut taken = 0usize;
        loop {
            line.clear();
            if reader.read_line(&mut line)? == 0 {
                break;
            }
            let raw = line.trim_end_matches(['\r', '\n']);
            if raw.trim().is_empty() || raw.starts_with('#') {
                continue;
            }
            if spec.max_lines != 0 && taken >= spec.max_lines {
                break;
            }
            taken += 1;
            let Some(train_line) = parse_train_line(raw, opts.min_margin) else {
                continue;
            };
            chunk.push(train_line);
            if chunk.len() >= opts.chunk_size {
                process_chunk(&chunk, &ctx, &mut acc, spec.weight);
                chunk.clear();
            }
        }
        if !chunk.is_empty() {
            process_chunk(&chunk, &ctx, &mut acc, spec.weight);
            chunk.clear();
        }
    }

    let mut pairs_above_min = 0usize;
    let mut scored: Vec<ScoredPair> = Vec::new();
    let total_w_bi = acc.total_w_bi.max(1.0);

    for (&key, count) in &acc.c_bi {
        if !passes_min_count(count, opts.min_count) {
            continue;
        }
        pairs_above_min += 1;

        let id1 = (key >> 32) as u32;
        let id2 = (key & 0xFFFF_FFFF) as u32;
        let (t1, s1) = &acc.interner.stems[id1 as usize];
        let (t2, s2) = &acc.interner.stems[id2 as usize];
        // Pairs with the light verb する favour whichever noun is common in the
        // corpus (変身する over 返信する) without saying anything about context.
        if opts.skip_suru && *t2 == LEX_TAG_VERB && is_suru_stem(s2) {
            continue;
        }

        let w_xy = f64::from(count.weighted);
        let w_x = acc.c_uni.get(id1 as usize).copied().unwrap_or(0.0);
        let w_y = acc.c_uni.get(id2 as usize).copied().unwrap_or(0.0);
        let pmi = ((w_xy * total_w_bi) / ((w_x + 5.0) * (w_y + 5.0))).ln();
        if pmi < opts.min_pmi {
            continue;
        }

        let raw = f64::from(count.raw);
        let conf = raw / (raw + opts.k0);
        let bonus = -((opts.pmi_scale * conf * pmi)
            .round()
            .clamp(0.0, opts.max_bonus as f64) as i32);
        if bonus > -32 {
            continue;
        }
        let rank_score = (-bonus as f64) * (1.0 + w_xy).ln();
        scored.push(ScoredPair {
            t1: *t1,
            s1: s1.clone(),
            t2: *t2,
            s2: s2.clone(),
            bonus,
            count: u64::from(count.raw),
            pmi,
            rank_score,
        });
    }

    scored.sort_by(|a, b| {
        b.rank_score
            .total_cmp(&a.rank_score)
            .then_with(|| a.t1.cmp(&b.t1))
            .then_with(|| a.s1.cmp(&b.s1))
            .then_with(|| a.t2.cmp(&b.t2))
            .then_with(|| a.s2.cmp(&b.s2))
    });
    scored.truncate(opts.max_entries);

    let top_preview: Vec<(u8, String, u8, String, i32, u64, f64)> = scored
        .iter()
        .take(30)
        .map(|p| {
            (
                p.t1,
                p.s1.clone(),
                p.t2,
                p.s2.clone(),
                p.bonus,
                p.count,
                p.pmi,
            )
        })
        .collect();

    scored.sort_by(|a, b| {
        a.t1.cmp(&b.t1)
            .then_with(|| a.s1.cmp(&b.s1))
            .then_with(|| a.t2.cmp(&b.t2))
            .then_with(|| a.s2.cmp(&b.s2))
    });

    {
        let mut w = BufWriter::new(File::create(&opts.out)?);
        for p in &scored {
            writeln!(
                w,
                "{}\t{}\t{}\t{}\t{}",
                tag_char(p.t1),
                p.s1,
                tag_char(p.t2),
                p.s2,
                p.bonus
            )?;
        }
        w.flush()?;
    }

    let exported = scored.len();
    let capacity = lexb_capacity(exported);
    let lexb_size_mib = (12 + capacity * 6) as f64 / (1024.0 * 1024.0);
    println!(
        "summary: aligned_sentences={} oov_skipped={} total_uni={} total_bi={} \
         pairs_ge_min_count={} exported={} unique_stems={} unique_bigrams={} \
         lexb_capacity={} lexb_size_mib={lexb_size_mib:.2}",
        acc.aligned_sentences,
        acc.oov_skipped,
        acc.total_uni,
        acc.total_bi,
        pairs_above_min,
        exported,
        acc.interner.stems.len(),
        acc.c_bi.len(),
        capacity,
    );
    println!("\n--- Top 30 pairs by score ---");
    for (t1, s1, t2, s2, bonus, count, pmi) in top_preview {
        println!(
            "{bonus:>6}  (n={count:>4}, pmi={pmi:.2})  {}\t{s1}\t{}\t{s2}",
            tag_char(t1),
            tag_char(t2)
        );
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn input_spec_parses_all_forms() {
        let plain = parse_input_spec("corpus.tsv").unwrap();
        assert_eq!(plain.path, "corpus.tsv");
        assert_eq!(plain.weight, 1.0);
        assert_eq!(plain.max_lines, 0);

        let weighted = parse_input_spec("corpus.tsv:2.5").unwrap();
        assert_eq!(weighted.path, "corpus.tsv");
        assert_eq!(weighted.weight, 2.5);
        assert_eq!(weighted.max_lines, 0);

        let limited = parse_input_spec("corpus.tsv:2.5:100").unwrap();
        assert_eq!(limited.path, "corpus.tsv");
        assert_eq!(limited.weight, 2.5);
        assert_eq!(limited.max_lines, 100);
    }

    #[test]
    fn invalid_input_specs_are_rejected() {
        assert!(parse_input_spec("").is_err());
        assert!(parse_input_spec(":1.0").is_err());
        assert!(parse_input_spec("wiki.tsv:abc").is_err());
        assert!(parse_input_spec("wiki.tsv:1.0:abc").is_err());
        assert!(parse_input_spec("wiki.tsv:1.0:2:3").is_err());
        assert!(parse_input_spec("wiki.tsv:-1.0").is_err());
        assert!(parse_input_spec("wiki.tsv:inf").is_err());
    }

    #[test]
    fn input_option_and_legacy_positional_are_combined() {
        let opts = parse_args_from(args(&[
            "dict.dic",
            "legacy.tsv",
            "--out",
            "out.tsv",
            "--input",
            "weighted.tsv:2.5:100",
            "--input",
            "plain.tsv",
            "--min-margin",
            "-3",
            "--chunk-size",
            "1024",
        ]))
        .unwrap();
        assert_eq!(opts.dict, "dict.dic");
        assert_eq!(opts.out, "out.tsv");
        assert_eq!(opts.inputs.len(), 3);
        assert_eq!(opts.inputs[0].path, "legacy.tsv");
        assert_eq!(opts.inputs[0].weight, 1.0);
        assert_eq!(opts.inputs[1].path, "weighted.tsv");
        assert_eq!(opts.inputs[1].weight, 2.5);
        assert_eq!(opts.inputs[1].max_lines, 100);
        assert_eq!(opts.inputs[2].path, "plain.tsv");
        assert_eq!(opts.min_margin, -3);
        assert_eq!(opts.chunk_size, 1024);
    }

    #[test]
    fn input_only_invocation_requires_an_input() {
        let err = parse_args_from(args(&["dict.dic", "--out", "out.tsv"]))
            .err()
            .expect("missing --input must fail");
        assert!(err.to_string().contains("--input"));
    }

    #[test]
    fn high_weight_single_occurrence_fails_min_count() {
        let count = BiCount {
            raw: 1,
            weighted: 10.0,
        };
        assert!(!passes_min_count(&count, 2));
        assert!(passes_min_count(
            &BiCount {
                raw: 2,
                weighted: 2.0,
            },
            2
        ));
    }

    #[test]
    fn lexb_capacity_respects_load_factor() {
        let capacity = lexb_capacity(39_000);
        assert!(capacity.is_power_of_two());
        assert!(capacity >= 16);
        assert!(39_000 * 10 <= capacity * 6);
    }
}
