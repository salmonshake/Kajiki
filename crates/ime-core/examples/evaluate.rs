//! Scores the engine on Mozc's `evaluation.tsv` and reports latency.
//!
//! cargo run --release -p ime-core --example evaluate -- data/mozc/remozc.dic \
//!     data/mozc/repo/src/data/dictionary_oss/evaluation.tsv [--verbose] \
//!     [--dump <path>] [--baseline <path>] [--diff] [--losses-only]
//!
//! Each row is `status, input, output, command, argument, version`; `status` records
//! whether Mozc OSS passes the case, so the report compares both engines.
//! "Conversion Match" expects the top conversion to match the regex-like `argument`,
//! "Conversion Not Match" expects it not to, "Conversion Expected N" expects `argument`
//! to be spelled by per-segment candidates whose ranks sum to at most N (0-based), as in
//! Mozc's quality_regression_util. `argument` uses only `.*` wildcards, handled here without a regex crate.

use std::fs::File;
use std::io::{BufWriter, Write};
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

#[derive(Debug, Default)]
struct Options {
    dict: String,
    tsv: String,
    verbose: bool,
    dump: Option<String>,
    baseline: Option<String>,
    diff: bool,
    losses_only: bool,
}

fn parse_args() -> Result<Options, Box<dyn std::error::Error>> {
    parse_args_from(std::env::args().skip(1))
}

fn parse_args_from<I>(args: I) -> Result<Options, Box<dyn std::error::Error>>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut positional = Vec::new();
    let mut verbose = false;
    let mut dump = None;
    let mut baseline = None;
    let mut diff = false;
    let mut losses_only = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--verbose" => verbose = true,
            "--dump" => {
                dump = Some(args.next().ok_or("--dump requires a file path")?);
            }
            "--baseline" => {
                baseline = Some(args.next().ok_or("--baseline requires a file path")?);
            }
            "--diff" => diff = true,
            "--losses-only" => losses_only = true,
            s if s.starts_with("--") => return Err(format!("unknown option: {s}").into()),
            _ => positional.push(arg),
        }
    }

    if losses_only && baseline.is_none() {
        return Err("--losses-only requires --baseline".into());
    }

    let usage = "usage: evaluate <dictionary> <evaluation.tsv> [--verbose] \
                 [--dump <path>] [--baseline <path>] [--diff] [--losses-only]";
    let mut positional = positional.into_iter();
    let dict = positional.next().ok_or(usage)?;
    let tsv = positional.next().ok_or(usage)?;

    Ok(Options {
        dict,
        tsv,
        verbose,
        dump,
        baseline,
        diff,
        losses_only,
    })
}

/// One evaluated conversion case, matching the `--dump` TSV layout.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CaseResult {
    input: String,
    command: String,
    argument: String,
    ok: bool,
    top: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChangeKind {
    Regression,
    Improvement,
    OutputChanged,
    Unchanged,
}

fn classify_change(
    baseline_ok: bool,
    current_ok: bool,
    baseline_top: &str,
    current_top: &str,
) -> ChangeKind {
    match (baseline_ok, current_ok) {
        (true, false) => ChangeKind::Regression,
        (false, true) => ChangeKind::Improvement,
        _ if baseline_top != current_top => ChangeKind::OutputChanged,
        _ => ChangeKind::Unchanged,
    }
}

fn parse_dump(text: &str) -> Result<Vec<CaseResult>, Box<dyn std::error::Error>> {
    let mut rows = Vec::new();
    for (line_no, line) in text.lines().enumerate() {
        if line.is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() != 5 {
            return Err(format!(
                "baseline dump line {}: expected 5 tab-separated columns, got {}",
                line_no + 1,
                cols.len()
            )
            .into());
        }
        let ok = match cols[3] {
            "1" => true,
            "0" => false,
            other => {
                return Err(format!(
                    "baseline dump line {}: invalid ok value {other:?}",
                    line_no + 1
                )
                .into());
            }
        };
        rows.push(CaseResult {
            input: cols[0].to_string(),
            command: cols[1].to_string(),
            argument: cols[2].to_string(),
            ok,
            top: cols[4].to_string(),
        });
    }
    Ok(rows)
}

fn read_baseline(path: &str) -> Result<Vec<CaseResult>, Box<dyn std::error::Error>> {
    let text = std::fs::read_to_string(path)?;
    parse_dump(&text)
}

fn validate_baseline(
    baseline: &[CaseResult],
    current: &[CaseResult],
) -> Result<(), Box<dyn std::error::Error>> {
    if baseline.len() != current.len() {
        return Err(format!(
            "baseline row count ({}) does not match current result count ({})",
            baseline.len(),
            current.len()
        )
        .into());
    }
    for (i, (base, cur)) in baseline.iter().zip(current.iter()).enumerate() {
        if base.input != cur.input {
            return Err(format!(
                "row {} input mismatch: current={:?}, baseline={:?}",
                i + 1,
                cur.input,
                base.input
            )
            .into());
        }
        if base.command != cur.command {
            return Err(format!(
                "row {} command mismatch: current={:?}, baseline={:?}",
                i + 1,
                cur.command,
                base.command
            )
            .into());
        }
        if base.argument != cur.argument {
            return Err(format!(
                "row {} argument mismatch: current={:?}, baseline={:?}",
                i + 1,
                cur.argument,
                base.argument
            )
            .into());
        }
    }
    Ok(())
}

fn format_change(tag: &str, base: &CaseResult, cur: &CaseResult) -> String {
    format!(
        "[{tag}] {}\n  command: {}\n  argument: {}\n  baseline: ok={} top={}\n  ours:     ok={} top={}",
        cur.input,
        cur.command,
        cur.argument,
        usize::from(base.ok),
        base.top,
        usize::from(cur.ok),
        cur.top
    )
}

fn print_section(header: &str, lines: &[String], always: bool) {
    if lines.is_empty() && !always {
        return;
    }
    println!("--- {header} ({}) ---", lines.len());
    for line in lines {
        println!("{line}");
    }
    println!();
}

fn print_changes(current: &[CaseResult], baseline: &[CaseResult], losses_only: bool, diff: bool) {
    if !losses_only && !diff {
        return;
    }
    let mut regressions = Vec::new();
    let mut improvements = Vec::new();
    let mut changed = Vec::new();
    for (base, cur) in baseline.iter().zip(current.iter()) {
        match classify_change(base.ok, cur.ok, &base.top, &cur.top) {
            ChangeKind::Regression => regressions.push(format_change("LOSS", base, cur)),
            ChangeKind::Improvement => improvements.push(format_change("WIN ", base, cur)),
            ChangeKind::OutputChanged => changed.push(format_change("DIFF", base, cur)),
            ChangeKind::Unchanged => {}
        }
    }
    if losses_only {
        print_section("Regressions", &regressions, true);
        return;
    }
    print_section("Regressions", &regressions, false);
    print_section("Improvements", &improvements, false);
    print_section("Same pass/fail, output changed", &changed, false);
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let opts = parse_args()?;
    let baseline = match &opts.baseline {
        Some(path) => Some(read_baseline(path)?),
        None => None,
    };
    let engine = Engine::open(opts.dict.as_ref(), EngineConfig::default())?;
    let text = std::fs::read_to_string(&opts.tsv)?;

    let mut dump_writer = match &opts.dump {
        Some(path) => Some(BufWriter::new(File::create(path)?)),
        None => None,
    };

    let mut tallies: std::collections::BTreeMap<&str, Tally> = Default::default();
    let mut skipped = 0usize;
    let mut latencies: Vec<Duration> = Vec::new();
    let mut cases: Vec<CaseResult> = Vec::new();
    for line in text
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
    {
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
        if opts.verbose && ok != mozc_ok {
            let who = if ok { "WIN " } else { "LOSS" };
            println!("{who} {input}\n     ours: {top}\n     test: {command} {argument}");
        }
        let case = CaseResult {
            input: input.to_string(),
            command: command.to_string(),
            argument: argument.to_string(),
            ok,
            top: top.to_string(),
        };
        if let Some(w) = dump_writer.as_mut() {
            writeln!(
                w,
                "{}\t{}\t{}\t{}\t{}",
                case.input,
                case.command,
                case.argument,
                usize::from(case.ok),
                case.top
            )?;
        }
        cases.push(case);
    }

    if let Some(mut w) = dump_writer {
        w.flush()?;
    }

    let mut vs_baseline = None;
    if let Some(base) = &baseline {
        validate_baseline(base, &cases)?;
        print_changes(&cases, base, opts.losses_only, opts.diff);
        let mut improved = 0usize;
        let mut regressed = 0usize;
        let mut unchanged_ok = 0usize;
        let mut unchanged_fail = 0usize;
        for (base, cur) in base.iter().zip(cases.iter()) {
            match (base.ok, cur.ok) {
                (false, true) => improved += 1,
                (true, false) => regressed += 1,
                (true, true) => unchanged_ok += 1,
                (false, false) => unchanged_fail += 1,
            }
        }
        vs_baseline = Some(format!(
            "vs baseline: improved={improved} regressed={regressed} \
             unchanged_ok={unchanged_ok} unchanged_fail={unchanged_fail}"
        ));
    }

    println!(
        "{:<22} {:>6} {:>12} {:>12} {:>10} {:>10}",
        "command", "cases", "ReMozc", "Mozc OSS", "only ours", "only Mozc"
    );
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
    if let Some(line) = vs_baseline {
        println!("{line}");
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> impl Iterator<Item = String> {
        items.iter().map(|s| (*s).to_string())
    }

    fn case(input: &str, command: &str, argument: &str, ok: bool, top: &str) -> CaseResult {
        CaseResult {
            input: input.to_string(),
            command: command.to_string(),
            argument: argument.to_string(),
            ok,
            top: top.to_string(),
        }
    }

    #[test]
    fn parses_legacy_invocation() {
        let opts = parse_args_from(args(&["dict.dic", "evaluation.tsv"])).unwrap();
        assert_eq!(opts.dict, "dict.dic");
        assert_eq!(opts.tsv, "evaluation.tsv");
        assert!(!opts.verbose);
        assert!(opts.dump.is_none());
        assert!(opts.baseline.is_none());
        assert!(!opts.diff);
        assert!(!opts.losses_only);
    }

    #[test]
    fn parses_verbose_alongside_new_options() {
        let opts = parse_args_from(args(&[
            "dict.dic",
            "evaluation.tsv",
            "--verbose",
            "--dump",
            "out.tsv",
            "--baseline",
            "base.tsv",
            "--diff",
            "--losses-only",
        ]))
        .unwrap();
        assert!(opts.verbose);
        assert_eq!(opts.dump.as_deref(), Some("out.tsv"));
        assert_eq!(opts.baseline.as_deref(), Some("base.tsv"));
        assert!(opts.diff);
        assert!(opts.losses_only);
    }

    #[test]
    fn losses_only_requires_baseline() {
        let err = parse_args_from(args(&["dict.dic", "evaluation.tsv", "--losses-only"]))
            .err()
            .expect("--losses-only without --baseline must fail");
        assert!(err.to_string().contains("--baseline"));
    }

    #[test]
    fn options_requiring_values_fail_when_missing() {
        assert!(parse_args_from(args(&["dict.dic", "evaluation.tsv", "--dump"])).is_err());
        assert!(parse_args_from(args(&["dict.dic", "evaluation.tsv", "--baseline"])).is_err());
    }

    #[test]
    fn missing_positional_arguments_are_rejected() {
        assert!(parse_args_from(args(&["dict.dic"])).is_err());
        assert!(parse_args_from(args(&[])).is_err());
    }

    #[test]
    fn unknown_option_is_rejected() {
        let err = parse_args_from(args(&["dict.dic", "evaluation.tsv", "--nope"]))
            .err()
            .expect("unknown option must fail");
        assert!(err.to_string().contains("--nope"));
    }

    #[test]
    fn parses_dump_rows() {
        let rows = parse_dump(
            "きょう\tConversion Match\t今日\t1\t今日\n\
             あした\tConversion Not Match\t.*明日.*\t0\t明日\n",
        )
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0],
            case("きょう", "Conversion Match", "今日", true, "今日")
        );
        assert_eq!(
            rows[1],
            case("あした", "Conversion Not Match", ".*明日.*", false, "明日")
        );
    }

    #[test]
    fn rejects_malformed_dump_rows() {
        assert!(parse_dump("a\tb\tc\n").is_err());
        assert!(parse_dump("a\tb\tc\t2\td\n").is_err());
    }

    #[test]
    fn classifies_regressions_improvements_and_output_changes() {
        assert_eq!(
            classify_change(true, false, "同じ", "違う"),
            ChangeKind::Regression
        );
        assert_eq!(
            classify_change(false, true, "違う", "同じ"),
            ChangeKind::Improvement
        );
        assert_eq!(
            classify_change(true, true, "前", "後"),
            ChangeKind::OutputChanged
        );
        assert_eq!(
            classify_change(false, false, "前", "後"),
            ChangeKind::OutputChanged
        );
        assert_eq!(
            classify_change(true, true, "同じ", "同じ"),
            ChangeKind::Unchanged
        );
        assert_eq!(
            classify_change(false, false, "同じ", "同じ"),
            ChangeKind::Unchanged
        );
    }

    #[test]
    fn baseline_validation_rejects_row_mismatches() {
        let current = vec![case("きょう", "Conversion Match", "今日", true, "今日")];
        assert!(validate_baseline(&current, &current).is_ok());

        let wrong_input = vec![case("あした", "Conversion Match", "今日", true, "今日")];
        assert!(validate_baseline(&wrong_input, &current).is_err());

        let wrong_command = vec![case("きょう", "Conversion Not Match", "今日", true, "今日")];
        assert!(validate_baseline(&wrong_command, &current).is_err());

        let wrong_argument = vec![case("きょう", "Conversion Match", "明日", true, "今日")];
        assert!(validate_baseline(&wrong_argument, &current).is_err());

        assert!(validate_baseline(&[], &current).is_err());
    }
}
