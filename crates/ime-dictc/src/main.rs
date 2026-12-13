//! `ime-dictc`: compiles Mozc dictionary sources into a ReMozc binary dictionary.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use ime_dict::boundary::parse_boundary_def;
use ime_dict::lex::parse_lex_bigrams_tsv;
use ime_dict::mozc::{ConnectionMatrix, parse_connection_single_column, parse_dictionary_tsv};
use ime_dict::mozc_extra::{
    aux_entries, filter_entries, manual_entries, parse_collocations, reading_correction_entries,
};
use ime_dict::pos::parse_id_def;
use ime_dict::segmenter::{compile_boundaries, parse_segmenter_def};
use ime_dict::symbols::{parse_emoji_tsv, parse_emoticon_tsv, parse_symbol_tsv};
use ime_dict::zero_query::{ZeroQueryKind, parse_zero_query_def};
use ime_dict::{Dictionary, DictionaryBuilder, RawEntry, RawSymbolEntry};
use rayon::prelude::*;

#[derive(Parser)]
#[command(about = "Compile Mozc dictionary data into a ReMozc binary dictionary")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(clap::Args)]
struct BuildArgs {
    /// Mozc data directory (e.g. mozc/src/data/dictionary_oss) holding
    /// dictionary*.txt, connection_single_column.txt and id.def.
    #[arg(long)]
    mozc_dir: Option<PathBuf>,
    /// Extra dictionary TSV files (Mozc format). May be repeated.
    #[arg(long = "dict")]
    dicts: Vec<PathBuf>,
    /// connection_single_column.txt (overrides the one in --mozc-dir).
    #[arg(long)]
    connection: Option<PathBuf>,
    /// id.def (overrides the one in --mozc-dir).
    #[arg(long)]
    id_def: Option<PathBuf>,
    /// segmenter.def (bunsetsu rules). Defaults to <mozc-dir>/../rules/segmenter.def when present.
    #[arg(long)]
    segmenter: Option<PathBuf>,
    /// emoji_data.tsv. Defaults to <mozc-dir>/../emoji/emoji_data.tsv when present.
    #[arg(long)]
    emoji: Option<PathBuf>,
    /// symbol.tsv. Defaults to <mozc-dir>/../symbol/symbol.tsv when present.
    #[arg(long)]
    symbol: Option<PathBuf>,
    /// emoticon.tsv. Defaults to <mozc-dir>/../emoticon/emoticon.tsv when present.
    #[arg(long)]
    emoticon: Option<PathBuf>,
    /// qwerty.tsv (typing language model). Defaults to <mozc-dir>/../typing/qwerty.tsv when present.
    #[arg(long)]
    typing: Option<PathBuf>,
    /// zero_query.def. Defaults to <mozc-dir>/../zero_query/zero_query.def when present.
    #[arg(long)]
    zero_query: Option<PathBuf>,
    /// zero_query_number.def. Defaults to <mozc-dir>/../zero_query/zero_query_number.def when present.
    #[arg(long)]
    zero_query_number: Option<PathBuf>,
    /// Skip Mozc's extra data (aux_dictionary.tsv, dictionary_filter.tsv,
    /// ../dictionary_manual/*.tsv, collocation.txt) found next to --mozc-dir.
    #[arg(long)]
    no_extras: bool,
    /// TSV of `reading\tlid\trid\tsurface\tdelta` word cost adjustments. May be repeated.
    #[arg(long = "cost-deltas")]
    cost_deltas: Vec<PathBuf>,
    /// TSV of `rid\tlid\tdelta` connection cost adjustments. May be repeated.
    #[arg(long = "conn-deltas")]
    conn_deltas: Vec<PathBuf>,
    /// TSV of `tag1\tstem1\ttag2\tstem2\tcost_delta` lexical stem bigrams.
    #[arg(long = "lex-bigrams")]
    lex_bigrams: Option<PathBuf>,
    /// Output file.
    #[arg(short, long)]
    output: PathBuf,
}

#[derive(Subcommand)]
enum Command {
    /// Build a binary dictionary.
    Build(Box<BuildArgs>),
    /// Print a summary of a binary dictionary.
    Info { dictionary: PathBuf },
    /// Look up a reading (exact match and common prefixes).
    Lookup {
        dictionary: PathBuf,
        reading: String,
    },
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Build(args) => {
            let BuildArgs {
                mozc_dir,
                dicts,
                connection,
                id_def,
                segmenter,
                emoji,
                symbol,
                emoticon,
                typing,
                zero_query,
                zero_query_number,
                no_extras,
                cost_deltas,
                conn_deltas,
                lex_bigrams,
                output,
            } = *args;
            build(
                mozc_dir.as_deref(),
                dicts,
                connection,
                id_def,
                segmenter,
                emoji,
                symbol,
                emoticon,
                typing,
                zero_query,
                zero_query_number,
                no_extras,
                &cost_deltas,
                &conn_deltas,
                lex_bigrams.as_deref(),
                &output,
            )
        }
        Command::Info { dictionary } => info(&dictionary),
        Command::Lookup {
            dictionary,
            reading,
        } => lookup(&dictionary, &reading),
    }
}

fn read(path: &Path) -> Result<String> {
    std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))
}

fn add_symbol_file(
    builder: &mut DictionaryBuilder,
    path: Option<PathBuf>,
    parse: fn(&str) -> Vec<RawSymbolEntry>,
) -> Result<()> {
    if let Some(path) = path.filter(|p| p.exists()) {
        let entries = parse(&read(&path)?);
        eprintln!("{}: {} entries", path.display(), entries.len());
        builder.add_symbols(entries);
    }
    Ok(())
}

fn mozc_dictionary_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("dictionary") && n.ends_with(".txt"))
        })
        .collect();
    files.sort();
    Ok(files)
}

#[allow(clippy::too_many_arguments)]
fn build(
    mozc_dir: Option<&Path>,
    mut dicts: Vec<PathBuf>,
    connection: Option<PathBuf>,
    id_def: Option<PathBuf>,
    segmenter: Option<PathBuf>,
    emoji: Option<PathBuf>,
    symbol: Option<PathBuf>,
    emoticon: Option<PathBuf>,
    typing: Option<PathBuf>,
    zero_query: Option<PathBuf>,
    zero_query_number: Option<PathBuf>,
    no_extras: bool,
    cost_deltas: &[PathBuf],
    conn_deltas: &[PathBuf],
    lex_bigrams: Option<&Path>,
    output: &Path,
) -> Result<()> {
    let start = Instant::now();
    if let Some(dir) = mozc_dir {
        let mut found = mozc_dictionary_files(dir)?;
        found.append(&mut dicts);
        dicts = found;
    }
    if dicts.is_empty() {
        bail!("no dictionary files: pass --mozc-dir or --dict");
    }
    let from_dir = |name: &str| mozc_dir.map(|d| d.join(name));
    let connection = connection
        .or_else(|| from_dir("connection_single_column.txt"))
        .context("missing --connection")?;
    let id_def = id_def
        .or_else(|| from_dir("id.def"))
        .context("missing --id-def")?;
    let segmenter = segmenter.or_else(|| {
        mozc_dir
            .map(|d| d.join("../rules/segmenter.def"))
            .filter(|p| p.exists())
    });

    // Parse every source file in parallel; the connection matrix is the largest.
    let (parsed, (matrix, pos_names)) = rayon::join(
        || {
            dicts
                .par_iter()
                .map(|p| -> Result<(PathBuf, Vec<RawEntry>, usize)> {
                    let (entries, stats) = parse_dictionary_tsv(&read(p)?);
                    Ok((p.clone(), entries, stats.skipped_lines))
                })
                .collect::<Result<Vec<_>>>()
        },
        || {
            rayon::join(
                || -> Result<_> { Ok(parse_connection_single_column(&read(&connection)?)?) },
                || -> Result<_> { Ok(parse_id_def(&read(&id_def)?)?) },
            )
        },
    );
    let parsed = parsed?;
    let mut matrix = matrix?;
    let pos_names = pos_names?;

    let mut builder = DictionaryBuilder::new();
    let mut base: Vec<RawEntry> = Vec::new();
    for (path, mut entries, skipped) in parsed {
        eprintln!(
            "{}: {} entries{}",
            path.display(),
            entries.len(),
            if skipped > 0 {
                format!(", {skipped} lines skipped")
            } else {
                String::new()
            }
        );
        base.append(&mut entries);
    }

    // Mozc's extra data, merged the way Mozc's own build does: aux and manual words
    // are derived from the unfiltered base, then the filter removes base entries.
    let extra = |name: &str| {
        mozc_dir
            .filter(|_| !no_extras)
            .map(|d| d.join(name))
            .filter(|p| p.exists())
    };
    let mut added: Vec<RawEntry> = Vec::new();
    if let Some(path) = extra("aux_dictionary.tsv") {
        let aux = aux_entries(&base, &read(&path)?)?;
        eprintln!("{}: {} entries", path.display(), aux.len());
        added.extend(aux);
    }
    for name in [
        "../dictionary_manual/places.tsv",
        "../dictionary_manual/words.tsv",
    ] {
        if let Some(path) = extra(name) {
            let words = manual_entries(&base, &added, &read(&path)?, &pos_names)?;
            eprintln!("{}: {} entries", path.display(), words.len());
            added.extend(words);
        }
    }
    if let Some(path) = extra("dictionary_filter.tsv") {
        let removed = filter_entries(&mut base, &read(&path)?)?;
        eprintln!("{}: {} entries removed", path.display(), removed);
    }
    // Mozc's system dictionary input is the filtered base followed by the aux words;
    // reading corrections look at both.
    if let Some(path) = extra("reading_correction.tsv") {
        let all: Vec<RawEntry> = base.iter().chain(&added).cloned().collect();
        let corrections = reading_correction_entries(&all, &read(&path)?)?;
        eprintln!("{}: {} entries", path.display(), corrections.len());
        added.extend(corrections);
    }
    if let Some(path) = extra("collocation.txt") {
        let collocations = parse_collocations(&read(&path)?);
        eprintln!("{}: {} collocations", path.display(), collocations.len());
        builder.set_collocations(collocations);
    }
    if !cost_deltas.is_empty() {
        let adjusted = apply_cost_deltas(&mut base, &mut added, cost_deltas)?;
        eprintln!("cost-deltas: {} entries adjusted", adjusted);
    }
    builder.add_entries(base);
    builder.add_entries(added);
    if !conn_deltas.is_empty() {
        let adjusted = apply_conn_deltas(&mut matrix, conn_deltas)?;
        eprintln!("conn-deltas: {} cells adjusted", adjusted);
    }
    eprintln!(
        "connection: {}x{}, pos: {}",
        matrix.size,
        matrix.size,
        pos_names.len()
    );
    if let Some(path) = &segmenter {
        let rules = parse_segmenter_def(&read(path)?)?;
        let table = compile_boundaries(&rules, &pos_names)?;
        eprintln!("{}: {} rules", path.display(), rules.len());
        builder.set_boundaries(table);
        // boundary.def (prefix/suffix penalties) lives next to segmenter.def.
        let boundary = path.with_file_name("boundary.def");
        if boundary.exists() {
            let table = parse_boundary_def(&read(&boundary)?, &pos_names)?;
            eprintln!(
                "{}: penalties for {} pos ids",
                boundary.display(),
                table.prefix.len()
            );
            builder.set_penalties(table);
        }
    }
    builder.set_connection(matrix);
    builder.set_pos_names(pos_names);
    if let Some(path) = lex_bigrams {
        let entries = parse_lex_bigrams_tsv(&read(path)?)?;
        eprintln!("{}: {} lex bigrams", path.display(), entries.len());
        builder.set_lex_bigrams(entries, 16);
    }
    // Mozc's emoji / symbol / emoticon tables: explicit paths are always read,
    // otherwise look next to --mozc-dir unless --no-extras was given.
    add_symbol_file(
        &mut builder,
        emoji.or_else(|| extra("../emoji/emoji_data.tsv")),
        parse_emoji_tsv,
    )?;
    add_symbol_file(
        &mut builder,
        symbol.or_else(|| extra("../symbol/symbol.tsv")),
        parse_symbol_tsv,
    )?;
    add_symbol_file(
        &mut builder,
        emoticon.or_else(|| extra("../emoticon/emoticon.tsv")),
        parse_emoticon_tsv,
    )?;
    // Mozc's qwerty.tsv typing model follows the same explicit/auto rules.
    let typing_path = typing.or_else(|| extra("../typing/qwerty.tsv"));
    if let Some(path) = typing_path.filter(|p| p.exists()) {
        let model = ime_dict::parse_typing_tsv(&read(&path)?)?;
        eprintln!("{}: {} typing entries", path.display(), model.entries.len());
        if !model.entries.is_empty() {
            builder.set_typing_model(model);
        }
    }
    // Mozc's zero-query tables follow the same explicit/auto rules.
    let zero_query_path = zero_query.or_else(|| extra("../zero_query/zero_query.def"));
    if let Some(path) = zero_query_path.filter(|p| p.exists()) {
        let entries = parse_zero_query_def(&read(&path)?, ZeroQueryKind::General);
        eprintln!("{}: {} zero-query entries", path.display(), entries.len());
        builder.add_zero_query(entries);
    }
    let zero_query_number_path =
        zero_query_number.or_else(|| extra("../zero_query/zero_query_number.def"));
    if let Some(path) = zero_query_number_path.filter(|p| p.exists()) {
        let entries = parse_zero_query_def(&read(&path)?, ZeroQueryKind::Number);
        eprintln!("{}: {} zero-query entries", path.display(), entries.len());
        builder.add_zero_query(entries);
    }
    let bytes = builder.build()?;
    std::fs::write(output, &bytes).with_context(|| format!("writing {}", output.display()))?;

    let dict = Dictionary::open(output)?;
    eprintln!(
        "wrote {} ({:.1} MiB, {} entries, {} readings, {} lex bigrams, {} symbols, {} typing, {} zero-query) in {:.2?}",
        output.display(),
        bytes.len() as f64 / (1024.0 * 1024.0),
        dict.entry_count(),
        dict.key_count(),
        dict.lex_bigram_count(),
        dict.symbol_count(),
        dict.typing_model_count(),
        dict.zero_query_count(),
        start.elapsed()
    );
    Ok(())
}

fn apply_cost_deltas(
    base: &mut [RawEntry],
    added: &mut [RawEntry],
    paths: &[PathBuf],
) -> Result<usize> {
    let mut by_reading: HashMap<String, Vec<(u16, u16, String, i64)>> = HashMap::new();
    for path in paths {
        let text = read(path)?;
        for (idx, line) in text.lines().enumerate() {
            if line.trim().is_empty() || line.starts_with('#') {
                continue;
            }
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.len() < 5 {
                bail!(
                    "{}:{}: expected reading\\tlid\\trid\\tsurface\\tdelta",
                    path.display(),
                    idx + 1
                );
            }
            let reading = cols[0];
            let lid: u16 = cols[1]
                .parse()
                .with_context(|| format!("{}:{}: invalid lid", path.display(), idx + 1))?;
            let rid: u16 = cols[2]
                .parse()
                .with_context(|| format!("{}:{}: invalid rid", path.display(), idx + 1))?;
            let surface = cols[3];
            let delta: i32 = cols[4]
                .parse()
                .with_context(|| format!("{}:{}: invalid delta", path.display(), idx + 1))?;

            let list = by_reading.entry(reading.to_string()).or_default();
            if let Some(existing) = list
                .iter_mut()
                .find(|(l, r, s, _)| *l == lid && *r == rid && s == surface)
            {
                existing.3 += i64::from(delta);
            } else {
                list.push((lid, rid, surface.to_string(), i64::from(delta)));
            }
        }
    }

    let mut adjusted = 0usize;
    for entry in base.iter_mut().chain(added.iter_mut()) {
        if let Some(list) = by_reading.get(entry.reading.as_str())
            && let Some((_, _, _, delta)) = list
                .iter()
                .find(|(l, r, s, _)| *l == entry.lid && *r == entry.rid && s == &entry.surface)
        {
            entry.cost = (i64::from(entry.cost) + *delta)
                .clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16;
            adjusted += 1;
        }
    }
    Ok(adjusted)
}

fn apply_conn_deltas(matrix: &mut ConnectionMatrix, paths: &[PathBuf]) -> Result<usize> {
    let mut adjusted = 0usize;
    for path in paths {
        let text = read(path)?;
        for (idx, line) in text.lines().enumerate() {
            if line.trim().is_empty() || line.starts_with('#') {
                continue;
            }
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.len() < 3 {
                bail!("{}:{}: expected rid\\tlid\\tdelta", path.display(), idx + 1);
            }
            let rid: usize = cols[0]
                .parse()
                .with_context(|| format!("{}:{}: invalid rid", path.display(), idx + 1))?;
            let lid: usize = cols[1]
                .parse()
                .with_context(|| format!("{}:{}: invalid lid", path.display(), idx + 1))?;
            let delta: i32 = cols[2]
                .parse()
                .with_context(|| format!("{}:{}: invalid delta", path.display(), idx + 1))?;
            if rid >= matrix.size || lid >= matrix.size {
                bail!(
                    "{}:{}: (rid={}, lid={}) out of bounds for {}x{} matrix",
                    path.display(),
                    idx + 1,
                    rid,
                    lid,
                    matrix.size,
                    matrix.size
                );
            }
            let cell = &mut matrix.costs[rid * matrix.size + lid];
            *cell =
                (i32::from(*cell) + delta).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
            adjusted += 1;
        }
    }
    Ok(adjusted)
}

fn info(path: &Path) -> Result<()> {
    let dict = Dictionary::open(path)?;
    println!("entries:    {}", dict.entry_count());
    println!("readings:   {}", dict.key_count());
    println!("pos ids:    {}", dict.pos_count());
    println!(
        "connection: {}x{}",
        dict.connection_size(),
        dict.connection_size()
    );
    println!(
        "segmenter:  {}",
        if dict.has_segmenter() { "yes" } else { "no" }
    );
    println!(
        "penalties:  {}",
        if dict.has_penalties() { "yes" } else { "no" }
    );
    println!("lex_bigrams: {}", dict.lex_bigram_count());
    println!("symbols:    {}", dict.symbol_count());
    println!("typing:     {}", dict.typing_model_count());
    println!("zero_query: {}", dict.zero_query_count());
    Ok(())
}

fn lookup(path: &Path, reading: &str) -> Result<()> {
    let dict = Dictionary::open(path)?;
    for m in dict.common_prefix_search(reading) {
        let key = &reading[..m.len];
        println!("{key}");
        for t in dict.tokens(key, m.first, m.count) {
            println!(
                "  {}\tcost={}\tlid={} rid={}\t{}",
                t.surface,
                t.cost,
                t.lid,
                t.rid,
                dict.pos_name(t.lid)
            );
        }
    }
    let symbols = dict.lookup_symbols(reading);
    if !symbols.is_empty() {
        println!("symbols:");
        for entry in symbols {
            println!("  {}\t{:?}", entry.surface, entry.kind);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::build;
    use ime_dict::Dictionary;
    use ime_dict::zero_query::ZeroQueryKind;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn test_data() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/test")
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir()
                .join(format!("ime-dictc-{label}-{}-{nanos}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write_qwerty(dir: &Path) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join("qwerty.tsv");
        std::fs::write(&path, "ka\t1000\n").unwrap();
        path
    }

    fn write_zero_query_defs(dir: &Path) -> (PathBuf, PathBuf) {
        std::fs::create_dir_all(dir).unwrap();
        let general = dir.join("zero_query.def");
        std::fs::write(&general, "きょう\t今日,京\n").unwrap();
        let number = dir.join("zero_query_number.def");
        std::fs::write(&number, "default\t個\n1\t月\n").unwrap();
        (general, number)
    }

    fn build_test_dict(
        mozc_dir: &Path,
        typing: Option<PathBuf>,
        zero_query: Option<PathBuf>,
        zero_query_number: Option<PathBuf>,
        no_extras: bool,
        output: &Path,
    ) {
        build(
            Some(mozc_dir),
            Vec::new(),
            None,
            None,
            None,
            None,
            None,
            None,
            typing,
            zero_query,
            zero_query_number,
            no_extras,
            &[],
            &[],
            None,
            output,
        )
        .unwrap();
    }

    #[test]
    fn build_with_explicit_typing_model() {
        let root = TempDir::new("explicit-typing");
        let qwerty = write_qwerty(&root.path().join("typing"));
        let output = root.path().join("dict.bin");

        build_test_dict(&test_data(), Some(qwerty), None, None, true, &output);

        let dict = Dictionary::open(&output).unwrap();
        assert!(dict.has_typing_model());
        assert_eq!(dict.typing_model_count(), 1);
        assert_eq!(dict.typing_lookup(b"ka"), Some(1000));
    }

    #[test]
    fn no_extras_disables_typing_autodiscovery() {
        let root = TempDir::new("no-extras-typing");
        let mozc_dir = root.path().join("mozc");
        std::fs::create_dir_all(&mozc_dir).unwrap();
        for name in [
            "dictionary00.txt",
            "dictionary01.txt",
            "connection_single_column.txt",
            "id.def",
        ] {
            std::fs::copy(test_data().join(name), mozc_dir.join(name)).unwrap();
        }
        write_qwerty(&root.path().join("typing"));

        let without = root.path().join("without.bin");
        build_test_dict(&mozc_dir, None, None, None, true, &without);
        let dict = Dictionary::open(&without).unwrap();
        assert!(!dict.has_typing_model());
        assert_eq!(dict.typing_model_count(), 0);
        assert_eq!(dict.typing_lookup(b"ka"), None);

        let with = root.path().join("with.bin");
        build_test_dict(&mozc_dir, None, None, None, false, &with);
        let dict = Dictionary::open(&with).unwrap();
        assert!(dict.has_typing_model());
        assert_eq!(dict.typing_lookup(b"ka"), Some(1000));
    }

    #[test]
    fn build_with_explicit_zero_query() {
        let root = TempDir::new("explicit-zero-query");
        let (general, number) = write_zero_query_defs(&root.path().join("zero_query"));
        let output = root.path().join("dict.bin");

        build_test_dict(
            &test_data(),
            None,
            Some(general),
            Some(number),
            true,
            &output,
        );

        let dict = Dictionary::open(&output).unwrap();
        assert!(dict.has_zero_query());
        assert_eq!(dict.zero_query_count(), 4);
        assert_eq!(
            dict.lookup_zero_query(ZeroQueryKind::General, "きょう"),
            vec!["今日", "京"]
        );
        assert_eq!(
            dict.lookup_zero_query(ZeroQueryKind::Number, "default"),
            vec!["個"]
        );
        assert_eq!(
            dict.lookup_zero_query(ZeroQueryKind::Number, "1"),
            vec!["月"]
        );
    }

    #[test]
    fn no_extras_disables_zero_query_autodiscovery() {
        let root = TempDir::new("no-extras-zero-query");
        let mozc_dir = root.path().join("mozc");
        std::fs::create_dir_all(&mozc_dir).unwrap();
        for name in [
            "dictionary00.txt",
            "dictionary01.txt",
            "connection_single_column.txt",
            "id.def",
        ] {
            std::fs::copy(test_data().join(name), mozc_dir.join(name)).unwrap();
        }
        write_zero_query_defs(&root.path().join("zero_query"));

        let without = root.path().join("without.bin");
        build_test_dict(&mozc_dir, None, None, None, true, &without);
        let dict = Dictionary::open(&without).unwrap();
        assert!(!dict.has_zero_query());
        assert_eq!(dict.zero_query_count(), 0);

        let with = root.path().join("with.bin");
        build_test_dict(&mozc_dir, None, None, None, false, &with);
        let dict = Dictionary::open(&with).unwrap();
        assert!(dict.has_zero_query());
        assert_eq!(dict.zero_query_count(), 4);
        assert_eq!(
            dict.lookup_zero_query(ZeroQueryKind::General, "きょう"),
            vec!["今日", "京"]
        );
        assert_eq!(
            dict.lookup_zero_query(ZeroQueryKind::Number, "default"),
            vec!["個"]
        );
    }
}
