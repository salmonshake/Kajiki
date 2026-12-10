//! Scores the engine on Mozc's `evaluation.tsv` and reports latency.
//!
//! cargo run --release -p ime-core --example evaluate -- data/mozc/remozc.dic \
//!     data/mozc/repo/src/data/dictionary_oss/evaluation.tsv [--verbose]
//!
//! Each row is `status, input, output, command, argument, version`; `status` records
//! whether Mozc OSS passes the case, so the report compares both engines.
//! "Conversion Match" expects the top conversion to match the regex-like `argument`,
//! "Conversion Not Match" expects it not to, "Conversion Expected N" expects `argument`
//! to be spelled by per-segment candidates whose ranks sum to at most N (0-based), as in
//! Mozc's quality_regression_util. `argument` uses only `.*` wildcards, handled here without a regex crate.

use std::time::{Duration, Instant};

use ime_core::{Engine, EngineConfig};

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split(".*").collect();
    let anchored_start = !pattern.starts_with(".*");
    let anchored_end = !pattern.ends_with(".*");
    let mut pos = 0;
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if i == 0 && anchored_start {
            if !text.starts_with(part) {
                return false;
            }
            pos = part.len();
            continue;
        }
        if i == parts.len() - 1 && anchored_end {
            return text.len() >= pos + part.len() && text.ends_with(part);
        }
        match text[pos..].find(part) {
            Some(at) => pos += at + part.len(),
            None => return false,
        }
    }
    true
}

/// Mozc's GetRank: the smallest summed candidate rank that spells `value` by taking one
/// candidate from each segment in order (duplicates are skipped and not counted).
fn rank(value: &str, segments: &[ime_core::Segment]) -> Option<usize> {
    let Some((segment, rest)) = segments.split_first() else {
        return value.is_empty().then_some(0);
    };
    let mut seen = std::collections::HashSet::new();
    let mut r = 0;
    for c in &segment.candidates {
        if !seen.insert(c.surface.as_str()) {
            continue;
        }
        if let Some(tail) = value.strip_prefix(c.surface.as_str())
            && let Some(more) = rank(tail, rest)
        {
            return Some(r + more);
        }
        r += 1;
    }
    None
}

#[derive(Default)]
struct Tally {
    total: usize,
    ours: usize,
    mozc: usize,
    only_ours: usize,
    only_mozc: usize,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [dict, tsv, rest @ ..] = args.as_slice() else {
        return Err("usage: evaluate <dictionary> <evaluation.tsv> [--verbose]".into());
    };
    let verbose = rest.iter().any(|a| a == "--verbose");
    let engine = Engine::open(dict.as_ref(), EngineConfig::default())?;
    let text = std::fs::read_to_string(tsv)?;

    let mut tallies: std::collections::BTreeMap<&str, Tally> = Default::default();
    let mut skipped = 0usize;
    let mut latencies: Vec<Duration> = Vec::new();
    for line in text.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()) {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 5 {
            continue;
        }
        let (status, input, command, argument) = (cols[0], cols[1], cols[3], cols[4]);
        let mozc_ok = status == "OK:";
        let start = Instant::now();
        let conv = engine.convert(input);
        let elapsed = start.elapsed();
        let top = conv.best().map_or("", |c| c.surface.as_str());
        let (kind, ok) = if command == "Conversion Match" {
            ("Conversion Match", wildcard_match(argument, top))
        } else if command == "Conversion Not Match" {
            ("Conversion Not Match", !wildcard_match(argument, top))
        } else if let Some(rest) = command.strip_prefix("Conversion Expected") {
            // Same rule as Mozc's quality_regression_util: the expected text is built
            // from one candidate per segment, and the summed ranks must be <= N (0-based).
            let n: usize = rest.trim().parse().unwrap_or(0);
            let found = rank(argument, &conv.segments).is_some_and(|r| r <= n);
            ("Conversion Expected", found)
        } else {
            skipped += 1;
            continue;
        };
        latencies.push(elapsed);
        let t = tallies.entry(kind).or_default();
        t.total += 1;
        t.ours += usize::from(ok);
        t.mozc += usize::from(mozc_ok);
        t.only_ours += usize::from(ok && !mozc_ok);
        t.only_mozc += usize::from(!ok && mozc_ok);
        if verbose && ok != mozc_ok {
            let who = if ok { "WIN " } else { "LOSS" };
            println!("{who} {input}\n     ours: {top}\n     test: {command} {argument}");
        }
    }

    println!("{:<22} {:>6} {:>12} {:>12} {:>10} {:>10}", "command", "cases", "ReMozc", "Mozc OSS", "only ours", "only Mozc");
    let mut all = Tally::default();
    for (kind, t) in &tallies {
        print_row(kind, t);
        all.total += t.total;
        all.ours += t.ours;
        all.mozc += t.mozc;
        all.only_ours += t.only_ours;
        all.only_mozc += t.only_mozc;
    }
    print_row("all conversion", &all);
    println!("(skipped {skipped} prediction/suggestion cases)");
    latencies.sort();
    let pct = |p: f64| latencies[((latencies.len() as f64 - 1.0) * p) as usize];
    println!(
        "latency p50 {:.2?}  p90 {:.2?}  p99 {:.2?}  max {:.2?}",
        pct(0.5),
        pct(0.9),
        pct(0.99),
        pct(1.0)
    );
    Ok(())
}

fn print_row(kind: &str, t: &Tally) {
    let pct = |n: usize| n as f64 * 100.0 / t.total.max(1) as f64;
    println!(
        "{kind:<22} {:>6} {:>5} {:>5.1}% {:>5} {:>5.1}% {:>10} {:>10}",
        t.total,
        t.ours,
        pct(t.ours),
        t.mozc,
        pct(t.mozc),
        t.only_ours,
        t.only_mozc
    );
}
