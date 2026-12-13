//! Evaluates top-1 sentence conversion accuracy, character accuracy, and latency
//! on a TSV of `reading\texpected[\tcategory]` rows, with optional baseline diffing.
//!
//! cargo run --release -p ime-core --example eval_sentences -- data/mozc/kajiki.dic \
//!     data/eval/everyday_modern.tsv [--baseline <file>] [--dump <file>] [--diff] \
//!     [--losses-only] [--no-categories]

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::time::{Duration, Instant};

use ime_core::{Engine, EngineConfig};

struct Row {
    reading: String,
    expected: String,
    category: Option<String>,
}

#[derive(Default)]
struct Tally {
    total: usize,
    ours_exact: usize,
    ours_edit_dist: usize,
    expected_chars: usize,
    base_exact: usize,
    base_edit_dist: usize,
    wins: usize,
    ties: usize,
    losses: usize,
    changed: usize,
}

impl Tally {
    fn ours_exact_pct(&self) -> f64 {
        self.ours_exact as f64 * 100.0 / self.total.max(1) as f64
    }

    fn ours_char_acc(&self) -> f64 {
        if self.expected_chars == 0 {
            1.0
        } else {
            1.0 - (self.ours_edit_dist as f64 / self.expected_chars as f64)
        }
    }

    fn base_exact_pct(&self) -> f64 {
        self.base_exact as f64 * 100.0 / self.total.max(1) as f64
    }

    fn base_char_acc(&self) -> f64 {
        if self.expected_chars == 0 {
            1.0
        } else {
            1.0 - (self.base_edit_dist as f64 / self.expected_chars as f64)
        }
    }
}

struct Options {
    dict: String,
    tsv: String,
    baseline: Option<String>,
    dump: Option<String>,
    diff: bool,
    losses_only: bool,
    no_categories: bool,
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
    let mut baseline = None;
    let mut dump = None;
    let mut diff = false;
    let mut losses_only = false;
    let mut no_categories = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--baseline" => {
                let val = args.next().ok_or("--baseline requires a file path")?;
                baseline = Some(val);
            }
            "--dump" => {
                let val = args.next().ok_or("--dump requires a file path")?;
                dump = Some(val);
            }
            "--diff" => diff = true,
            "--losses-only" => losses_only = true,
            "--no-categories" => no_categories = true,
            s if s.starts_with("--") => {
                return Err(format!("unknown option: {s}").into());
            }
            _ => positional.push(arg),
        }
    }

    if losses_only && baseline.is_none() {
        return Err("--losses-only requires --baseline".into());
    }

    let [dict, tsv] = positional.as_slice() else {
        return Err(
            "usage: eval_sentences <dict> <tsv> [--baseline <file>] [--dump <file>] [--diff] \
             [--losses-only] [--no-categories]"
                .into(),
        );
    };

    Ok(Options {
        dict: dict.clone(),
        tsv: tsv.clone(),
        baseline,
        dump,
        diff,
        losses_only,
        no_categories,
    })
}

/// Classification of one evaluated row against the baseline output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiffKind {
    Win,
    Loss,
    Neutral,
    Miss,
}

fn classify_diff(
    ours_exact: bool,
    ours_dist: usize,
    base_exact: bool,
    base_dist: usize,
    is_tie: bool,
) -> Option<DiffKind> {
    if is_tie {
        return (!ours_exact).then_some(DiffKind::Miss);
    }
    if (ours_exact && !base_exact) || ours_dist < base_dist {
        Some(DiffKind::Win)
    } else if (base_exact && !ours_exact) || base_dist < ours_dist {
        Some(DiffKind::Loss)
    } else {
        Some(DiffKind::Neutral)
    }
}

fn levenshtein_chars(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let (a, b) = if a.len() < b.len() { (b, a) } else { (a, b) };
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

fn read_eval_tsv(path: &str) -> Result<Vec<Row>, Box<dyn std::error::Error>> {
    let text = std::fs::read_to_string(path)?;
    let mut rows = Vec::new();
    for (line_no, line) in text.lines().enumerate() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 2 {
            return Err(format!("{path}:{}: expected at least 2 columns", line_no + 1).into());
        }
        let category = cols
            .get(2)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        rows.push(Row {
            reading: cols[0].to_string(),
            expected: cols[1].to_string(),
            category,
        });
    }
    Ok(rows)
}

fn read_baseline_tsv(path: &str) -> Result<Vec<(String, String)>, Box<dyn std::error::Error>> {
    let text = std::fs::read_to_string(path)?;
    let mut rows = Vec::new();
    for (line_no, line) in text.lines().enumerate() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((reading, output)) = line.split_once('\t') else {
            return Err(format!("{path}:{}: expected reading\\toutput", line_no + 1).into());
        };
        rows.push((reading.to_string(), output.to_string()));
    }
    Ok(rows)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let opts = parse_args()?;
    let rows = read_eval_tsv(&opts.tsv)?;
    let baseline = match &opts.baseline {
        Some(path) => {
            let base = read_baseline_tsv(path)?;
            if base.len() != rows.len() {
                return Err(format!(
                    "baseline row count ({}) does not match eval TSV row count ({})",
                    base.len(),
                    rows.len()
                )
                .into());
            }
            for (i, (row, (base_reading, _))) in rows.iter().zip(base.iter()).enumerate() {
                if row.reading != *base_reading {
                    return Err(format!(
                        "row {} reading mismatch: eval={:?}, baseline={:?}",
                        i + 1,
                        row.reading,
                        base_reading
                    )
                    .into());
                }
            }
            Some(base)
        }
        None => None,
    };

    let engine = Engine::open(opts.dict.as_ref(), EngineConfig::default())?;
    let has_categories = !opts.no_categories && rows.iter().any(|r| r.category.is_some());

    let mut dump_writer = match &opts.dump {
        Some(path) => Some(BufWriter::new(File::create(path)?)),
        None => None,
    };

    let mut overall = Tally::default();
    let mut by_cat: BTreeMap<String, Tally> = BTreeMap::new();
    let mut latencies: Vec<Duration> = Vec::with_capacity(rows.len());
    let mut win_lines: Vec<String> = Vec::new();
    let mut loss_lines: Vec<String> = Vec::new();
    let mut neutral_lines: Vec<String> = Vec::new();
    let mut miss_lines: Vec<String> = Vec::new();

    for (i, row) in rows.iter().enumerate() {
        let start = Instant::now();
        let conv = engine.convert(&row.reading);
        let elapsed = start.elapsed();
        latencies.push(elapsed);

        let ours = conv.best().map_or("", |c| c.surface.as_str());
        if let Some(w) = dump_writer.as_mut() {
            writeln!(w, "{}\t{}", row.reading, ours)?;
        }

        let exp_chars = row.expected.chars().count();
        let ours_exact = ours == row.expected;
        let ours_dist = if ours_exact {
            0
        } else {
            levenshtein_chars(ours, &row.expected)
        };

        let base_out = baseline.as_ref().map(|b| b[i].1.as_str());
        let base_stats = base_out.map(|b| {
            let b_exact = b == row.expected;
            let b_dist = if b_exact {
                0
            } else {
                levenshtein_chars(b, &row.expected)
            };
            let is_tie = ours == b;
            let kind = classify_diff(ours_exact, ours_dist, b_exact, b_dist, is_tie);
            (b, b_exact, b_dist, is_tie, kind)
        });

        let update = |t: &mut Tally| {
            t.total += 1;
            t.ours_exact += usize::from(ours_exact);
            t.ours_edit_dist += ours_dist;
            t.expected_chars += exp_chars;
            if let Some((_, b_exact, b_dist, is_tie, kind)) = base_stats {
                t.base_exact += usize::from(b_exact);
                t.base_edit_dist += b_dist;
                t.wins += usize::from(kind == Some(DiffKind::Win));
                t.ties += usize::from(is_tie);
                t.losses += usize::from(kind == Some(DiffKind::Loss));
                t.changed += usize::from(!is_tie);
            }
        };

        update(&mut overall);
        if has_categories {
            let cat = row.category.as_deref().unwrap_or("(uncategorized)");
            update(by_cat.entry(cat.to_string()).or_default());
        }

        if opts.diff || opts.losses_only {
            if let Some((b, _, _, _, kind)) = base_stats {
                match kind {
                    Some(DiffKind::Win) => {
                        win_lines.push(format_diff_line("WIN ", row, b, ours));
                    }
                    Some(DiffKind::Loss) => {
                        loss_lines.push(format_diff_line("LOSS", row, b, ours));
                    }
                    Some(DiffKind::Neutral) => {
                        neutral_lines.push(format_diff_line("DIFF", row, b, ours));
                    }
                    Some(DiffKind::Miss) => miss_lines.push(format_miss_line(row, ours)),
                    None => {}
                }
            } else if !ours_exact {
                miss_lines.push(format_miss_line(row, ours));
            }
        }
    }

    if let Some(mut w) = dump_writer {
        w.flush()?;
    }

    if baseline.is_some() {
        if opts.losses_only {
            print_section("Regressions (LOSS)", &loss_lines, true);
        } else if opts.diff {
            print_section("Regressions (LOSS)", &loss_lines, false);
            print_section("Improvements (WIN)", &win_lines, false);
            print_section("Neutral diffs (DIFF)", &neutral_lines, false);
            print_section("Missed (tied with baseline)", &miss_lines, false);
        }
    } else if opts.diff {
        print_section("Missed", &miss_lines, false);
    }

    if baseline.is_some() {
        println!(
            "{:<20} {:>5} {:>12} {:>8} {:>12} {:>8} {:>5} {:>5} {:>5} {:>5}",
            "category",
            "cases",
            "ours exact",
            "charAcc",
            "base exact",
            "charAcc",
            "win",
            "tie",
            "loss",
            "chg"
        );
        for (cat, t) in &by_cat {
            print_baseline_row(cat, t);
        }
        print_baseline_row("ALL", &overall);
    } else {
        println!(
            "{:<20} {:>5} {:>12} {:>8}",
            "category", "cases", "exact", "charAcc"
        );
        for (cat, t) in &by_cat {
            print_row(cat, t);
        }
        print_row("ALL", &overall);
    }

    if !latencies.is_empty() {
        latencies.sort();
        let pct = |p: f64| latencies[((latencies.len() as f64 - 1.0) * p) as usize];
        println!(
            "latency p50 {:.2?}  p90 {:.2?}  p99 {:.2?}  max {:.2?}",
            pct(0.5),
            pct(0.9),
            pct(0.99),
            pct(1.0)
        );
    }

    Ok(())
}

fn print_row(label: &str, t: &Tally) {
    println!(
        "{label:<20} {:>5} {:>5} {:>5.1}% {:>7.2}%",
        t.total,
        t.ours_exact,
        t.ours_exact_pct(),
        t.ours_char_acc() * 100.0
    );
}

fn print_baseline_row(label: &str, t: &Tally) {
    println!(
        "{label:<20} {:>5} {:>5} {:>5.1}% {:>7.2}% {:>5} {:>5.1}% {:>7.2}% {:>5} {:>5} {:>5} {:>5}",
        t.total,
        t.ours_exact,
        t.ours_exact_pct(),
        t.ours_char_acc() * 100.0,
        t.base_exact,
        t.base_exact_pct(),
        t.base_char_acc() * 100.0,
        t.wins,
        t.ties,
        t.losses,
        t.changed
    );
}

fn format_diff_line(tag: &str, row: &Row, baseline: &str, ours: &str) -> String {
    format!(
        "[{tag}] {}\n  expected: {}\n  baseline: {}\n  ours:     {}",
        row.reading, row.expected, baseline, ours
    )
}

fn format_miss_line(row: &Row, ours: &str) -> String {
    format!(
        "[MISS] {}\n  expected: {}\n  ours:     {}",
        row.reading, row.expected, ours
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

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> impl Iterator<Item = String> {
        items.iter().map(|s| (*s).to_string())
    }

    #[test]
    fn parses_legacy_positional_arguments() {
        let opts = parse_args_from(args(&["dict.dic", "eval.tsv"])).unwrap();
        assert_eq!(opts.dict, "dict.dic");
        assert_eq!(opts.tsv, "eval.tsv");
        assert!(opts.baseline.is_none());
        assert!(opts.dump.is_none());
        assert!(!opts.diff);
        assert!(!opts.losses_only);
        assert!(!opts.no_categories);
    }

    #[test]
    fn parses_new_options() {
        let opts = parse_args_from(args(&[
            "dict.dic",
            "eval.tsv",
            "--baseline",
            "base.tsv",
            "--dump",
            "out.tsv",
            "--diff",
            "--losses-only",
            "--no-categories",
        ]))
        .unwrap();
        assert_eq!(opts.baseline.as_deref(), Some("base.tsv"));
        assert_eq!(opts.dump.as_deref(), Some("out.tsv"));
        assert!(opts.diff);
        assert!(opts.losses_only);
        assert!(opts.no_categories);
    }

    #[test]
    fn losses_only_requires_baseline() {
        let err = parse_args_from(args(&["dict.dic", "eval.tsv", "--losses-only"]))
            .err()
            .expect("--losses-only without --baseline must fail");
        assert!(err.to_string().contains("--baseline"));
    }

    #[test]
    fn options_requiring_values_fail_when_missing() {
        assert!(parse_args_from(args(&["dict.dic", "eval.tsv", "--baseline"])).is_err());
        assert!(parse_args_from(args(&["dict.dic", "eval.tsv", "--dump"])).is_err());
    }

    #[test]
    fn unknown_option_is_rejected() {
        let err = parse_args_from(args(&["dict.dic", "eval.tsv", "--nope"]))
            .err()
            .expect("unknown option must fail");
        assert!(err.to_string().contains("--nope"));
    }

    #[test]
    fn classifies_exact_and_near_miss_diffs() {
        // Ours is exact, baseline is not: improvement.
        assert_eq!(classify_diff(true, 0, false, 2, false), Some(DiffKind::Win));
        // Baseline is exact, ours is not: regression.
        assert_eq!(
            classify_diff(false, 2, true, 0, false),
            Some(DiffKind::Loss)
        );
        // Both wrong with the same edit distance: neutral.
        assert_eq!(
            classify_diff(false, 1, false, 1, false),
            Some(DiffKind::Neutral)
        );
        // Closer to the expected text wins.
        assert_eq!(
            classify_diff(false, 1, false, 2, false),
            Some(DiffKind::Win)
        );
        assert_eq!(
            classify_diff(false, 2, false, 1, false),
            Some(DiffKind::Loss)
        );
    }

    #[test]
    fn classifies_tied_rows() {
        // A tie that is still incorrect is a missed case.
        assert_eq!(
            classify_diff(false, 1, false, 1, true),
            Some(DiffKind::Miss)
        );
        // A correct tie is not reported at all.
        assert_eq!(classify_diff(true, 0, true, 0, true), None);
    }
}
