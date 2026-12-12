//! Discriminative Averaged PA-I trainer for content-word stem bigrams (`LEXB`).
//!
//! Word and connection costs are frozen at a Tatoeba-trained dictionary; only the
//! content-word 2-gram weights are learned, using exactly the same Pass-2 pruned
//! context-aware Viterbi as inference (`ime_core::lex_search::LexTrainWorkspace`).
//!
//! cargo run --release -p ime-core --example train_lex_bigrams -- <dict> <train.tsv> \
//!     --out lex_bigrams.tsv [--input <path[:weight[:max_lines]]>]... [--epochs 2] \
//!     [--init-lex pmi_lex_bigrams.tsv] [--keep-init]
//!
//! Corpora are streamed in proportionally interleaved chunks, so a 15M-sentence
//! Wikipedia dump can be mixed with a 176K-sentence Tatoeba set inside a few tens
//! of megabytes.

use std::collections::hash_map::Entry;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::Path;

use ime_core::connector::{Connector, PARTICLE_OMISSION_BONUS};
use ime_core::lattice::LatticeOptions;
use ime_core::lex_search::{DecodedNode, LexScorer, LexTrainWorkspace};
use ime_dict::Dictionary;
use ime_dict::lex::{
    LEX_TAG_ADJ, LEX_TAG_ADV, LEX_TAG_IGNORE, LEX_TAG_NOUN, LEX_TAG_VERB, is_kanji, lex_pair_hash,
    lex_pos_tag, lex_stem,
};
use rayon::prelude::*;
use rustc_hash::FxHashMap;

const USAGE: &str = "usage: train_lex_bigrams <dict> [<train.tsv>] --out <lex_bigrams.tsv> \
    [--input <path[:weight[:max_lines]]>]... [--init-lex <pmi_lex_bigrams.tsv>] [--keep-init] \
    [--epochs 2] [--step-cap 120.0] [--margin 400.0] [--max-bonus 1800] [--max-penalty 800] \
    [--min-updates 2] [--min-abs-delta 48.0] [--l2-decay 0.95] [--max-entries 629000] \
    [--min-margin 0] [--chunk-size 65536] [--batch-size 512] [--top-print 30]";

#[derive(Debug, Clone)]
struct InputSpec {
    path: String,
    weight: f64,
    max_lines: usize,
}

#[derive(Debug, Clone)]
struct Options {
    dict: String,
    inputs: Vec<InputSpec>,
    out: String,
    init_lex: Option<String>,
    keep_init: bool,
    epochs: usize,
    step_cap: f64,
    margin: f64,
    max_bonus: i32,
    max_penalty: i32,
    min_updates: u32,
    min_abs_delta: f64,
    l2_decay: f64,
    max_entries: usize,
    min_margin: i32,
    chunk_size: usize,
    batch_size: usize,
    top_print: usize,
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

fn parse_tag(raw: &str) -> Result<u8, String> {
    match raw.trim() {
        "N" | "4" => Ok(LEX_TAG_NOUN),
        "V" | "2" => Ok(LEX_TAG_VERB),
        "A" | "1" => Ok(LEX_TAG_ADJ),
        "D" | "3" => Ok(LEX_TAG_ADV),
        other => Err(format!("invalid lex tag: {other:?}")),
    }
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
    let mut init_lex = None;
    let mut keep_init = false;
    let mut epochs = 2usize;
    let mut step_cap = 120.0f64;
    let mut margin = 400.0f64;
    let mut max_bonus = 1800i32;
    let mut max_penalty = 800i32;
    let mut min_updates = 2u32;
    let mut min_abs_delta = 48.0f64;
    let mut l2_decay = 0.95f64;
    let mut max_entries = 629_000usize;
    let mut min_margin = 0i32;
    let mut chunk_size = 65_536usize;
    let mut batch_size = 512usize;
    let mut top_print = 30usize;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => out = Some(args.next().ok_or("--out requires a path")?),
            "--input" => {
                let spec = args.next().ok_or("--input requires a path")?;
                inputs.push(parse_input_spec(&spec)?);
            }
            "--init-lex" => init_lex = Some(args.next().ok_or("--init-lex requires a path")?),
            "--keep-init" => keep_init = true,
            "--epochs" => epochs = args.next().ok_or("--epochs requires a value")?.parse()?,
            "--step-cap" => step_cap = args.next().ok_or("--step-cap requires a value")?.parse()?,
            "--margin" => margin = args.next().ok_or("--margin requires a value")?.parse()?,
            "--max-bonus" => {
                max_bonus = args.next().ok_or("--max-bonus requires a value")?.parse()?
            }
            "--max-penalty" => {
                max_penalty = args
                    .next()
                    .ok_or("--max-penalty requires a value")?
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
            "--batch-size" => {
                batch_size = args
                    .next()
                    .ok_or("--batch-size requires a value")?
                    .parse()?
            }
            "--top-print" => {
                top_print = args.next().ok_or("--top-print requires a value")?.parse()?
            }
            s if s.starts_with("--") => return Err(format!("unknown option: {s}").into()),
            _ => positional.push(arg),
        }
    }

    if chunk_size == 0 {
        return Err("--chunk-size must be greater than zero".into());
    }
    if batch_size == 0 {
        return Err("--batch-size must be greater than zero".into());
    }
    if max_bonus < 0 {
        return Err("--max-bonus must be non-negative".into());
    }
    if max_penalty < 0 {
        return Err("--max-penalty must be non-negative".into());
    }
    if !step_cap.is_finite() || step_cap < 0.0 {
        return Err("--step-cap must be a non-negative finite number".into());
    }
    if !margin.is_finite() || margin < 0.0 {
        return Err("--margin must be a non-negative finite number".into());
    }
    if !min_abs_delta.is_finite() || min_abs_delta < 0.0 {
        return Err("--min-abs-delta must be a non-negative finite number".into());
    }
    if !l2_decay.is_finite() || !(0.0..=1.0).contains(&l2_decay) {
        return Err("--l2-decay must be between 0.0 and 1.0".into());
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
        init_lex,
        keep_init,
        epochs,
        step_cap,
        margin,
        max_bonus,
        max_penalty,
        min_updates,
        min_abs_delta,
        l2_decay,
        max_entries,
        min_margin,
        chunk_size,
        batch_size,
        top_print,
    })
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

fn is_pure_hiragana(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| ('\u{3041}'..='\u{3096}').contains(&c) || matches!(c, 'ー' | 'ゝ' | 'ゞ'))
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

fn is_person_node(is_person_name: &[bool], lid: u16, rid: u16) -> bool {
    is_person_name.get(lid as usize).copied().unwrap_or(false)
        || is_person_name.get(rid as usize).copied().unwrap_or(false)
}

fn xorshift64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn chunk_seed(epoch: usize, chunk: usize) -> u64 {
    let mut state = 0x9E37_79B9_7F4A_7C15u64
        ^ (epoch as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9)
        ^ (chunk as u64).wrapping_mul(0x94D0_49BB_1331_11EB);
    xorshift64(&mut state) | 1
}

fn shuffle<T>(items: &mut [T], seed: u64) {
    let mut state = seed | 1;
    for i in (1..items.len()).rev() {
        let j = (xorshift64(&mut state) as usize) % (i + 1);
        items.swap(i, j);
    }
}

fn parse_train_line(line: &str, min_margin: i32) -> Option<(String, String)> {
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
    Some((reading.to_string(), gold.to_string()))
}

#[derive(Debug, Clone)]
struct TrainLine {
    reading: String,
    gold: String,
    weight: f64,
}

enum ReadOutcome {
    Eof,
    Filtered,
    Line(TrainLine),
}

struct InputReader {
    reader: BufReader<File>,
    weight: f64,
    max_lines: usize,
    taken: usize,
    size: u64,
    exhausted: bool,
    raw: String,
}

impl InputReader {
    fn open(spec: &InputSpec) -> std::io::Result<Self> {
        let file = File::open(&spec.path)?;
        let size = file.metadata()?.len().max(1);
        Ok(Self {
            reader: BufReader::new(file),
            weight: spec.weight,
            max_lines: spec.max_lines,
            taken: 0,
            size,
            exhausted: false,
            raw: String::new(),
        })
    }

    fn read_one(&mut self, min_margin: i32) -> std::io::Result<ReadOutcome> {
        loop {
            if self.exhausted {
                return Ok(ReadOutcome::Eof);
            }
            if self.max_lines != 0 && self.taken >= self.max_lines {
                self.exhausted = true;
                return Ok(ReadOutcome::Eof);
            }
            self.raw.clear();
            if self.reader.read_line(&mut self.raw)? == 0 {
                self.exhausted = true;
                return Ok(ReadOutcome::Eof);
            }
            let raw = self.raw.trim_end_matches(['\r', '\n']);
            if raw.trim().is_empty() || raw.starts_with('#') {
                continue;
            }
            self.taken += 1;
            return Ok(match parse_train_line(raw, min_margin) {
                Some((reading, gold)) => ReadOutcome::Line(TrainLine {
                    reading,
                    gold,
                    weight: self.weight,
                }),
                None => ReadOutcome::Filtered,
            });
        }
    }

    fn read_n(
        &mut self,
        want: usize,
        min_margin: i32,
        out: &mut Vec<TrainLine>,
    ) -> std::io::Result<usize> {
        let mut consumed = 0usize;
        while consumed < want {
            match self.read_one(min_margin)? {
                ReadOutcome::Eof => break,
                ReadOutcome::Filtered => consumed += 1,
                ReadOutcome::Line(line) => {
                    out.push(line);
                    consumed += 1;
                }
            }
        }
        Ok(consumed)
    }
}

fn allocate_quotas(sizes: &[u64], active: &[bool], chunk_size: usize, offset: usize) -> Vec<usize> {
    let mut quotas = vec![0usize; sizes.len()];
    let active_indices: Vec<usize> = active
        .iter()
        .enumerate()
        .filter_map(|(idx, &is_active)| is_active.then_some(idx))
        .collect();
    if active_indices.is_empty() {
        return quotas;
    }
    if chunk_size <= active_indices.len() {
        let mut idx = offset % active_indices.len();
        for _ in 0..chunk_size {
            quotas[active_indices[idx]] = 1;
            idx = (idx + 1) % active_indices.len();
        }
        return quotas;
    }
    for &idx in &active_indices {
        quotas[idx] = 1;
    }
    let remaining = chunk_size - active_indices.len();
    let total_size: u128 = active_indices
        .iter()
        .map(|&idx| u128::from(sizes[idx]))
        .sum::<u128>()
        .max(1);
    let mut fractions: Vec<(u128, usize)> = Vec::with_capacity(active_indices.len());
    let mut distributed = 0usize;
    for &idx in &active_indices {
        let exact = (remaining as u128) * u128::from(sizes[idx]);
        let q = (exact / total_size) as usize;
        quotas[idx] += q;
        distributed += q;
        fractions.push((exact % total_size, idx));
    }
    let leftover = remaining - distributed;
    fractions.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    for &(_, idx) in fractions.iter().take(leftover) {
        quotas[idx] += 1;
    }
    quotas
}

fn read_chunk(
    readers: &mut [InputReader],
    chunk_size: usize,
    chunk_index: usize,
    min_margin: i32,
) -> std::io::Result<Vec<TrainLine>> {
    let sizes: Vec<u64> = readers.iter().map(|reader| reader.size).collect();
    let active: Vec<bool> = readers.iter().map(|reader| !reader.exhausted).collect();
    let quotas = allocate_quotas(&sizes, &active, chunk_size, chunk_index);
    let mut out = Vec::new();
    let mut deficit = 0usize;
    for (reader, &quota) in readers.iter_mut().zip(quotas.iter()) {
        if quota == 0 && deficit == 0 {
            continue;
        }
        let want = quota + deficit;
        let consumed = reader.read_n(want, min_margin, &mut out)?;
        deficit = want - consumed;
    }
    while deficit > 0 {
        let mut progressed = false;
        for reader in readers.iter_mut() {
            if deficit == 0 {
                break;
            }
            let consumed = reader.read_n(1, min_margin, &mut out)?;
            if consumed > 0 {
                deficit -= consumed;
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }
    Ok(out)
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

#[derive(Debug, Clone, Copy)]
struct LexWeight {
    id1: u32,
    id2: u32,
    delta: f32,
    sum: f64,
    last: u64,
    updates: u32,
}

#[derive(Debug, Clone)]
struct Pair {
    hash: u64,
    t1: u8,
    s1: String,
    t2: u8,
    s2: String,
}

struct InitLex {
    deltas: FxHashMap<u64, i32>,
    ids: FxHashMap<u64, (u32, u32)>,
}

fn load_init_lex(
    path: &str,
    interner: &mut StemInterner,
) -> Result<InitLex, Box<dyn std::error::Error>> {
    let reader = BufReader::new(File::open(path)?);
    let mut deltas: FxHashMap<u64, i32> = FxHashMap::default();
    let mut ids: FxHashMap<u64, (u32, u32)> = FxHashMap::default();
    for (idx, line) in reader.lines().enumerate() {
        let line = line?;
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let mut cols = line.split('\t');
        let (Some(c0), Some(c1), Some(c2), Some(c3), Some(c4)) = (
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
        ) else {
            return Err(format!("init-lex line {}: expected 5 columns", idx + 1).into());
        };
        let tag1 = parse_tag(c0).map_err(|e| format!("init-lex line {}: {e}", idx + 1))?;
        let stem1 = c1.trim();
        let tag2 = parse_tag(c2).map_err(|e| format!("init-lex line {}: {e}", idx + 1))?;
        let stem2 = c3.trim();
        let delta: i32 = c4
            .trim()
            .parse()
            .map_err(|_| format!("init-lex line {}: invalid cost_delta", idx + 1))?;
        let hash = lex_pair_hash(tag1, stem1, tag2, stem2);
        let id1 = interner.intern(tag1, stem1);
        let id2 = interner.intern(tag2, stem2);
        deltas.insert(hash, delta);
        ids.insert(hash, (id1, id2));
    }
    Ok(InitLex { deltas, ids })
}

fn build_pos_info(dict: &Dictionary) -> (Vec<u8>, Vec<bool>, Vec<bool>, Vec<u8>) {
    let pos_count = dict.pos_count();
    let mut lex_tags = vec![LEX_TAG_IGNORE; pos_count];
    let mut is_person_name = vec![false; pos_count];
    let mut is_functional_pos_id = vec![false; pos_count];
    let mut major_pos_id = vec![0u8; pos_count];
    let mut major_map: FxHashMap<&str, u8> = FxHashMap::default();
    for id in 0..pos_count {
        let pid = id as u16;
        let name = dict.pos_name(pid);
        lex_tags[id] = lex_pos_tag(dict.pos_class(pid), name);
        is_person_name[id] = name.starts_with("名詞,固有名詞,人名");
        is_functional_pos_id[id] = is_functional_pos(dict, pid);
        let major = name.split(',').next().unwrap_or("");
        let next_id = major_map.len() as u8;
        let mid = *major_map.entry(major).or_insert(next_id);
        major_pos_id[id] = mid;
    }
    (lex_tags, is_person_name, is_functional_pos_id, major_pos_id)
}

struct TrainLexScorer<'a> {
    init_map: Option<&'a FxHashMap<u64, i32>>,
    weights: &'a FxHashMap<u64, LexWeight>,
}

impl LexScorer for TrainLexScorer<'_> {
    fn score_hash(&self, hash: u64) -> i32 {
        let init = self
            .init_map
            .and_then(|map| map.get(&hash))
            .copied()
            .unwrap_or(0);
        let delta = self
            .weights
            .get(&hash)
            .map_or(0, |weight| weight.delta.round() as i32);
        init.saturating_add(delta)
    }
}

struct TrainContext<'a> {
    dict: &'a Dictionary,
    connector: &'a Connector,
    lattice_opts: &'a LatticeOptions,
    lex_tags: &'a [u8],
    is_person_name: &'a [bool],
    is_functional_pos_id: &'a [bool],
    major_pos_id: &'a [u8],
    init_map: Option<&'a FxHashMap<u64, i32>>,
    weights: &'a FxHashMap<u64, LexWeight>,
    margin: f64,
    step_cap: f64,
}

enum BatchOutcome {
    Oov,
    Correct {
        ortho_spans_skipped: u32,
    },
    Update {
        gold_only: Vec<Pair>,
        pred_only: Vec<Pair>,
        tau: f64,
        ortho_spans_skipped: u32,
    },
}

struct TrainScratch {
    ws: LexTrainWorkspace,
    pred_nodes: Vec<DecodedNode>,
    gold_nodes: Vec<DecodedNode>,
    pred_surfaces: Vec<String>,
    gold_surfaces: Vec<String>,
    pred_surface: String,
    pred_buf: String,
    gold_buf: String,
    pred_mark: Vec<bool>,
    gold_mark: Vec<bool>,
    gold_set: FxHashMap<u64, Pair>,
    pred_set: FxHashMap<u64, Pair>,
}

impl TrainScratch {
    fn new() -> Self {
        Self {
            ws: LexTrainWorkspace::new(),
            pred_nodes: Vec::new(),
            gold_nodes: Vec::new(),
            pred_surfaces: Vec::new(),
            gold_surfaces: Vec::new(),
            pred_surface: String::new(),
            pred_buf: String::new(),
            gold_buf: String::new(),
            pred_mark: Vec::new(),
            gold_mark: Vec::new(),
            gold_set: FxHashMap::default(),
            pred_set: FxHashMap::default(),
        }
    }
}

fn insert_pair(out: &mut FxHashMap<u64, Pair>, t1: u8, s1: &str, t2: u8, s2: &str) {
    let hash = lex_pair_hash(t1, s1, t2, s2);
    out.entry(hash).or_insert_with(|| Pair {
        hash,
        t1,
        s1: s1.to_string(),
        t2,
        s2: s2.to_string(),
    });
}

fn collect_pairs(
    nodes: &[DecodedNode],
    surfaces: &[String],
    marks: &[bool],
    lex_tags: &[u8],
    is_person_name: &[bool],
    out: &mut FxHashMap<u64, Pair>,
) {
    out.clear();
    let mut prev: Option<(u8, &str, usize)> = None;
    let mut prev_non_adv: Option<(u8, &str, usize)> = None;
    for (idx, node) in nodes.iter().enumerate() {
        let tag = lex_tags
            .get(node.lid as usize)
            .copied()
            .unwrap_or(LEX_TAG_IGNORE);
        if tag == LEX_TAG_IGNORE {
            continue;
        }
        if is_person_node(is_person_name, node.lid, node.rid) {
            prev = None;
            prev_non_adv = None;
            continue;
        }
        let stem = lex_stem(tag, &surfaces[idx]);
        if is_tanaka_archaic_stem(stem) {
            prev = None;
            prev_non_adv = None;
            continue;
        }
        if let Some((ptag, pstem, pidx)) = prev {
            if marks.get(pidx).copied().unwrap_or(false) || marks.get(idx).copied().unwrap_or(false)
            {
                insert_pair(out, ptag, pstem, tag, stem);
            }
            if ptag == LEX_TAG_ADV
                && let Some((natag, nastem, naidx)) = prev_non_adv
                && (marks.get(naidx).copied().unwrap_or(false)
                    || marks.get(idx).copied().unwrap_or(false))
            {
                insert_pair(out, natag, nastem, tag, stem);
            }
        }
        if tag != LEX_TAG_ADV {
            prev_non_adv = Some((tag, stem, idx));
        }
        prev = Some((tag, stem, idx));
    }
}

fn evaluate(ctx: &TrainContext<'_>, line: &TrainLine, scratch: &mut TrainScratch) -> BatchOutcome {
    let scorer = TrainLexScorer {
        init_map: ctx.init_map,
        weights: ctx.weights,
    };
    let Some(pred_cost) = scratch.ws.best_path_with_scorer(
        ctx.dict,
        ctx.connector,
        ctx.lattice_opts,
        ctx.lex_tags,
        &line.reading,
        &scorer,
        &mut scratch.pred_nodes,
    ) else {
        return BatchOutcome::Oov;
    };

    scratch.pred_surfaces.clear();
    scratch.pred_surface.clear();
    for node in &scratch.pred_nodes {
        let surf = scratch.ws.surface_of(node);
        scratch.pred_surface.push_str(surf);
        scratch.pred_surfaces.push(surf.to_string());
    }
    if scratch.pred_surface == line.gold {
        return BatchOutcome::Correct {
            ortho_spans_skipped: 0,
        };
    }

    let Some(gold_base_cost) = scratch.ws.forced_align(
        ctx.dict,
        ctx.connector,
        &line.reading,
        &line.gold,
        &mut scratch.gold_nodes,
    ) else {
        return BatchOutcome::Oov;
    };
    let gold_lex = scratch
        .ws
        .path_lex_bonus(&scratch.gold_nodes, ctx.lex_tags, &scorer);
    let gold_total_cost = gold_base_cost.saturating_add(gold_lex);

    scratch.gold_surfaces.clear();
    for node in &scratch.gold_nodes {
        scratch
            .gold_surfaces
            .push(scratch.ws.surface_of(node).to_string());
    }

    let pred_len = scratch.pred_nodes.len();
    let gold_len = scratch.gold_nodes.len();
    scratch.pred_mark.clear();
    scratch.pred_mark.resize(pred_len, false);
    scratch.gold_mark.clear();
    scratch.gold_mark.resize(gold_len, false);

    let mut ortho_spans_skipped = 0u32;
    let mut pi = 0usize;
    let mut gi = 0usize;
    while pi < pred_len && gi < gold_len {
        let pred_node = scratch.pred_nodes[pi];
        let gold_node = scratch.gold_nodes[gi];
        let same = pred_node.begin == gold_node.begin
            && pred_node.end == gold_node.end
            && pred_node.lid == gold_node.lid
            && pred_node.rid == gold_node.rid
            && pred_node.wcost == gold_node.wcost
            && scratch.pred_surfaces[pi] == scratch.gold_surfaces[gi];
        if same {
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
                if pi >= pred_len {
                    break;
                }
                pred_end = scratch.pred_nodes[pi].end;
                pi += 1;
            } else {
                if gi >= gold_len {
                    break;
                }
                gold_end = scratch.gold_nodes[gi].end;
                gi += 1;
            }
        }
        if pred_end != gold_end {
            break;
        }

        let mut has_person = false;
        for node in &scratch.pred_nodes[pred_start..pi] {
            has_person |= is_person_node(ctx.is_person_name, node.lid, node.rid);
        }
        for node in &scratch.gold_nodes[gold_start..gi] {
            has_person |= is_person_node(ctx.is_person_name, node.lid, node.rid);
        }
        if has_person {
            ortho_spans_skipped += 1;
            continue;
        }

        scratch.pred_buf.clear();
        for surf in &scratch.pred_surfaces[pred_start..pi] {
            scratch.pred_buf.push_str(surf);
        }
        scratch.gold_buf.clear();
        for surf in &scratch.gold_surfaces[gold_start..gi] {
            scratch.gold_buf.push_str(surf);
        }

        if is_tanaka_kanji_mixed(&scratch.pred_buf, &scratch.gold_buf) {
            ortho_spans_skipped += 1;
            continue;
        }

        if is_pure_hiragana(&scratch.pred_buf) {
            let functional = is_tanaka_kanji_functional(&scratch.gold_buf)
                || scratch.pred_nodes[pred_start..pi].iter().all(|node| {
                    ctx.is_functional_pos_id
                        .get(node.lid as usize)
                        .copied()
                        .unwrap_or(false)
                });
            if functional {
                ortho_spans_skipped += 1;
                continue;
            }
        }

        if is_pure_hiragana(&scratch.gold_buf)
            && !has_katakana(&scratch.pred_buf)
            && ctx
                .major_pos_id
                .get(scratch.pred_nodes[pred_start].lid as usize)
                == ctx
                    .major_pos_id
                    .get(scratch.gold_nodes[gold_start].lid as usize)
        {
            ortho_spans_skipped += 1;
            continue;
        }

        scratch.pred_mark[pred_start..pi].fill(true);
        scratch.gold_mark[gold_start..gi].fill(true);
    }

    collect_pairs(
        &scratch.pred_nodes,
        &scratch.pred_surfaces,
        &scratch.pred_mark,
        ctx.lex_tags,
        ctx.is_person_name,
        &mut scratch.pred_set,
    );
    collect_pairs(
        &scratch.gold_nodes,
        &scratch.gold_surfaces,
        &scratch.gold_mark,
        ctx.lex_tags,
        ctx.is_person_name,
        &mut scratch.gold_set,
    );

    let mut gold_only: Vec<Pair> = Vec::new();
    for (&hash, pair) in &scratch.gold_set {
        if !scratch.pred_set.contains_key(&hash) {
            gold_only.push(pair.clone());
        }
    }
    let mut pred_only: Vec<Pair> = Vec::new();
    for (&hash, pair) in &scratch.pred_set {
        if !scratch.gold_set.contains_key(&hash) {
            pred_only.push(pair.clone());
        }
    }
    if gold_only.is_empty() && pred_only.is_empty() {
        return BatchOutcome::Correct {
            ortho_spans_skipped,
        };
    }
    gold_only.sort_unstable_by_key(|pair| pair.hash);
    pred_only.sort_unstable_by_key(|pair| pair.hash);

    let loss = f64::from(gold_total_cost.saturating_sub(pred_cost).max(0)) + ctx.margin;
    let denom = (gold_only.len() + pred_only.len()) as f64;
    let tau = (loss / denom.max(1.0)).min(ctx.step_cap) * line.weight;
    BatchOutcome::Update {
        gold_only,
        pred_only,
        tau,
        ortho_spans_skipped,
    }
}

struct UpdateConfig<'a> {
    init_map: Option<&'a FxHashMap<u64, i32>>,
    max_bonus: i32,
    max_penalty: i32,
}

fn clamp_delta(delta: f32, init: i32, max_bonus: i32, max_penalty: i32) -> f32 {
    let init = init as f32;
    delta.clamp(-(max_bonus as f32) - init, (max_penalty as f32) - init)
}

fn apply_weight(
    weights: &mut FxHashMap<u64, LexWeight>,
    interner: &mut StemInterner,
    pair: &Pair,
    cfg: &UpdateConfig<'_>,
    step: u64,
    signed_tau: f32,
) {
    let init = cfg
        .init_map
        .and_then(|map| map.get(&pair.hash))
        .copied()
        .unwrap_or(0);
    let id1 = interner.intern(pair.t1, &pair.s1);
    let id2 = interner.intern(pair.t2, &pair.s2);
    let weight = weights.entry(pair.hash).or_insert(LexWeight {
        id1,
        id2,
        delta: 0.0,
        sum: 0.0,
        last: 0,
        updates: 0,
    });
    weight.sum += f64::from(weight.delta) * (step - weight.last) as f64;
    weight.last = step;
    weight.delta = clamp_delta(
        weight.delta + signed_tau,
        init,
        cfg.max_bonus,
        cfg.max_penalty,
    );
    weight.updates += 1;
}

fn lexb_capacity(count: usize) -> usize {
    let mut capacity = 16usize;
    while count * 10 > capacity * 6 {
        capacity *= 2;
    }
    capacity
}

struct Export {
    t1: u8,
    s1: String,
    t2: u8,
    s2: String,
    value: i32,
    updates: u32,
    rank: f64,
}

fn collect_exports(
    weights: &FxHashMap<u64, LexWeight>,
    interner: &StemInterner,
    opts: &Options,
    init: Option<&InitLex>,
    total_steps: u64,
) -> Vec<Export> {
    let max_bonus = opts.max_bonus as f64;
    let max_penalty = opts.max_penalty as f64;
    let mut exported: Vec<Export> = Vec::new();

    for (&hash, weight) in weights {
        if weight.updates < opts.min_updates {
            continue;
        }
        let avg = (weight.sum + f64::from(weight.delta) * (total_steps - weight.last) as f64)
            / total_steps as f64;
        let init_delta = init
            .and_then(|init| init.deltas.get(&hash))
            .copied()
            .unwrap_or(0);
        let final_val = (f64::from(init_delta) + avg).clamp(-max_bonus, max_penalty);
        if final_val.abs() < opts.min_abs_delta {
            continue;
        }
        let value = final_val.round() as i32;
        if value == 0 {
            continue;
        }
        let Some((t1, s1)) = interner.stems.get(weight.id1 as usize) else {
            continue;
        };
        let Some((t2, s2)) = interner.stems.get(weight.id2 as usize) else {
            continue;
        };
        exported.push(Export {
            t1: *t1,
            s1: s1.clone(),
            t2: *t2,
            s2: s2.clone(),
            value,
            updates: weight.updates,
            rank: final_val.abs() * (1.0 + f64::from(weight.updates)).ln(),
        });
    }

    if opts.keep_init
        && let Some(init) = init
    {
        for (&hash, &init_delta) in &init.deltas {
            if weights.get(&hash).is_some_and(|weight| weight.updates > 0) {
                continue;
            }
            if f64::from(init_delta).abs() < opts.min_abs_delta {
                continue;
            }
            let final_val = f64::from(init_delta).clamp(-max_bonus, max_penalty);
            let value = final_val.round() as i32;
            if value == 0 {
                continue;
            }
            let Some(&(id1, id2)) = init.ids.get(&hash) else {
                continue;
            };
            let Some((t1, s1)) = interner.stems.get(id1 as usize) else {
                continue;
            };
            let Some((t2, s2)) = interner.stems.get(id2 as usize) else {
                continue;
            };
            exported.push(Export {
                t1: *t1,
                s1: s1.clone(),
                t2: *t2,
                s2: s2.clone(),
                value,
                updates: 0,
                rank: 0.0,
            });
        }
    }

    if opts.max_entries > 0 && exported.len() > opts.max_entries {
        exported.sort_by(|a, b| {
            b.rank
                .total_cmp(&a.rank)
                .then_with(|| a.t1.cmp(&b.t1))
                .then_with(|| a.s1.cmp(&b.s1))
                .then_with(|| a.t2.cmp(&b.t2))
                .then_with(|| a.s2.cmp(&b.s2))
        });
        exported.truncate(opts.max_entries);
    }
    exported
}

fn print_summary(
    aligned: usize,
    correct: usize,
    updates: usize,
    oov_skipped: usize,
    ortho_skipped: usize,
    exported: &[Export],
    unique_stems: usize,
) {
    let capacity = lexb_capacity(exported.len());
    let lexb_size_mib = (12 + capacity * 6) as f64 / (1024.0 * 1024.0);
    println!(
        "summary: aligned={aligned} correct={correct} updates={updates} oov_skipped={oov_skipped} \
         ortho_skipped={ortho_skipped} exported={} unique_stems={unique_stems} \
         lexb_capacity={capacity} lexb_size_mib={lexb_size_mib:.2}",
        exported.len()
    );
}

fn print_top(exported: &[Export], top_print: usize) {
    if top_print == 0 {
        return;
    }
    let mut ranked: Vec<&Export> = exported.iter().collect();
    ranked.sort_by(|a, b| {
        b.rank
            .total_cmp(&a.rank)
            .then_with(|| a.t1.cmp(&b.t1))
            .then_with(|| a.s1.cmp(&b.s1))
            .then_with(|| a.t2.cmp(&b.t2))
            .then_with(|| a.s2.cmp(&b.s2))
    });
    println!("\n--- Top {top_print} bonuses (negative) ---");
    for entry in ranked
        .iter()
        .filter(|entry| entry.value < 0)
        .take(top_print)
    {
        println!(
            "{:>6}  (updates={:>4})  {}\t{}\t{}\t{}",
            entry.value,
            entry.updates,
            tag_char(entry.t1),
            entry.s1,
            tag_char(entry.t2),
            entry.s2
        );
    }
    println!("--- Top {top_print} penalties (positive) ---");
    for entry in ranked
        .iter()
        .filter(|entry| entry.value > 0)
        .take(top_print)
    {
        println!(
            "{:>6}  (updates={:>4})  {}\t{}\t{}\t{}",
            entry.value,
            entry.updates,
            tag_char(entry.t1),
            entry.s1,
            tag_char(entry.t2),
            entry.s2
        );
    }
}

fn train_with_dict(dict: &Dictionary, opts: &Options) -> Result<(), Box<dyn std::error::Error>> {
    let connector = Connector::new(dict, PARTICLE_OMISSION_BONUS);
    let lattice_opts = LatticeOptions::for_dictionary(dict);
    let (lex_tags, is_person_name, is_functional_pos_id, major_pos_id) = build_pos_info(dict);

    let mut interner = StemInterner::new();
    let init = match &opts.init_lex {
        Some(path) => Some(load_init_lex(path, &mut interner)?),
        None => None,
    };
    let update_cfg = UpdateConfig {
        init_map: init.as_ref().map(|init| &init.deltas),
        max_bonus: opts.max_bonus,
        max_penalty: opts.max_penalty,
    };

    let mut weights: FxHashMap<u64, LexWeight> = FxHashMap::default();
    let mut step = 0u64;
    let mut aligned = 0usize;
    let mut correct = 0usize;
    let mut updates_applied = 0usize;
    let mut oov_skipped = 0usize;
    let mut ortho_skipped = 0usize;

    for epoch in 0..opts.epochs {
        let mut readers: Vec<InputReader> = opts
            .inputs
            .iter()
            .map(InputReader::open)
            .collect::<std::io::Result<_>>()?;
        let mut chunk_index = 0usize;
        while readers.iter().any(|reader| !reader.exhausted) {
            let mut chunk =
                read_chunk(&mut readers, opts.chunk_size, chunk_index, opts.min_margin)?;
            if chunk.is_empty() {
                chunk_index += 1;
                continue;
            }
            shuffle(&mut chunk, chunk_seed(epoch, chunk_index));
            for batch in chunk.chunks(opts.batch_size) {
                let outcomes: Vec<BatchOutcome> = {
                    let ctx = TrainContext {
                        dict,
                        connector: &connector,
                        lattice_opts: &lattice_opts,
                        lex_tags: &lex_tags,
                        is_person_name: &is_person_name,
                        is_functional_pos_id: &is_functional_pos_id,
                        major_pos_id: &major_pos_id,
                        init_map: init.as_ref().map(|init| &init.deltas),
                        weights: &weights,
                        margin: opts.margin,
                        step_cap: opts.step_cap,
                    };
                    batch
                        .par_iter()
                        .map_init(TrainScratch::new, |scratch, line| {
                            evaluate(&ctx, line, scratch)
                        })
                        .collect()
                };
                for outcome in outcomes {
                    match outcome {
                        BatchOutcome::Oov => oov_skipped += 1,
                        BatchOutcome::Correct {
                            ortho_spans_skipped,
                        } => {
                            ortho_skipped += ortho_spans_skipped as usize;
                            correct += 1;
                            aligned += 1;
                            step += 1;
                        }
                        BatchOutcome::Update {
                            gold_only,
                            pred_only,
                            tau,
                            ortho_spans_skipped,
                        } => {
                            ortho_skipped += ortho_spans_skipped as usize;
                            let tau = tau as f32;
                            for pair in &gold_only {
                                apply_weight(
                                    &mut weights,
                                    &mut interner,
                                    pair,
                                    &update_cfg,
                                    step,
                                    -tau,
                                );
                            }
                            for pair in &pred_only {
                                apply_weight(
                                    &mut weights,
                                    &mut interner,
                                    pair,
                                    &update_cfg,
                                    step,
                                    tau,
                                );
                            }
                            updates_applied += 1;
                            aligned += 1;
                            step += 1;
                        }
                    }
                }
            }
            chunk_index += 1;
        }

        if opts.l2_decay < 1.0 {
            let decay = opts.l2_decay as f32;
            for weight in weights.values_mut() {
                weight.sum += f64::from(weight.delta) * (step - weight.last) as f64;
                weight.last = step;
                weight.delta *= decay;
            }
        }
        eprintln!(
            "epoch {}/{}: aligned={aligned} updates={updates_applied} oov_skipped={oov_skipped}",
            epoch + 1,
            opts.epochs
        );
    }

    let total_steps = step.max(1);
    let mut exported = collect_exports(&weights, &interner, opts, init.as_ref(), total_steps);

    print_summary(
        aligned,
        correct,
        updates_applied,
        oov_skipped,
        ortho_skipped,
        &exported,
        interner.stems.len(),
    );
    print_top(&exported, opts.top_print);

    exported.sort_by(|a, b| {
        a.t1.cmp(&b.t1)
            .then_with(|| a.s1.cmp(&b.s1))
            .then_with(|| a.t2.cmp(&b.t2))
            .then_with(|| a.s2.cmp(&b.s2))
    });

    {
        let mut writer = BufWriter::new(File::create(&opts.out)?);
        for entry in &exported {
            writeln!(
                writer,
                "{}\t{}\t{}\t{}\t{}",
                tag_char(entry.t1),
                entry.s1,
                tag_char(entry.t2),
                entry.s2,
                entry.value
            )?;
        }
        writer.flush()?;
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let opts = parse_args()?;
    let dict = Dictionary::open(Path::new(&opts.dict))?;
    train_with_dict(&dict, &opts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_core::engine::{Engine, EngineConfig};
    use ime_dict::lex::parse_lex_bigrams_tsv;
    use ime_dict::{ConnectionMatrix, DictionaryBuilder, RawEntry};

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|s| (*s).to_string()).collect()
    }

    fn default_opts() -> Options {
        Options {
            dict: "dict.dic".to_string(),
            inputs: Vec::new(),
            out: "out.tsv".to_string(),
            init_lex: None,
            keep_init: false,
            epochs: 2,
            step_cap: 120.0,
            margin: 400.0,
            max_bonus: 1800,
            max_penalty: 800,
            min_updates: 2,
            min_abs_delta: 48.0,
            l2_decay: 0.95,
            max_entries: 629_000,
            min_margin: 0,
            chunk_size: 65_536,
            batch_size: 512,
            top_print: 30,
        }
    }

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("ime_lexb_{}_{}.tsv", std::process::id(), name))
    }

    #[test]
    fn input_spec_parses_all_forms() {
        let plain = parse_input_spec("corpus.tsv").unwrap();
        assert_eq!(plain.path, "corpus.tsv");
        assert_eq!(plain.weight, 1.0);
        assert_eq!(plain.max_lines, 0);

        let weighted = parse_input_spec("corpus.tsv:2.5").unwrap();
        assert_eq!(weighted.weight, 2.5);
        assert_eq!(weighted.max_lines, 0);

        let limited = parse_input_spec("corpus.tsv:2.5:100").unwrap();
        assert_eq!(limited.path, "corpus.tsv");
        assert_eq!(limited.weight, 2.5);
        assert_eq!(limited.max_lines, 100);

        assert!(parse_input_spec("").is_err());
        assert!(parse_input_spec(":1.0").is_err());
        assert!(parse_input_spec("wiki.tsv:abc").is_err());
        assert!(parse_input_spec("wiki.tsv:1.0:abc").is_err());
        assert!(parse_input_spec("wiki.tsv:1.0:2:3").is_err());
        assert!(parse_input_spec("wiki.tsv:-1.0").is_err());
    }

    #[test]
    fn cli_parses_legacy_and_repeated_inputs() {
        let opts = parse_args_from(args(&[
            "dict.dic",
            "legacy.tsv",
            "--out",
            "out.tsv",
            "--input",
            "weighted.tsv:2.5:100",
            "--input",
            "plain.tsv",
            "--init-lex",
            "prior.tsv",
            "--keep-init",
            "--epochs",
            "3",
            "--step-cap",
            "250.0",
            "--margin",
            "300.0",
            "--max-bonus",
            "1500",
            "--max-penalty",
            "700",
            "--min-updates",
            "4",
            "--min-abs-delta",
            "32.0",
            "--l2-decay",
            "0.9",
            "--max-entries",
            "1000",
            "--min-margin",
            "-3",
            "--chunk-size",
            "1024",
            "--batch-size",
            "64",
            "--top-print",
            "5",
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
        assert_eq!(opts.init_lex.as_deref(), Some("prior.tsv"));
        assert!(opts.keep_init);
        assert_eq!(opts.epochs, 3);
        assert_eq!(opts.step_cap, 250.0);
        assert_eq!(opts.margin, 300.0);
        assert_eq!(opts.max_bonus, 1500);
        assert_eq!(opts.max_penalty, 700);
        assert_eq!(opts.min_updates, 4);
        assert_eq!(opts.min_abs_delta, 32.0);
        assert_eq!(opts.l2_decay, 0.9);
        assert_eq!(opts.max_entries, 1000);
        assert_eq!(opts.min_margin, -3);
        assert_eq!(opts.chunk_size, 1024);
        assert_eq!(opts.batch_size, 64);
        assert_eq!(opts.top_print, 5);
    }

    #[test]
    fn invalid_cli_arguments_are_rejected() {
        let base = ["dict.dic", "--out", "out.tsv", "--input", "train.tsv"];
        let with = |extra: &[&str]| {
            let mut values: Vec<&str> = base.to_vec();
            values.extend_from_slice(extra);
            parse_args_from(args(&values)).err().map(|e| e.to_string())
        };
        assert!(with(&["--chunk-size", "0"]).unwrap().contains("chunk-size"));
        assert!(with(&["--batch-size", "0"]).unwrap().contains("batch-size"));
        assert!(with(&["--max-bonus", "-1"]).unwrap().contains("max-bonus"));
        assert!(
            with(&["--max-penalty", "-1"])
                .unwrap()
                .contains("max-penalty")
        );
        assert!(
            with(&["--unknown-option"])
                .unwrap()
                .contains("unknown option")
        );
        assert!(
            parse_args_from(args(&["dict.dic", "--out", "out.tsv"]))
                .err()
                .expect("missing input")
                .to_string()
                .contains("--input")
        );
        assert!(
            parse_args_from(args(&["dict.dic", "--input", "train.tsv"]))
                .err()
                .expect("missing out")
                .to_string()
                .contains("--out")
        );
    }

    #[test]
    fn delta_clamp_is_asymmetric_and_accounts_for_init() {
        assert_eq!(clamp_delta(-9_000.0, 0, 1800, 800), -1800.0);
        assert_eq!(clamp_delta(9_000.0, 0, 1800, 800), 800.0);
        assert_eq!(clamp_delta(-9_000.0, -600, 1800, 800), -1200.0);
        assert_eq!(clamp_delta(9_000.0, 600, 1800, 800), 200.0);
        assert_eq!(clamp_delta(-9_000.0, 600, 1800, 800), -2400.0);
        assert_eq!(clamp_delta(9_000.0, -600, 1800, 800), 1400.0);
        // Values inside the combined bounds are left untouched.
        assert_eq!(clamp_delta(-100.0, 50, 1800, 800), -100.0);
    }

    #[test]
    fn export_clamps_init_plus_average_to_asymmetric_bounds() {
        let mut interner = StemInterner::new();
        let id1 = interner.intern(LEX_TAG_NOUN, "雨");
        let id2 = interner.intern(LEX_TAG_VERB, "降");
        let hash = lex_pair_hash(LEX_TAG_NOUN, "雨", LEX_TAG_VERB, "降");

        let run = |init_delta: i32, delta: f32| {
            let mut deltas = FxHashMap::default();
            deltas.insert(hash, init_delta);
            let mut ids = FxHashMap::default();
            ids.insert(hash, (id1, id2));
            let init = InitLex { deltas, ids };
            let mut weights = FxHashMap::default();
            weights.insert(
                hash,
                LexWeight {
                    id1,
                    id2,
                    delta,
                    sum: 0.0,
                    last: 0,
                    updates: 5,
                },
            );
            let mut opts = default_opts();
            opts.min_updates = 1;
            let exported = collect_exports(&weights, &interner, &opts, Some(&init), 10);
            exported
                .iter()
                .find(|entry| entry.s1 == "雨" && entry.s2 == "降")
                .expect("exported pair")
                .value
        };

        // init -600 + avg -5000 is clamped to -max_bonus.
        assert_eq!(run(-600, -5_000.0), -1800);
        // init +600 + avg +5000 is clamped to +max_penalty.
        assert_eq!(run(600, 5_000.0), 800);
    }

    #[test]
    fn proportional_interleave_reads_every_line_once() {
        let path_a = temp_path("interleave_a");
        let path_b = temp_path("interleave_b");
        let mut text_a = String::new();
        for i in 0..7 {
            text_a.push_str(&format!("あめ{i}\t雨{i}\n"));
        }
        let mut text_b = String::new();
        for i in 0..13 {
            text_b.push_str(&format!("かぜ{i}\t風{i}\n"));
        }
        std::fs::write(&path_a, text_a).unwrap();
        std::fs::write(&path_b, text_b).unwrap();

        let specs = [
            InputSpec {
                path: path_a.to_string_lossy().into_owned(),
                weight: 1.0,
                max_lines: 0,
            },
            InputSpec {
                path: path_b.to_string_lossy().into_owned(),
                weight: 2.0,
                max_lines: 0,
            },
        ];
        let mut readers: Vec<InputReader> = specs
            .iter()
            .map(InputReader::open)
            .collect::<std::io::Result<_>>()
            .unwrap();

        let mut seen: Vec<String> = Vec::new();
        let mut chunk_index = 0usize;
        while readers.iter().any(|reader| !reader.exhausted) {
            let chunk = read_chunk(&mut readers, 5, chunk_index, 0).unwrap();
            chunk_index += 1;
            seen.extend(chunk.into_iter().map(|line| line.gold));
            assert!(chunk_index < 1000, "interleave did not terminate");
        }

        seen.sort();
        let mut expected: Vec<String> = Vec::new();
        for i in 0..7 {
            expected.push(format!("雨{i}"));
        }
        for i in 0..13 {
            expected.push(format!("風{i}"));
        }
        expected.sort();
        assert_eq!(seen, expected);

        let _ = std::fs::remove_file(&path_a);
        let _ = std::fs::remove_file(&path_b);
    }

    fn test_dict(lex: Vec<(u64, i32)>) -> Dictionary {
        let pos_names = vec![
            "BOS/EOS,*,*,*,*,*,*".to_string(),
            "名詞,一般,*,*,*,*,*".to_string(),
            "助詞,格助詞,一般,*,*,*,*".to_string(),
            "動詞,自立,*,*,五段・ラ行,基本形,*".to_string(),
        ];
        let mut builder = DictionaryBuilder::new();
        builder.add_entries(vec![
            RawEntry {
                reading: "あめ".to_string(),
                lid: 1,
                rid: 1,
                cost: 1000,
                surface: "雨".to_string(),
            },
            RawEntry {
                reading: "が".to_string(),
                lid: 2,
                rid: 2,
                cost: 500,
                surface: "が".to_string(),
            },
            RawEntry {
                reading: "ふる".to_string(),
                lid: 3,
                rid: 3,
                cost: 1000,
                surface: "振る".to_string(),
            },
            RawEntry {
                reading: "ふる".to_string(),
                lid: 3,
                rid: 3,
                cost: 1400,
                surface: "降る".to_string(),
            },
        ]);
        let size = pos_names.len();
        builder.set_connection(ConnectionMatrix {
            size,
            costs: vec![0; size * size],
        });
        builder.set_pos_names(pos_names);
        if !lex.is_empty() {
            builder.set_lex_bigrams(lex, 16);
        }
        Dictionary::from_bytes(builder.build().expect("build test dictionary"))
            .expect("load test dictionary")
    }

    #[test]
    fn end_to_end_training_flips_the_homophone() {
        let train_path = temp_path("e2e_train");
        let out_path = temp_path("e2e_out");
        let mut text = String::new();
        for _ in 0..6 {
            text.push_str("あめがふる\t雨が降る\n");
        }
        std::fs::write(&train_path, text).unwrap();

        let base_dict = test_dict(Vec::new());
        let mut opts = default_opts();
        opts.inputs = vec![InputSpec {
            path: train_path.to_string_lossy().into_owned(),
            weight: 1.0,
            max_lines: 0,
        }];
        opts.out = out_path.to_string_lossy().into_owned();
        opts.step_cap = 600.0;
        opts.chunk_size = 64;
        opts.batch_size = 8;
        opts.top_print = 5;

        train_with_dict(&base_dict, &opts).unwrap();

        let learned_text = std::fs::read_to_string(&out_path).unwrap();
        let mut win_bonus = None;
        let mut lose_penalty = None;
        for line in learned_text.lines() {
            let cols: Vec<&str> = line.split('\t').collect();
            assert_eq!(cols.len(), 5, "unexpected output line: {line}");
            let value: i32 = cols[4].parse().unwrap();
            match (cols[0], cols[1], cols[2], cols[3]) {
                ("N", "雨", "V", "降") => win_bonus = Some(value),
                ("N", "雨", "V", "振") => lose_penalty = Some(value),
                _ => {}
            }
        }
        assert!(
            win_bonus.is_some_and(|value| value < 0),
            "expected a negative bonus for (N, 雨, V, 降), got {win_bonus:?}"
        );
        assert!(
            lose_penalty.is_some_and(|value| value > 0),
            "expected a positive penalty for (N, 雨, V, 振), got {lose_penalty:?}"
        );

        let entries = parse_lex_bigrams_tsv(&learned_text).unwrap();
        assert!(!entries.is_empty());
        let trained_dict = test_dict(entries);
        let engine = Engine::new(trained_dict, EngineConfig::default()).unwrap();
        assert_eq!(
            engine.convert("あめがふる").best().unwrap().surface,
            "雨が降る"
        );

        let _ = std::fs::remove_file(&train_path);
        let _ = std::fs::remove_file(&out_path);
    }

    fn init_prior_path(name: &str) -> std::path::PathBuf {
        temp_path(name)
    }

    #[test]
    fn init_lex_and_keep_init_export_unupdated_entries() {
        let train_path = temp_path("init_train");
        let init_path = init_prior_path("init_prior");
        let out_path = temp_path("init_out");
        std::fs::write(&train_path, "あめがふる\t雨が降る\n").unwrap();
        std::fs::write(&init_path, "N\t雨\tV\t降\t-500\nN\t犬\tV\t走\t-300\n").unwrap();

        let base_dict = test_dict(Vec::new());
        let mut opts = default_opts();
        opts.inputs = vec![InputSpec {
            path: train_path.to_string_lossy().into_owned(),
            weight: 1.0,
            max_lines: 0,
        }];
        opts.out = out_path.to_string_lossy().into_owned();
        opts.init_lex = Some(init_path.to_string_lossy().into_owned());
        opts.keep_init = true;
        opts.min_updates = 1;
        opts.chunk_size = 16;
        opts.batch_size = 4;
        opts.top_print = 0;

        train_with_dict(&base_dict, &opts).unwrap();
        let learned_text = std::fs::read_to_string(&out_path).unwrap();
        assert!(
            learned_text.contains("N\t犬\tV\t走\t-300"),
            "{learned_text}"
        );

        let _ = std::fs::remove_file(&train_path);
        let _ = std::fs::remove_file(&init_path);
        let _ = std::fs::remove_file(&out_path);
    }
}
