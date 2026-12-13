//! Evaluates romaji typo correction: Top-1/Top-K recall on artificial typos,
//! the false-correction rate on clean input, and latency.
//!
//! cargo run --release -p ime-core --example eval_typo -- <dict.dic> <eval.tsv> \
//!     [--mode words|sentences] [--limit 5] [--seed 42] [--verbose]
//!
//! The TSV has the same `reading\texpected[\tcategory]` layout as
//! `data/eval/everyday_modern.tsv`; empty lines and `#` comments are skipped.
//! `--mode words` converts every row and extracts unique `(reading, surface)`
//! pairs from the bunsetsu and from content words of three or more characters.
//! `--mode sentences` evaluates each row directly, skipping rows whose romaji
//! is longer than the corrector's 28-byte input limit.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use ime_core::typo::qwerty_neighbors;
use ime_core::{Candidate, Engine, EngineConfig, RomajiConfig, romaji_to_hiragana};

/// Longest raw romaji accepted by `Engine::correct_typos`.
const MAX_ROMAJI_LEN: usize = 28;
/// Attempts per artificial typo before giving up on a candidate.
const TYPO_ATTEMPTS: usize = 16;

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Words,
    Sentences,
}

#[derive(Debug, PartialEq, Eq)]
struct Options {
    dict: String,
    tsv: String,
    mode: Mode,
    limit: usize,
    seed: u64,
    verbose: bool,
}

fn usage() -> &'static str {
    "usage: eval_typo <dict.dic> <eval.tsv> [--mode words|sentences] [--limit 5] \
     [--seed 42] [--verbose]"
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
    let mut mode = Mode::Words;
    let mut limit: usize = 5;
    let mut seed: u64 = 42;
    let mut verbose = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--mode" => {
                let value = args.next().ok_or("--mode requires words or sentences")?;
                mode = match value.as_str() {
                    "words" => Mode::Words,
                    "sentences" => Mode::Sentences,
                    other => {
                        return Err(format!(
                            "invalid --mode: {other} (expected words or sentences)"
                        )
                        .into());
                    }
                };
            }
            "--limit" => {
                let value = args.next().ok_or("--limit requires a number")?;
                limit = value
                    .parse()
                    .map_err(|_| format!("invalid --limit: {value}"))?;
            }
            "--seed" => {
                let value = args.next().ok_or("--seed requires a number")?;
                seed = value
                    .parse()
                    .map_err(|_| format!("invalid --seed: {value}"))?;
            }
            "--verbose" => verbose = true,
            s if s.starts_with("--") => {
                return Err(format!("unknown option: {s}").into());
            }
            _ => positional.push(arg),
        }
    }

    let [dict, tsv] = positional.as_slice() else {
        return Err(usage().into());
    };

    Ok(Options {
        dict: dict.clone(),
        tsv: tsv.clone(),
        mode,
        limit,
        seed,
        verbose,
    })
}

// ---------------------------------------------------------------------------
// Hiragana to canonical romaji
// ---------------------------------------------------------------------------

/// Two-character yoon, foreign-sound, and small-kana combinations. Keeping
/// these before the single-kana table makes the longest match win.
const KANA_ROMAJI: &[(&str, &str)] = &[
    ("きゃ", "kya"),
    ("きゅ", "kyu"),
    ("きょ", "kyo"),
    ("きぇ", "kye"),
    ("きぃ", "kyi"),
    ("ぎゃ", "gya"),
    ("ぎゅ", "gyu"),
    ("ぎょ", "gyo"),
    ("ぎぇ", "gye"),
    ("ぎぃ", "gyi"),
    ("しゃ", "sha"),
    ("しゅ", "shu"),
    ("しょ", "sho"),
    ("しぇ", "she"),
    ("じゃ", "ja"),
    ("じゅ", "ju"),
    ("じょ", "jo"),
    ("じぇ", "je"),
    ("ちゃ", "cha"),
    ("ちゅ", "chu"),
    ("ちょ", "cho"),
    ("ちぇ", "che"),
    ("ぢゃ", "dya"),
    ("ぢゅ", "dyu"),
    ("ぢょ", "dyo"),
    ("にゃ", "nya"),
    ("にゅ", "nyu"),
    ("にょ", "nyo"),
    ("にぇ", "nye"),
    ("にぃ", "nyi"),
    ("ひゃ", "hya"),
    ("ひゅ", "hyu"),
    ("ひょ", "hyo"),
    ("ひぇ", "hye"),
    ("ひぃ", "hyi"),
    ("びゃ", "bya"),
    ("びゅ", "byu"),
    ("びょ", "byo"),
    ("びぇ", "bye"),
    ("びぃ", "byi"),
    ("ぴゃ", "pya"),
    ("ぴゅ", "pyu"),
    ("ぴょ", "pyo"),
    ("ぴぇ", "pye"),
    ("ぴぃ", "pyi"),
    ("みゃ", "mya"),
    ("みゅ", "myu"),
    ("みょ", "myo"),
    ("みぇ", "mye"),
    ("みぃ", "myi"),
    ("りゃ", "rya"),
    ("りゅ", "ryu"),
    ("りょ", "ryo"),
    ("りぇ", "rye"),
    ("りぃ", "ryi"),
    ("ふぁ", "fa"),
    ("ふぃ", "fi"),
    ("ふぇ", "fe"),
    ("ふぉ", "fo"),
    ("ふゅ", "fyu"),
    ("てゃ", "tha"),
    ("てぃ", "thi"),
    ("てゅ", "thu"),
    ("てぇ", "the"),
    ("てょ", "tho"),
    ("でゃ", "dha"),
    ("でぃ", "dhi"),
    ("でゅ", "dhu"),
    ("でぇ", "dhe"),
    ("でょ", "dho"),
    ("とぅ", "twu"),
    ("どぅ", "dwu"),
    ("うぃ", "wi"),
    ("うぇ", "we"),
    ("いぇ", "ye"),
    ("つぁ", "tsa"),
    ("つぃ", "tsi"),
    ("つぇ", "tse"),
    ("つぉ", "tso"),
    ("ゔぁ", "va"),
    ("ゔぃ", "vi"),
    ("ゔぇ", "ve"),
    ("ゔぉ", "vo"),
    ("あ", "a"),
    ("い", "i"),
    ("う", "u"),
    ("え", "e"),
    ("お", "o"),
    ("か", "ka"),
    ("き", "ki"),
    ("く", "ku"),
    ("け", "ke"),
    ("こ", "ko"),
    ("が", "ga"),
    ("ぎ", "gi"),
    ("ぐ", "gu"),
    ("げ", "ge"),
    ("ご", "go"),
    ("さ", "sa"),
    ("し", "shi"),
    ("す", "su"),
    ("せ", "se"),
    ("そ", "so"),
    ("ざ", "za"),
    ("じ", "ji"),
    ("ず", "zu"),
    ("ぜ", "ze"),
    ("ぞ", "zo"),
    ("た", "ta"),
    ("ち", "chi"),
    ("つ", "tsu"),
    ("て", "te"),
    ("と", "to"),
    ("だ", "da"),
    ("ぢ", "di"),
    ("づ", "du"),
    ("で", "de"),
    ("ど", "do"),
    ("な", "na"),
    ("に", "ni"),
    ("ぬ", "nu"),
    ("ね", "ne"),
    ("の", "no"),
    ("は", "ha"),
    ("ひ", "hi"),
    ("ふ", "fu"),
    ("へ", "he"),
    ("ほ", "ho"),
    ("ば", "ba"),
    ("び", "bi"),
    ("ぶ", "bu"),
    ("べ", "be"),
    ("ぼ", "bo"),
    ("ぱ", "pa"),
    ("ぴ", "pi"),
    ("ぷ", "pu"),
    ("ぺ", "pe"),
    ("ぽ", "po"),
    ("ま", "ma"),
    ("み", "mi"),
    ("む", "mu"),
    ("め", "me"),
    ("も", "mo"),
    ("や", "ya"),
    ("ゆ", "yu"),
    ("よ", "yo"),
    ("ら", "ra"),
    ("り", "ri"),
    ("る", "ru"),
    ("れ", "re"),
    ("ろ", "ro"),
    ("わ", "wa"),
    ("を", "wo"),
    ("ゔ", "vu"),
    ("ぁ", "xa"),
    ("ぃ", "xi"),
    ("ぅ", "xu"),
    ("ぇ", "xe"),
    ("ぉ", "xo"),
    ("ゃ", "xya"),
    ("ゅ", "xyu"),
    ("ょ", "xyo"),
    ("ゎ", "xwa"),
    ("ゕ", "xka"),
    ("ゖ", "xke"),
];

/// Longest kana-to-romaji entry starting at `pos`.
fn lookup_kana(reading: &str, pos: usize) -> Option<(&'static str, usize)> {
    let rest = &reading[pos..];
    let mut best: Option<(&'static str, usize)> = None;
    for &(kana, romaji) in KANA_ROMAJI {
        if rest.starts_with(kana) {
            let len = kana.len();
            if best.is_none_or(|(_, best_len)| len > best_len) {
                best = Some((romaji, len));
            }
        }
    }
    best
}

fn is_hiragana(c: char) -> bool {
    matches!(c, '\u{3041}'..='\u{3096}' | 'ー')
}

fn is_vowel_row(c: char) -> bool {
    matches!(c, 'あ' | 'い' | 'う' | 'え' | 'お')
}

fn is_ya_row(c: char) -> bool {
    matches!(c, 'や' | 'ゆ' | 'よ')
}

fn is_na_row(c: char) -> bool {
    matches!(c, 'な' | 'に' | 'ぬ' | 'ね' | 'の')
}

/// Converts a kana reading to canonical lowercase romaji.
///
/// Only hiragana and `ー` are accepted. The result is returned only when
/// `romaji_to_hiragana` gives the original reading back, so every adopted test
/// case is typed exactly by the engine's own composer.
fn hiragana_to_romaji(reading: &str) -> Option<String> {
    if reading.chars().any(|c| !is_hiragana(c)) {
        return None;
    }

    let mut out = String::with_capacity(reading.len() * 2);
    let mut pos = 0usize;
    while pos < reading.len() {
        let rest = &reading[pos..];
        let mut chars = rest.chars();
        let first = chars.next()?;

        if first == 'ー' {
            out.push('-');
            pos += first.len_utf8();
            continue;
        }

        if first == 'っ' {
            let next_pos = pos + first.len_utf8();
            let (next_romaji, next_len) = lookup_kana(reading, next_pos)?;
            let next_char = reading[next_pos..].chars().next()?;
            if next_char == 'ち' {
                out.push('t');
            } else {
                let consonant = next_romaji.chars().next()?;
                if !consonant.is_ascii_alphabetic()
                    || matches!(consonant, 'a' | 'i' | 'u' | 'e' | 'o')
                {
                    return None;
                }
                out.push(consonant);
            }
            out.push_str(next_romaji);
            pos = next_pos + next_len;
            continue;
        }

        if first == 'ん' {
            let next_pos = pos + first.len_utf8();
            let next = reading[next_pos..].chars().next();
            let double = match next {
                None => true,
                Some(c) => is_vowel_row(c) || is_ya_row(c) || is_na_row(c),
            };
            out.push_str(if double { "nn" } else { "n" });
            pos += first.len_utf8();
            continue;
        }

        let (romaji, len) = lookup_kana(reading, pos)?;
        out.push_str(romaji);
        pos += len;
    }

    if romaji_to_hiragana(&out) == reading {
        Some(out)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Deterministic typo generation
// ---------------------------------------------------------------------------

/// SplitMix64: a tiny deterministic PRNG so runs are reproducible from `--seed`
/// without adding a crate dependency.
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        SplitMix64 { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        debug_assert!(n > 0);
        (self.next_u64() % n as u64) as usize
    }
}

fn is_valid_typo(original: &str, mutated: &str, reading: &str) -> bool {
    mutated != original && romaji_to_hiragana(mutated) != reading
}

/// Replaces one character with a physical QWERTY neighbour.
fn adjacent_sub(romaji: &str, reading: &str, rng: &mut SplitMix64) -> Option<String> {
    let bytes = romaji.as_bytes();
    let positions: Vec<usize> = (0..bytes.len())
        .filter(|&i| !qwerty_neighbors(bytes[i]).is_empty())
        .collect();
    if positions.is_empty() {
        return None;
    }
    for _ in 0..TYPO_ATTEMPTS {
        let pos = positions[rng.below(positions.len())];
        let neighbors = qwerty_neighbors(bytes[pos]);
        let replacement = neighbors[rng.below(neighbors.len())];
        let mut out = bytes.to_vec();
        out[pos] = replacement;
        let mutated = String::from_utf8(out).ok()?;
        if is_valid_typo(romaji, &mutated, reading) {
            return Some(mutated);
        }
    }
    None
}

/// Swaps two adjacent, different characters.
fn transposition(romaji: &str, reading: &str, rng: &mut SplitMix64) -> Option<String> {
    let bytes = romaji.as_bytes();
    let positions: Vec<usize> = (0..bytes.len().saturating_sub(1))
        .filter(|&i| bytes[i] != bytes[i + 1])
        .collect();
    if positions.is_empty() {
        return None;
    }
    for _ in 0..TYPO_ATTEMPTS {
        let pos = positions[rng.below(positions.len())];
        let mut out = bytes.to_vec();
        out.swap(pos, pos + 1);
        let mutated = String::from_utf8(out).ok()?;
        if is_valid_typo(romaji, &mutated, reading) {
            return Some(mutated);
        }
    }
    None
}

/// Inserts one extra key (the character itself or a neighbour) before a
/// randomly chosen position; a deletion corrects it.
fn extra_key(romaji: &str, reading: &str, rng: &mut SplitMix64) -> Option<String> {
    let bytes = romaji.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    for _ in 0..TYPO_ATTEMPTS {
        let pos = rng.below(bytes.len());
        let original = bytes[pos];
        let neighbors = qwerty_neighbors(original);
        let choice = rng.below(1 + neighbors.len());
        let inserted = if choice == 0 {
            original
        } else {
            neighbors[choice - 1]
        };
        let mut out = Vec::with_capacity(bytes.len() + 1);
        out.extend_from_slice(&bytes[..pos]);
        out.push(inserted);
        out.extend_from_slice(&bytes[pos..]);
        let mutated = String::from_utf8(out).ok()?;
        if is_valid_typo(romaji, &mutated, reading) {
            return Some(mutated);
        }
    }
    None
}

/// Deletes one random character; an insertion corrects it.
fn missing_key(romaji: &str, reading: &str, rng: &mut SplitMix64) -> Option<String> {
    let bytes = romaji.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    for _ in 0..TYPO_ATTEMPTS {
        let pos = rng.below(bytes.len());
        let mut out = Vec::with_capacity(bytes.len() - 1);
        out.extend_from_slice(&bytes[..pos]);
        out.extend_from_slice(&bytes[pos + 1..]);
        let mutated = String::from_utf8(out).ok()?;
        if is_valid_typo(romaji, &mutated, reading) {
            return Some(mutated);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Evaluation
// ---------------------------------------------------------------------------

struct Row {
    reading: String,
    expected: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TypoKind {
    AdjacentSub,
    Transposition,
    ExtraKey,
    MissingKey,
}

impl TypoKind {
    const ALL: [TypoKind; 4] = [
        TypoKind::AdjacentSub,
        TypoKind::Transposition,
        TypoKind::ExtraKey,
        TypoKind::MissingKey,
    ];

    fn label(self) -> &'static str {
        match self {
            TypoKind::AdjacentSub => "adjacent_sub",
            TypoKind::Transposition => "transposition",
            TypoKind::ExtraKey => "extra_key",
            TypoKind::MissingKey => "missing_key",
        }
    }

    fn index(self) -> usize {
        match self {
            TypoKind::AdjacentSub => 0,
            TypoKind::Transposition => 1,
            TypoKind::ExtraKey => 2,
            TypoKind::MissingKey => 3,
        }
    }
}

struct CleanCase {
    reading: String,
    surface: String,
    romaji: String,
}

struct TypoCase {
    kind: TypoKind,
    reading: String,
    surface: String,
    romaji: String,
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
        rows.push(Row {
            reading: cols[0].to_string(),
            expected: cols[1].to_string(),
        });
    }
    Ok(rows)
}

fn push_clean_case(
    seen: &mut HashSet<(String, String)>,
    cases: &mut Vec<CleanCase>,
    reading: &str,
    surface: &str,
) {
    if reading.is_empty() || surface.is_empty() {
        return;
    }
    if !seen.insert((reading.to_string(), surface.to_string())) {
        return;
    }
    if let Some(romaji) = hiragana_to_romaji(reading) {
        cases.push(CleanCase {
            reading: reading.to_string(),
            surface: surface.to_string(),
            romaji,
        });
    }
}

/// `--mode words`: converts each row and takes the best surface of every
/// bunsetsu plus its content words of three or more characters.
fn extract_word_cases(engine: &Engine, rows: &[Row]) -> Vec<CleanCase> {
    let mut seen = HashSet::new();
    let mut cases = Vec::new();
    for row in rows {
        let conversion = engine.convert(&row.reading);
        for segment in &conversion.segments {
            let Some(best) = segment.candidates.first() else {
                continue;
            };
            push_clean_case(&mut seen, &mut cases, &segment.reading, &best.surface);
            for (reading, surface) in &best.words {
                if reading.chars().count() >= 3 {
                    push_clean_case(&mut seen, &mut cases, reading, surface);
                }
            }
        }
    }
    cases
}

/// `--mode sentences`: uses each row as-is, dropping rows outside the
/// corrector's 28-byte romaji input range. Returns the cases, the number of
/// rows skipped for being too long, and the number of rows that contain
/// characters other than hiragana and `ー` (punctuation, for example).
fn extract_sentence_cases(rows: &[Row]) -> (Vec<CleanCase>, usize, usize) {
    let mut cases = Vec::new();
    let mut too_long = 0usize;
    let mut unsupported = 0usize;
    for row in rows {
        match hiragana_to_romaji(&row.reading) {
            Some(romaji) if romaji.len() > MAX_ROMAJI_LEN => too_long += 1,
            Some(romaji) => cases.push(CleanCase {
                reading: row.reading.clone(),
                surface: row.expected.clone(),
                romaji,
            }),
            None => {
                // Punctuation cannot be typed as romaji. Measure only the kana
                // to tell "too long" apart from genuinely unsupported input.
                let kana: String = row.reading.chars().filter(|&c| is_hiragana(c)).collect();
                match hiragana_to_romaji(&kana) {
                    Some(romaji) if romaji.len() > MAX_ROMAJI_LEN => too_long += 1,
                    _ => unsupported += 1,
                }
            }
        }
    }
    (cases, too_long, unsupported)
}

fn generate_typo_cases(clean: &[CleanCase], seed: u64) -> Vec<TypoCase> {
    let mut rng = SplitMix64::new(seed);
    let mut cases = Vec::with_capacity(clean.len() * TypoKind::ALL.len());
    for case in clean {
        for kind in TypoKind::ALL {
            let mutated = match kind {
                TypoKind::AdjacentSub => adjacent_sub(&case.romaji, &case.reading, &mut rng),
                TypoKind::Transposition => transposition(&case.romaji, &case.reading, &mut rng),
                TypoKind::ExtraKey => extra_key(&case.romaji, &case.reading, &mut rng),
                TypoKind::MissingKey => missing_key(&case.romaji, &case.reading, &mut rng),
            };
            if let Some(romaji) = mutated {
                cases.push(TypoCase {
                    kind,
                    reading: case.reading.clone(),
                    surface: case.surface.clone(),
                    romaji,
                });
            }
        }
    }
    cases
}

#[derive(Default)]
struct Tally {
    cases: usize,
    top1_surface: usize,
    top1_reading: usize,
    topk_surface: usize,
    topk_reading: usize,
    latencies: Vec<Duration>,
}

impl Tally {
    fn record(
        &mut self,
        candidates: &[Candidate],
        reading: &str,
        surface: &str,
        limit: usize,
        elapsed: Duration,
    ) {
        self.cases += 1;
        self.latencies.push(elapsed);
        if let Some(first) = candidates.first() {
            if first.surface == surface {
                self.top1_surface += 1;
            }
            if first.reading == reading {
                self.top1_reading += 1;
            }
        }
        let window = &candidates[..candidates.len().min(limit)];
        if window.iter().any(|c| c.surface == surface) {
            self.topk_surface += 1;
        }
        if window.iter().any(|c| c.reading == reading) {
            self.topk_reading += 1;
        }
    }
}

fn percent(hit: usize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        hit as f64 * 100.0 / total as f64
    }
}

fn latency_percentiles(latencies: &[Duration]) -> (Duration, Duration, Duration, Duration) {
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

fn describe_candidates(candidates: &[Candidate]) -> String {
    if candidates.is_empty() {
        return "(none)".to_string();
    }
    candidates
        .iter()
        .map(|c| format!("{}({})", c.surface, c.reading))
        .collect::<Vec<_>>()
        .join(", ")
}

fn print_tally(label: &str, tally: &Tally) {
    let (p50, p90, p99, max) = latency_percentiles(&tally.latencies);
    let cases = tally.cases;
    let top1_surface = percent(tally.top1_surface, tally.cases);
    let top1_reading = percent(tally.top1_reading, tally.cases);
    let topk_surface = percent(tally.topk_surface, tally.cases);
    let topk_reading = percent(tally.topk_reading, tally.cases);
    println!(
        "{label:<16} {cases:>6} {top1_surface:>8.1}% {top1_reading:>8.1}% \
         {topk_surface:>8.1}% {topk_reading:>8.1}% \
         {p50:>11.2?} {p90:>11.2?} {p99:>11.2?} {max:>11.2?}"
    );
}

fn print_smoke(engine: &Engine, limit: usize) {
    const SMOKE: &[(&str, &str, &str)] = &[
        ("kpnnichiha", "こんにちは", "こんにちは"),
        ("arigaotu", "ありがとう", "ありがとう"),
        ("benkyuou", "べんきょう", "勉強"),
        ("ohayu", "おはよう", "おはよう"),
    ];

    println!("\n--- smoke (representative typos) ---");
    for &(raw, reading, expected) in SMOKE {
        if engine.dictionary().lookup_group(reading).is_none() {
            println!("{raw} -> (skipped: {reading} is not in the dictionary)");
            continue;
        }
        let candidates = engine.correct_typos(raw, RomajiConfig::default(), limit);
        match candidates.first() {
            Some(top) if top.surface == expected => {
                println!("{raw} -> {}({}) [OK]", top.surface, top.reading);
            }
            Some(top) => {
                println!(
                    "{raw} -> {}({}) [MISS expected {expected}({reading})]",
                    top.surface, top.reading
                );
            }
            None => {
                println!("{raw} -> (no correction) [MISS expected {expected}({reading})]");
            }
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let opts = parse_args()?;
    let rows = read_eval_tsv(&opts.tsv)?;
    let engine = Engine::open(opts.dict.as_ref(), EngineConfig::default())?;

    println!(
        "mode: {}  seed: {}  limit: {}",
        match opts.mode {
            Mode::Words => "words",
            Mode::Sentences => "sentences",
        },
        opts.seed,
        opts.limit
    );

    let (clean, skipped_long, unsupported) = match opts.mode {
        Mode::Words => (extract_word_cases(&engine, &rows), 0, 0),
        Mode::Sentences => extract_sentence_cases(&rows),
    };
    println!("clean cases: {}", clean.len());
    if opts.mode == Mode::Sentences {
        println!("skipped (romaji longer than {MAX_ROMAJI_LEN} bytes): {skipped_long}");
        println!("skipped (characters other than hiragana and ー): {unsupported}");
    }

    let typo_cases = generate_typo_cases(&clean, opts.seed);
    println!("typo cases: {}", typo_cases.len());

    let mut tallies: [Tally; 4] = std::array::from_fn(|_| Tally::default());
    let mut all = Tally::default();
    for case in &typo_cases {
        let start = Instant::now();
        let candidates = engine.correct_typos(&case.romaji, RomajiConfig::default(), opts.limit);
        let elapsed = start.elapsed();
        tallies[case.kind.index()].record(
            &candidates,
            &case.reading,
            &case.surface,
            opts.limit,
            elapsed,
        );
        all.record(
            &candidates,
            &case.reading,
            &case.surface,
            opts.limit,
            elapsed,
        );
        if opts.verbose
            && !candidates
                .iter()
                .take(opts.limit)
                .any(|c| c.surface == case.surface)
        {
            println!(
                "[MISS:{}] {} -> expected {}({}); got {}",
                case.kind.label(),
                case.romaji,
                case.surface,
                case.reading,
                describe_candidates(&candidates)
            );
        }
    }

    println!(
        "\n{:<16} {:>6} {:>9} {:>9} {:>9} {:>9} {:>11} {:>11} {:>11} {:>11}",
        "category",
        "cases",
        "top1 surf",
        "top1 read",
        "topK surf",
        "topK read",
        "p50",
        "p90",
        "p99",
        "max"
    );
    for kind in TypoKind::ALL {
        print_tally(kind.label(), &tallies[kind.index()]);
    }
    print_tally("ALL", &all);

    // False corrections on clean romaji and every intermediate prefix.
    let mut probed_romaji = HashSet::new();
    let mut probes = 0usize;
    let mut false_corrections = 0usize;
    let mut clean_latencies = Vec::new();
    for case in &clean {
        if !probed_romaji.insert(case.romaji.clone()) {
            continue;
        }
        let mut probe_list: Vec<&str> = vec![case.romaji.as_str()];
        for end in 1..case.romaji.len() {
            probe_list.push(&case.romaji[..end]);
        }
        for probe in probe_list {
            let start = Instant::now();
            let candidates = engine.correct_typos(probe, RomajiConfig::default(), opts.limit);
            clean_latencies.push(start.elapsed());
            probes += 1;
            if !candidates.is_empty() {
                false_corrections += 1;
                if opts.verbose {
                    println!(
                        "[FALSE-CORRECT] {probe} -> {}",
                        describe_candidates(&candidates)
                    );
                }
            }
        }
    }

    let rate = percent(false_corrections, probes);
    let (p50, p90, p99, max) = latency_percentiles(&clean_latencies);
    println!("\n--- false corrections on clean input ---");
    println!("probes {probes}  false corrections {false_corrections} ({rate:.2}%)");
    println!("latency p50 {p50:.2?}  p90 {p90:.2?}  p99 {p99:.2?}  max {max:.2?}");

    print_smoke(&engine, opts.limit);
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
        let opts = parse_args_from(args(&["dict.dic", "eval.tsv"])).unwrap();
        assert_eq!(opts.dict, "dict.dic");
        assert_eq!(opts.tsv, "eval.tsv");
        assert_eq!(opts.mode, Mode::Words);
        assert_eq!(opts.limit, 5);
        assert_eq!(opts.seed, 42);
        assert!(!opts.verbose);
    }

    #[test]
    fn parses_every_option() {
        let opts = parse_args_from(args(&[
            "dict.dic",
            "eval.tsv",
            "--mode",
            "sentences",
            "--limit",
            "10",
            "--seed",
            "7",
            "--verbose",
        ]))
        .unwrap();
        assert_eq!(opts.mode, Mode::Sentences);
        assert_eq!(opts.limit, 10);
        assert_eq!(opts.seed, 7);
        assert!(opts.verbose);

        let opts = parse_args_from(args(&["dict.dic", "eval.tsv", "--mode", "words"])).unwrap();
        assert_eq!(opts.mode, Mode::Words);
    }

    #[test]
    fn rejects_bad_options() {
        assert!(parse_args_from(args(&["dict.dic", "eval.tsv", "--nope"])).is_err());
        assert!(parse_args_from(args(&["dict.dic", "eval.tsv", "--mode", "lines"])).is_err());
        assert!(parse_args_from(args(&["dict.dic", "eval.tsv", "--limit", "x"])).is_err());
        assert!(parse_args_from(args(&["dict.dic", "eval.tsv", "--seed", "x"])).is_err());
        assert!(parse_args_from(args(&["dict.dic", "eval.tsv", "--mode"])).is_err());
        assert!(parse_args_from(args(&["dict.dic", "eval.tsv", "--limit"])).is_err());
        assert!(parse_args_from(args(&["dict.dic", "eval.tsv", "--seed"])).is_err());
    }

    #[test]
    fn rejects_missing_and_extra_positionals() {
        assert!(parse_args_from(args(&[])).is_err());
        assert!(parse_args_from(args(&["dict.dic"])).is_err());
        assert!(parse_args_from(args(&["dict.dic", "eval.tsv", "extra"])).is_err());
    }

    #[test]
    fn hiragana_romaji_round_trips() {
        let cases = [
            ("きょう", "kyou"),
            ("こんにちは", "konnnichiha"),
            ("ありがとう", "arigatou"),
            ("べんきょう", "benkyou"),
            ("おはよう", "ohayou"),
            ("がっこう", "gakkou"),
            ("まっちゃ", "matcha"),
            ("こーひー", "ko-hi-"),
            ("かんじ", "kanji"),
            ("きんようび", "kinnyoubi"),
            ("しんあい", "shinnai"),
            ("しんぶん", "shinbunn"),
            ("はんのう", "hannnou"),
            ("げんいん", "genninn"),
        ];
        for (reading, romaji) in cases {
            assert_eq!(
                hiragana_to_romaji(reading).as_deref(),
                Some(romaji),
                "reading: {reading}"
            );
            assert_eq!(romaji_to_hiragana(romaji), reading, "romaji: {romaji}");
        }
    }

    #[test]
    fn hiragana_romaji_rejects_non_hiragana() {
        assert!(hiragana_to_romaji("きょう!").is_none());
        assert!(hiragana_to_romaji("キョウ").is_none());
        assert!(hiragana_to_romaji("abc").is_none());
    }

    fn generate(seed: u64, reading: &str, romaji: &str) -> Vec<Option<String>> {
        let mut rng = SplitMix64::new(seed);
        vec![
            adjacent_sub(romaji, reading, &mut rng),
            transposition(romaji, reading, &mut rng),
            extra_key(romaji, reading, &mut rng),
            missing_key(romaji, reading, &mut rng),
        ]
    }

    #[test]
    fn typo_generation_is_deterministic() {
        let first = generate(42, "ありがとう", "arigatou");
        let second = generate(42, "ありがとう", "arigatou");
        assert_eq!(first, second);
        assert!(first.iter().all(Option::is_some), "generated: {first:?}");
    }

    #[test]
    fn adjacent_sub_changes_one_byte_to_a_neighbour() {
        let original = "arigatou";
        let mutated = adjacent_sub(original, "ありがとう", &mut SplitMix64::new(42)).unwrap();
        assert_eq!(mutated.len(), original.len());
        let diff: Vec<usize> = original
            .bytes()
            .zip(mutated.bytes())
            .enumerate()
            .filter(|(_, (a, b))| a != b)
            .map(|(i, _)| i)
            .collect();
        assert_eq!(diff.len(), 1);
        assert!(
            qwerty_neighbors(original.as_bytes()[diff[0]]).contains(&mutated.as_bytes()[diff[0]])
        );
        assert!(is_valid_typo(original, &mutated, "ありがとう"));
    }

    #[test]
    fn transposition_swaps_one_adjacent_pair() {
        let original = "arigatou";
        let mutated = transposition(original, "ありがとう", &mut SplitMix64::new(42)).unwrap();
        assert_eq!(mutated.len(), original.len());
        let is_swap = original.as_bytes().windows(2).enumerate().any(|(i, pair)| {
            pair[0] != pair[1]
                && mutated.as_bytes()[i] == pair[1]
                && mutated.as_bytes()[i + 1] == pair[0]
                && original.as_bytes()[..i] == mutated.as_bytes()[..i]
                && original.as_bytes()[i + 2..] == mutated.as_bytes()[i + 2..]
        });
        assert!(is_swap, "original: {original}, mutated: {mutated}");
        assert!(is_valid_typo(original, &mutated, "ありがとう"));
    }

    #[test]
    fn extra_key_inserts_one_byte() {
        let original = "arigatou";
        let mutated = extra_key(original, "ありがとう", &mut SplitMix64::new(42)).unwrap();
        assert_eq!(mutated.len(), original.len() + 1);
        let removable = (0..mutated.len()).any(|i| {
            let mut restored = mutated.clone();
            restored.remove(i);
            restored == original
        });
        assert!(removable, "original: {original}, mutated: {mutated}");
        assert!(is_valid_typo(original, &mutated, "ありがとう"));
    }

    #[test]
    fn missing_key_deletes_one_byte() {
        let original = "arigatou";
        let mutated = missing_key(original, "ありがとう", &mut SplitMix64::new(42)).unwrap();
        assert_eq!(mutated.len() + 1, original.len());
        let expandable = (0..original.len()).any(|i| {
            let mut restored = original.to_string();
            restored.remove(i);
            restored == mutated
        });
        assert!(expandable, "original: {original}, mutated: {mutated}");
        assert!(is_valid_typo(original, &mutated, "ありがとう"));
    }
}
