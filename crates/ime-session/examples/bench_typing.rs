//! Measures the per-key latency of `Session::handle(Key::Char)` on long romaji
//! sentences.
//!
//! cargo run --release -p ime-session --example bench_typing -- <dict.dic> \
//!     [--romaji <keys>] [--repeats <N>] [--no-typo] [--no-prediction] \
//!     [--compare] [--breakdown]
//!
//! Without `--romaji`, three built-in 70-90 key sentences are measured. One
//! warm-up run per mode is performed before the measured repeats; the reported
//! latency is one `Session::handle(Key::Char)` call (including conversion and
//! prediction work).

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ime_core::{Candidate, Composer, Engine, EngineConfig, Settings};
use ime_session::{Key, Session};

/// Realistic long sentences used when `--romaji` is not supplied.
const DEFAULT_ROMAJI: [&str; 3] = [
    "raisyuunomokuyoubiniokonawarerukaiginoshiryouwokinyoubimadeniokutteitadakemasudesyouka",
    "goteianitadaitanaiyounitsuite,syanaidekentoushitakekka,ichibusyuuseiwoonegaishitai",
    "ekimaeniatarashikudekitara-mennyasan,totemoninkigaarurashiikarakondoissyonikouyo",
];

/// Default number of measured repeats.
const DEFAULT_REPEATS: usize = 3;

/// `Session::update_prediction` appends at most this many typo candidates.
const MAX_TYPO_CANDIDATES: usize = 3;
/// `Session::update_prediction` converts the whole input first from this length.
const REALTIME_FIRST_CHARS: usize = 4;

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
struct Options {
    dict: String,
    romaji: Option<String>,
    repeats: usize,
    no_typo: bool,
    no_prediction: bool,
    compare: bool,
    breakdown: bool,
}

fn usage() -> &'static str {
    "usage: bench_typing <dict.dic> [--romaji <keys>] [--repeats <N>] [--no-typo] \
     [--no-prediction] [--compare] [--breakdown]"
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
    let mut romaji = None;
    let mut repeats = DEFAULT_REPEATS;
    let mut no_typo = false;
    let mut no_prediction = false;
    let mut compare = false;
    let mut breakdown = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--romaji" => {
                let value = args.next().ok_or("--romaji requires a key sequence")?;
                romaji = Some(value);
            }
            "--repeats" => {
                let value = args.next().ok_or("--repeats requires a number")?;
                let parsed: usize = value
                    .parse()
                    .map_err(|_| format!("invalid --repeats: {value}"))?;
                if parsed == 0 {
                    return Err("--repeats must be greater than 0".into());
                }
                repeats = parsed;
            }
            "--no-typo" => no_typo = true,
            "--no-prediction" => no_prediction = true,
            "--compare" => compare = true,
            "--breakdown" => breakdown = true,
            s if s.starts_with("--") => {
                return Err(format!("unknown option: {s}").into());
            }
            _ => positional.push(arg),
        }
    }

    let [dict] = positional.as_slice() else {
        return Err(usage().into());
    };

    Ok(Options {
        dict: dict.clone(),
        romaji,
        repeats,
        no_typo,
        no_prediction,
        compare,
        breakdown,
    })
}

/// One measurement configuration.
struct ModeSpec {
    label: &'static str,
    settings: Settings,
}

fn selected_modes(opts: &Options) -> Vec<ModeSpec> {
    if opts.compare {
        return vec![
            ModeSpec {
                label: "default",
                settings: Settings::default(),
            },
            ModeSpec {
                label: "typo_correction_enabled=false",
                settings: Settings {
                    typo_correction_enabled: false,
                    ..Settings::default()
                },
            },
            ModeSpec {
                label: "prediction_enabled=false",
                settings: Settings {
                    prediction_enabled: false,
                    ..Settings::default()
                },
            },
        ];
    }

    let mut settings = Settings::default();
    if opts.no_typo {
        settings.typo_correction_enabled = false;
    }
    if opts.no_prediction {
        settings.prediction_enabled = false;
    }
    let label = match (opts.no_typo, opts.no_prediction) {
        (false, false) => "default",
        (true, false) => "typo_correction_enabled=false",
        (false, true) => "prediction_enabled=false",
        (true, true) => "typo_correction_enabled=false,prediction_enabled=false",
    };
    vec![ModeSpec { label, settings }]
}

fn inputs(opts: &Options) -> Vec<String> {
    match &opts.romaji {
        Some(input) => vec![input.clone()],
        None => DEFAULT_ROMAJI.iter().map(|s| (*s).to_string()).collect(),
    }
}

// ---------------------------------------------------------------------------
// Latency measurement
// ---------------------------------------------------------------------------

/// Percentiles computed as `((len as f64 - 1.0) * p) as usize` over a sorted
/// copy of `latencies`, matching `eval_sentences` and `eval_typo`.
fn percentiles(latencies: &[Duration]) -> (Duration, Duration, Duration, Duration) {
    if latencies.is_empty() {
        return (
            Duration::ZERO,
            Duration::ZERO,
            Duration::ZERO,
            Duration::ZERO,
        );
    }
    let mut sorted = latencies.to_vec();
    sorted.sort_unstable();
    let at = |p: f64| sorted[((sorted.len() as f64 - 1.0) * p) as usize];
    (at(0.5), at(0.9), at(0.99), at(1.0))
}

fn type_input(session: &mut Session<Arc<Engine>>, input: &str) {
    for c in input.chars() {
        session.handle(Key::Char(c));
    }
}

/// Types every input `repeats` times with fresh sessions, discarding one
/// warm-up run of the same inputs first. Returns one latency per key press.
fn measure_mode(
    engine: &Arc<Engine>,
    spec: &ModeSpec,
    inputs: &[String],
    repeats: usize,
) -> Vec<Duration> {
    for input in inputs {
        let mut session = Session::with_settings(Arc::clone(engine), spec.settings);
        type_input(&mut session, input);
    }

    let keys_per_run: usize = inputs.iter().map(|s| s.chars().count()).sum();
    let mut latencies = Vec::with_capacity(keys_per_run * repeats);
    for _ in 0..repeats {
        for input in inputs {
            let mut session = Session::with_settings(Arc::clone(engine), spec.settings);
            for c in input.chars() {
                let start = Instant::now();
                session.handle(Key::Char(c));
                latencies.push(start.elapsed());
            }
        }
    }
    latencies
}

fn print_result(label: &str, latencies: &[Duration]) {
    let (p50, p90, p99, max) = percentiles(latencies);
    let total: Duration = latencies.iter().copied().sum();
    println!(
        "{label:<36} {:>6} {total:>12.2?} {p50:>12.2?} {p90:>12.2?} {p99:>12.2?} {max:>12.2?}",
        latencies.len()
    );
}

// ---------------------------------------------------------------------------
// Breakdown
// ---------------------------------------------------------------------------

struct KeyTiming {
    index: usize,
    ch: char,
    reading_chars: usize,
    convert: Duration,
    predict: Duration,
    correct_typos: Duration,
    typo_called: bool,
}

impl KeyTiming {
    fn total(&self) -> Duration {
        self.convert + self.predict + self.correct_typos
    }
}

/// Times the individual calls `Session::update_prediction` makes for one key:
/// `convert`, `predict`, and (when its conditions hold) `correct_typos`.
fn timed_update_prediction(
    engine: &Engine,
    composer: &Composer,
    settings: Settings,
    reading: &str,
) -> (Duration, Duration, Duration, bool) {
    if !settings.prediction_enabled {
        return (Duration::ZERO, Duration::ZERO, Duration::ZERO, false);
    }

    let limit = settings.prediction_count;

    let start = Instant::now();
    let conversion = engine
        .convert(reading)
        .candidates
        .into_iter()
        .next()
        .filter(|c| c.surface != reading);
    let convert = start.elapsed();

    let start = Instant::now();
    let completions = engine.predict(reading, limit);
    let predict = start.elapsed();
    let had_completions = !completions.is_empty();

    let long = reading.chars().count() >= REALTIME_FIRST_CHARS;
    let (first, rest) = if long {
        (conversion, None)
    } else {
        (None, conversion)
    };
    let mut items: Vec<Candidate> = Vec::with_capacity(limit);
    for c in first.into_iter().chain(completions).chain(rest) {
        if items.len() < limit && !items.iter().any(|i| i.surface == c.surface) {
            items.push(c);
        }
    }

    let has_internal_ascii = reading.bytes().any(|b| b.is_ascii_alphabetic());
    let (correct_typos, typo_called) = if settings.typo_correction_enabled
        && items.len() < limit
        && (has_internal_ascii || !had_completions)
    {
        let typo_limit = (limit - items.len()).min(MAX_TYPO_CANDIDATES);
        let raw_keys = composer.raw_keys();
        let start = Instant::now();
        engine.correct_typos(&raw_keys, settings.romaji(), typo_limit);
        (start.elapsed(), true)
    } else {
        (Duration::ZERO, false)
    };

    (convert, predict, correct_typos, typo_called)
}

fn print_breakdown(engine: &Engine, settings: Settings, input: &str) {
    println!(
        "\n--- breakdown: first input ({} keys) ---",
        input.chars().count()
    );
    println!(
        "{:>4} {:>5} {:>7} {:>12} {:>12} {:>12} {:>12}",
        "key", "char", "kana", "convert", "predict", "correct", "total"
    );

    let mut composer = Composer::with_config(settings.romaji());
    let mut timings = Vec::with_capacity(input.chars().count());
    for (index, ch) in input.chars().enumerate() {
        composer.push(ch);
        let finished = composer.peek_finished();
        let reading = finished.trim_end_matches(|c: char| c.is_ascii_alphabetic());
        let reading_chars = reading.chars().count();
        let timing = if reading_chars < settings.prediction_min_chars {
            KeyTiming {
                index: index + 1,
                ch,
                reading_chars,
                convert: Duration::ZERO,
                predict: Duration::ZERO,
                correct_typos: Duration::ZERO,
                typo_called: false,
            }
        } else {
            let (convert, predict, correct_typos, typo_called) =
                timed_update_prediction(engine, &composer, settings, reading);
            KeyTiming {
                index: index + 1,
                ch,
                reading_chars,
                convert,
                predict,
                correct_typos,
                typo_called,
            }
        };
        println!(
            "{:>4} {:>5} {:>7} {:>12.2?} {:>12.2?} {:>12.2?} {:>12.2?}",
            timing.index,
            timing.ch,
            timing.reading_chars,
            timing.convert,
            timing.predict,
            timing.correct_typos,
            timing.total()
        );
        timings.push(timing);
    }

    timings.sort_by_key(|t| std::cmp::Reverse(t.total()));
    println!("\nslowest keys:");
    for timing in timings.iter().take(10) {
        println!(
            "#{} {:?} kana={} convert={:.2?} predict={:.2?} correct={:.2?} (called: {}) \
             total={:.2?}",
            timing.index,
            timing.ch,
            timing.reading_chars,
            timing.convert,
            timing.predict,
            timing.correct_typos,
            timing.typo_called,
            timing.total()
        );
    }
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let opts = parse_args()?;

    let open_start = Instant::now();
    let engine = Engine::open(Path::new(&opts.dict), EngineConfig::default())?;
    let open_time = open_start.elapsed();

    let inputs = inputs(&opts);
    let modes = selected_modes(&opts);

    println!("dictionary: {}", opts.dict);
    println!("Engine::open: {open_time:.2?}");
    println!("inputs: {}  repeats: {}", inputs.len(), opts.repeats);
    println!(
        "{:<36} {:>6} {:>12} {:>12} {:>12} {:>12} {:>12}",
        "mode", "keys", "total", "p50", "p90", "p99", "max"
    );

    let engine = Arc::new(engine);
    for spec in &modes {
        let latencies = measure_mode(&engine, spec, &inputs, opts.repeats);
        print_result(spec.label, &latencies);
    }

    if opts.breakdown {
        let settings = modes.first().map_or_else(Settings::default, |m| m.settings);
        print_breakdown(&engine, settings, &inputs[0]);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> impl Iterator<Item = String> {
        items.iter().map(|s| (*s).to_string())
    }

    #[test]
    fn parses_default_options() {
        let opts = parse_args_from(args(&["dict.dic"])).unwrap();
        assert_eq!(opts.dict, "dict.dic");
        assert!(opts.romaji.is_none());
        assert_eq!(opts.repeats, DEFAULT_REPEATS);
        assert!(!opts.no_typo);
        assert!(!opts.no_prediction);
        assert!(!opts.compare);
        assert!(!opts.breakdown);
    }

    #[test]
    fn parses_every_option() {
        let opts = parse_args_from(args(&[
            "dict.dic",
            "--romaji",
            "kyouhaiitenkidesu",
            "--repeats",
            "7",
            "--no-typo",
            "--no-prediction",
            "--compare",
            "--breakdown",
        ]))
        .unwrap();
        assert_eq!(opts.dict, "dict.dic");
        assert_eq!(opts.romaji.as_deref(), Some("kyouhaiitenkidesu"));
        assert_eq!(opts.repeats, 7);
        assert!(opts.no_typo);
        assert!(opts.no_prediction);
        assert!(opts.compare);
        assert!(opts.breakdown);
    }

    #[test]
    fn rejects_bad_arguments() {
        assert!(parse_args_from(args(&[])).is_err());
        assert!(parse_args_from(args(&["dict.dic", "extra"])).is_err());
        assert!(parse_args_from(args(&["dict.dic", "--unknown"])).is_err());
        assert!(parse_args_from(args(&["dict.dic", "--romaji"])).is_err());
        assert!(parse_args_from(args(&["dict.dic", "--repeats"])).is_err());
        assert!(parse_args_from(args(&["dict.dic", "--repeats", "0"])).is_err());
        assert!(parse_args_from(args(&["dict.dic", "--repeats", "x"])).is_err());
    }

    #[test]
    fn percentiles_are_zero_for_no_latencies() {
        assert_eq!(
            percentiles(&[]),
            (
                Duration::ZERO,
                Duration::ZERO,
                Duration::ZERO,
                Duration::ZERO
            )
        );
    }

    #[test]
    fn percentiles_return_the_only_value() {
        let latency = Duration::from_millis(7);
        assert_eq!(
            percentiles(&[latency]),
            (latency, latency, latency, latency)
        );
    }

    #[test]
    fn percentiles_sort_and_use_the_nearest_index() {
        let mut latencies: Vec<Duration> = (1..=10).map(Duration::from_millis).collect();
        latencies.reverse();
        assert_eq!(
            percentiles(&latencies),
            (
                Duration::from_millis(5),
                Duration::from_millis(9),
                Duration::from_millis(9),
                Duration::from_millis(10)
            )
        );
    }

    #[test]
    fn built_in_romaji_are_70_to_90_keys() {
        for input in DEFAULT_ROMAJI {
            let keys = input.chars().count();
            assert!((70..=90).contains(&keys), "{input}: {keys} keys");
        }
    }
}
