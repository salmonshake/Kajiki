//! Prepares training and development TSVs from a Wikipedia Japanese
//! CirrusSearch dump (`.json.bz2`, `.jsonl`, or `-` for stdin).
//!
//! Each input line pair is a CirrusSearch bulk JSONL record. Document text is
//! cleaned and reading-assigned with [`ime_core::reading`], then candidate
//! sentences are emitted in deterministic document/sentence order as
//! `reading\tsurface\tmargin` (train) and `reading\tsurface` (dev).
//!
//! cargo run --release -p ime-core --example prepare_wikipedia -- <dict> <input>... \
//!     --out-train train.tsv [--out-dev dev.tsv] [--exclude eval.tsv]...

use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::process::{Child, Command, Stdio};

use ime_core::reading::{
    AssignOptions, CleanOptions, RejectReason, ReverseDict, ReverseScratch, extract_clean_sentences,
};
use ime_dict::Dictionary;
use rayon::prelude::*;
use rustc_hash::FxHashSet;
use serde::Deserialize;

const USAGE: &str = "usage: prepare_wikipedia <dict> <input1> [input2 ...] \
    --out-train <path> [--out-dev <path>] [--dev-count <usize>] [--dev-mod <u64>] \
    [--seed <u64>] [--min-chars <usize>] [--max-chars <usize>] \
    [--max-word-cost <i16>] [--min-margin <i32>] [--dev-min-margin <i32>] \
    [--max-sentences <usize>] [--exclude <path>]... [--keep-person-names] \
    [--chunk-docs <usize>]";

struct Options {
    dict: String,
    inputs: Vec<String>,
    out_train: String,
    out_dev: Option<String>,
    dev_count: usize,
    dev_mod: u64,
    seed: u64,
    min_chars: usize,
    max_chars: usize,
    max_word_cost: i16,
    min_margin: i32,
    dev_min_margin: i32,
    max_sentences: usize,
    excludes: Vec<String>,
    keep_person_names: bool,
    chunk_docs: usize,
}

fn parse_args() -> Result<Options, Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut positional = Vec::new();
    let mut out_train = None;
    let mut out_dev = None;
    let mut dev_count = 2000usize;
    let mut dev_mod = 200u64;
    let mut seed = 42u64;
    let mut min_chars = 10usize;
    let mut max_chars = 80usize;
    let mut max_word_cost = 9500i16;
    let mut min_margin = 0i32;
    let mut dev_min_margin = 1000i32;
    let mut max_sentences = 0usize;
    let mut excludes = Vec::new();
    let mut keep_person_names = false;
    let mut chunk_docs = 2000usize;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out-train" => {
                out_train = Some(args.next().ok_or("--out-train requires a path")?);
            }
            "--out-dev" => {
                out_dev = Some(args.next().ok_or("--out-dev requires a path")?);
            }
            "--dev-count" => {
                dev_count = args.next().ok_or("--dev-count requires a value")?.parse()?;
            }
            "--dev-mod" => {
                dev_mod = args.next().ok_or("--dev-mod requires a value")?.parse()?;
            }
            "--seed" => {
                seed = args.next().ok_or("--seed requires a value")?.parse()?;
            }
            "--min-chars" => {
                min_chars = args.next().ok_or("--min-chars requires a value")?.parse()?;
            }
            "--max-chars" => {
                max_chars = args.next().ok_or("--max-chars requires a value")?.parse()?;
            }
            "--max-word-cost" => {
                max_word_cost = args
                    .next()
                    .ok_or("--max-word-cost requires a value")?
                    .parse()?;
            }
            "--min-margin" => {
                min_margin = args
                    .next()
                    .ok_or("--min-margin requires a value")?
                    .parse()?;
            }
            "--dev-min-margin" => {
                dev_min_margin = args
                    .next()
                    .ok_or("--dev-min-margin requires a value")?
                    .parse()?;
            }
            "--max-sentences" => {
                max_sentences = args
                    .next()
                    .ok_or("--max-sentences requires a value")?
                    .parse()?;
            }
            "--exclude" => {
                excludes.push(args.next().ok_or("--exclude requires a path")?);
            }
            "--keep-person-names" => keep_person_names = true,
            "--chunk-docs" => {
                chunk_docs = args
                    .next()
                    .ok_or("--chunk-docs requires a value")?
                    .parse()?;
            }
            s if s.starts_with("--") => {
                return Err(format!("unknown option: {s}\n{USAGE}").into());
            }
            _ => positional.push(arg),
        }
    }

    let mut positional = positional.into_iter();
    let dict = positional
        .next()
        .ok_or_else(|| format!("missing <dict>\n{USAGE}"))?;
    let inputs: Vec<String> = positional.collect();
    if inputs.is_empty() {
        return Err(format!("at least one input is required\n{USAGE}").into());
    }
    let out_train = out_train.ok_or("--out-train is required")?;
    if chunk_docs == 0 {
        return Err("--chunk-docs must be greater than zero".into());
    }
    if out_dev.is_some() && dev_mod == 0 {
        return Err("--dev-mod must be greater than zero when --out-dev is set".into());
    }

    Ok(Options {
        dict,
        inputs,
        out_train,
        out_dev,
        dev_count,
        dev_mod,
        seed,
        min_chars,
        max_chars,
        max_word_cost,
        min_margin,
        dev_min_margin,
        max_sentences,
        excludes,
        keep_person_names,
        chunk_docs,
    })
}

/// One CirrusSearch document line.
#[derive(Deserialize)]
struct CirrusDoc {
    #[serde(default)]
    title: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    namespace: Option<i64>,
}

struct Doc {
    title: String,
    text: String,
}

enum SentenceOutcome {
    Assigned {
        surface: String,
        reading: String,
        margin: i32,
    },
    Rejected(RejectReason),
}

struct DocResult {
    is_dev: bool,
    raw_sentences: usize,
    sentences: Vec<SentenceOutcome>,
}

#[derive(Default)]
struct Stats {
    docs: usize,
    skipped_docs: usize,
    malformed_lines: usize,
    raw_sentences: usize,
    clean_sentences: usize,
    duplicates: usize,
    excluded: usize,
    empty: usize,
    oov: usize,
    person_names: usize,
    high_word_cost: usize,
    low_margin: usize,
    train_written: usize,
    dev_written: usize,
    margin_buckets: [usize; 5],
}

impl Stats {
    fn record_margin(&mut self, margin: i32) {
        let bucket = if margin < 100 {
            0
        } else if margin < 300 {
            1
        } else if margin < 600 {
            2
        } else if margin < 1000 {
            3
        } else {
            4
        };
        self.margin_buckets[bucket] += 1;
    }
}

/// 64-bit FNV-1a over the seed and string, finished with SplitMix64.
fn hash_str(seed: u64, s: &str) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut h = FNV_OFFSET;
    for b in seed.to_le_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^= h >> 31;
    h
}

fn normalize_excluded(value: &str) -> String {
    value.trim().trim_end_matches('。').trim_end().to_string()
}

fn insert_excluded(set: &mut FxHashSet<String>, value: &str) {
    let normalized = normalize_excluded(value);
    if !normalized.is_empty() {
        set.insert(normalized);
    }
}

/// Parses one exclude TSV in either Mozc `evaluation.tsv` form (6 columns,
/// status in column 1) or the standard 2-3 column evaluation form.
fn parse_exclude_content(
    text: &str,
    excluded_surfaces: &mut FxHashSet<String>,
    excluded_readings: &mut FxHashSet<String>,
) {
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = trimmed.split('\t').collect();
        if cols.len() >= 5 && matches!(cols[0].trim(), "OK:" | "FAILED:") {
            insert_excluded(excluded_readings, cols[1]);
            let argument = cols[4].replace(".*", "");
            insert_excluded(excluded_surfaces, &argument);
        } else if cols.len() >= 2 {
            insert_excluded(excluded_readings, cols[0]);
            insert_excluded(excluded_surfaces, cols[1]);
        }
    }
}

fn load_excludes(
    paths: &[String],
) -> Result<(FxHashSet<String>, FxHashSet<String>), Box<dyn std::error::Error>> {
    let mut excluded_surfaces = FxHashSet::default();
    let mut excluded_readings = FxHashSet::default();
    for path in paths {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read exclude file {path}: {e}"))?;
        parse_exclude_content(&text, &mut excluded_surfaces, &mut excluded_readings);
    }
    Ok((excluded_surfaces, excluded_readings))
}

fn count_raw_sentences(text: &str) -> usize {
    text.split(['\n', '\r', '。'])
        .filter(|part| !part.trim().is_empty())
        .count()
}

fn process_chunk(
    docs: &[Doc],
    dict: &Dictionary,
    reverse: &ReverseDict,
    clean_opts: &CleanOptions,
    assign_opts: &AssignOptions,
    opts: &Options,
) -> Vec<DocResult> {
    docs.par_iter()
        .map_init(ReverseScratch::default, |scratch, doc| {
            let mut cleaned = Vec::new();
            extract_clean_sentences(&doc.text, clean_opts, &mut cleaned);
            let sentences = cleaned
                .into_iter()
                .map(
                    |surface| match reverse.assign_reading(dict, &surface, assign_opts, scratch) {
                        Ok(assignment) => SentenceOutcome::Assigned {
                            surface,
                            reading: assignment.reading,
                            margin: assignment.margin,
                        },
                        Err(reason) => SentenceOutcome::Rejected(reason),
                    },
                )
                .collect();
            DocResult {
                is_dev: opts.out_dev.is_some()
                    && hash_str(opts.seed, &doc.title).is_multiple_of(opts.dev_mod),
                raw_sentences: count_raw_sentences(&doc.text),
                sentences,
            }
        })
        .collect()
}

struct InputSource {
    reader: Box<dyn BufRead>,
    child: Option<Child>,
}

impl InputSource {
    fn open(path: &str) -> Result<Self, Box<dyn std::error::Error>> {
        if path == "-" {
            Ok(Self {
                reader: Box::new(BufReader::new(std::io::stdin().lock())),
                child: None,
            })
        } else if path.ends_with(".bz2") {
            let mut child = Command::new("bzcat")
                .arg(path)
                .stdout(Stdio::piped())
                .spawn()
                .map_err(|e| format!("failed to spawn bzcat for {path}: {e}"))?;
            let stdout = child
                .stdout
                .take()
                .ok_or_else(|| format!("bzcat did not provide stdout for {path}"))?;
            Ok(Self {
                reader: Box::new(BufReader::new(stdout)),
                child: Some(child),
            })
        } else {
            let file = File::open(path).map_err(|e| format!("failed to open input {path}: {e}"))?;
            Ok(Self {
                reader: Box::new(BufReader::new(file)),
                child: None,
            })
        }
    }

    fn finish(self) -> Result<(), Box<dyn std::error::Error>> {
        let Self { reader, child } = self;
        drop(reader);
        if let Some(mut child) = child {
            let status = child
                .wait()
                .map_err(|e| format!("failed to wait for bzcat: {e}"))?;
            if !status.success() {
                return Err(format!("bzcat exited with {status}").into());
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct InputStats {
    malformed_lines: usize,
    skipped_docs: usize,
}

fn read_documents(
    reader: &mut dyn BufRead,
    mut on_doc: impl FnMut(CirrusDoc) -> Result<(), Box<dyn std::error::Error>>,
) -> Result<InputStats, Box<dyn std::error::Error>> {
    let mut stats = InputStats::default();
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        if line.trim().is_empty() || !line.contains("\"text\"") {
            continue;
        }
        let doc: CirrusDoc = match serde_json::from_str(&line) {
            Ok(doc) => doc,
            Err(_) => {
                stats.malformed_lines += 1;
                continue;
            }
        };
        if doc.namespace.is_some_and(|ns| ns != 0) || doc.text.is_empty() {
            stats.skipped_docs += 1;
            continue;
        }
        on_doc(doc)?;
    }
    Ok(stats)
}

struct Processor<'a> {
    dict: &'a Dictionary,
    reverse: &'a ReverseDict,
    opts: &'a Options,
    clean_opts: CleanOptions,
    assign_opts: AssignOptions,
    excluded_surfaces: FxHashSet<String>,
    excluded_readings: FxHashSet<String>,
    train_writer: BufWriter<File>,
    dev_writer: Option<BufWriter<File>>,
    pending: Vec<Doc>,
    seen_surface_hashes: FxHashSet<u64>,
    stats: Stats,
}

impl Processor<'_> {
    fn push_doc(&mut self, doc: CirrusDoc) -> Result<(), Box<dyn std::error::Error>> {
        self.pending.push(Doc {
            title: doc.title,
            text: doc.text,
        });
        if self.pending.len() >= self.opts.chunk_docs {
            self.flush_chunk()?;
        }
        Ok(())
    }

    fn flush_chunk(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let mut docs = std::mem::take(&mut self.pending);
        let results = process_chunk(
            &docs,
            self.dict,
            self.reverse,
            &self.clean_opts,
            &self.assign_opts,
            self.opts,
        );
        docs.clear();
        self.pending = docs;
        for result in results {
            self.merge_doc(result)?;
        }
        Ok(())
    }

    fn note_reject(&mut self, reason: RejectReason) {
        match reason {
            RejectReason::Empty => self.stats.empty += 1,
            RejectReason::Oov => self.stats.oov += 1,
            RejectReason::PersonName => self.stats.person_names += 1,
            RejectReason::HighWordCost => self.stats.high_word_cost += 1,
            RejectReason::LowMargin => self.stats.low_margin += 1,
        }
    }

    fn merge_doc(&mut self, result: DocResult) -> Result<(), Box<dyn std::error::Error>> {
        self.stats.docs += 1;
        self.stats.raw_sentences += result.raw_sentences;
        self.stats.clean_sentences += result.sentences.len();
        let is_dev_doc = result.is_dev;
        for outcome in result.sentences {
            let (surface, reading, margin) = match outcome {
                SentenceOutcome::Rejected(reason) => {
                    self.note_reject(reason);
                    continue;
                }
                SentenceOutcome::Assigned {
                    surface,
                    reading,
                    margin,
                } => (surface, reading, margin),
            };
            if !self.seen_surface_hashes.insert(hash_str(0, &surface)) {
                self.stats.duplicates += 1;
                continue;
            }
            if self.excluded_surfaces.contains(&surface)
                || self.excluded_readings.contains(&reading)
            {
                self.stats.excluded += 1;
                continue;
            }
            if is_dev_doc {
                if self.stats.dev_written >= self.opts.dev_count {
                    continue;
                }
                if margin < self.opts.dev_min_margin {
                    self.stats.low_margin += 1;
                    continue;
                }
                let Some(dev_writer) = self.dev_writer.as_mut() else {
                    continue;
                };
                writeln!(dev_writer, "{reading}\t{surface}")?;
                self.stats.dev_written += 1;
                self.stats.record_margin(margin);
                continue;
            }
            if margin < self.opts.min_margin {
                self.stats.low_margin += 1;
                continue;
            }
            if self.opts.max_sentences != 0 && self.stats.train_written >= self.opts.max_sentences {
                continue;
            }
            writeln!(self.train_writer, "{reading}\t{surface}\t{margin}")?;
            self.stats.train_written += 1;
            self.stats.record_margin(margin);
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        self.flush_chunk()?;
        self.train_writer.flush()?;
        if let Some(writer) = self.dev_writer.as_mut() {
            writer.flush()?;
        }
        Ok(())
    }
}

fn print_summary(stats: &Stats) {
    println!("documents: {}", stats.docs);
    println!("skipped documents: {}", stats.skipped_docs);
    println!("malformed JSON lines: {}", stats.malformed_lines);
    println!("raw sentences: {}", stats.raw_sentences);
    println!("clean sentences: {}", stats.clean_sentences);
    println!("duplicates removed: {}", stats.duplicates);
    println!("excluded sentences: {}", stats.excluded);
    println!("empty sentences: {}", stats.empty);
    println!("OOV sentences: {}", stats.oov);
    println!("person-name sentences: {}", stats.person_names);
    println!("high-word-cost sentences: {}", stats.high_word_cost);
    println!("low-margin sentences: {}", stats.low_margin);
    println!("train sentences: {}", stats.train_written);
    println!("dev sentences: {}", stats.dev_written);
    println!(
        "margin histogram: [0,100)={} [100,300)={} [300,600)={} [600,1000)={} [1000,inf)={}",
        stats.margin_buckets[0],
        stats.margin_buckets[1],
        stats.margin_buckets[2],
        stats.margin_buckets[3],
        stats.margin_buckets[4]
    );
}

fn run(opts: &Options) -> Result<(), Box<dyn std::error::Error>> {
    let dict = Dictionary::open(&opts.dict)?;
    let reverse = ReverseDict::from_dictionary(&dict);
    let (excluded_surfaces, excluded_readings) = load_excludes(&opts.excludes)?;

    let clean_opts = CleanOptions {
        min_chars: opts.min_chars,
        max_chars: opts.max_chars,
        ..CleanOptions::default()
    };
    let assign_opts = AssignOptions {
        max_word_cost: opts.max_word_cost,
        min_margin: 0,
        skip_person_names: !opts.keep_person_names,
    };

    let train_writer = BufWriter::new(File::create(&opts.out_train)?);
    let dev_writer: Option<BufWriter<File>> = match &opts.out_dev {
        Some(path) => Some(BufWriter::new(File::create(path)?)),
        None => None,
    };

    let mut processor = Processor {
        dict: &dict,
        reverse: &reverse,
        opts,
        clean_opts,
        assign_opts,
        excluded_surfaces,
        excluded_readings,
        train_writer,
        dev_writer,
        pending: Vec::with_capacity(opts.chunk_docs),
        seen_surface_hashes: FxHashSet::default(),
        stats: Stats::default(),
    };

    for path in &opts.inputs {
        let mut source = InputSource::open(path)?;
        let read_result = read_documents(&mut *source.reader, |doc| processor.push_doc(doc));
        let finish_result = source.finish();
        let read_stats = read_result?;
        finish_result?;
        processor.stats.malformed_lines += read_stats.malformed_lines;
        processor.stats.skipped_docs += read_stats.skipped_docs;
    }
    processor.flush()?;
    print_summary(&processor.stats);
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let opts = parse_args()?;
    run(&opts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclude_parser_reads_standard_two_column_rows() {
        let mut surfaces = FxHashSet::default();
        let mut readings = FxHashSet::default();
        parse_exclude_content(
            "# comment\n\nきょう\t今日。\tweather\nあした\t明日\n",
            &mut surfaces,
            &mut readings,
        );
        assert!(readings.contains("きょう"));
        assert!(readings.contains("あした"));
        assert!(surfaces.contains("今日"));
        assert!(surfaces.contains("明日"));
        assert!(!surfaces.contains("今日。"));
    }

    #[test]
    fn exclude_parser_reads_mozc_six_column_rows() {
        let mut surfaces = FxHashSet::default();
        let mut readings = FxHashSet::default();
        parse_exclude_content(
            "OK:\tきょう\t今日\tConversion Match\t今日は.*\t1.0\n\
             FAILED:\tあした\t明日\tConversion Not Match\t.*\t1.0\n",
            &mut surfaces,
            &mut readings,
        );
        assert!(readings.contains("きょう"));
        assert!(readings.contains("あした"));
        assert!(surfaces.contains("今日は"));
        assert_eq!(surfaces.len(), 1);
    }

    #[test]
    fn document_hash_split_is_deterministic() {
        let first: Vec<bool> = (0..64)
            .map(|i| hash_str(42, &format!("記事{i}")).is_multiple_of(8))
            .collect();
        let second: Vec<bool> = (0..64)
            .map(|i| hash_str(42, &format!("記事{i}")).is_multiple_of(8))
            .collect();
        assert_eq!(first, second);
        assert!(first.iter().any(|&is_dev| is_dev));
        assert!(first.iter().any(|&is_dev| !is_dev));
        assert_ne!(hash_str(42, "東京"), hash_str(43, "東京"));
    }
}
