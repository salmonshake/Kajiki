//! `ime-dictc`: compiles Mozc dictionary sources into a ReMozc binary dictionary.

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use ime_dict::mozc::{parse_connection_single_column, parse_dictionary_tsv};
use ime_dict::pos::parse_id_def;
use ime_dict::segmenter::{compile_boundaries, parse_segmenter_def};
use ime_dict::{Dictionary, DictionaryBuilder, RawEntry};
use rayon::prelude::*;

#[derive(Parser)]
#[command(about = "Compile Mozc dictionary data into a ReMozc binary dictionary")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Build a binary dictionary.
    Build {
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
        /// Output file.
        #[arg(short, long)]
        output: PathBuf,
    },
    /// Print a summary of a binary dictionary.
    Info { dictionary: PathBuf },
    /// Look up a reading (exact match and common prefixes).
    Lookup { dictionary: PathBuf, reading: String },
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Build {
            mozc_dir,
            dicts,
            connection,
            id_def,
            segmenter,
            output,
        } => build(mozc_dir.as_deref(), dicts, connection, id_def, segmenter, &output),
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

fn build(
    mozc_dir: Option<&Path>,
    mut dicts: Vec<PathBuf>,
    connection: Option<PathBuf>,
    id_def: Option<PathBuf>,
    segmenter: Option<PathBuf>,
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
    let id_def = id_def.or_else(|| from_dir("id.def")).context("missing --id-def")?;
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
    let matrix = matrix?;
    let pos_names = pos_names?;

    let mut builder = DictionaryBuilder::new();
    for (path, entries, skipped) in parsed {
        eprintln!(
            "{}: {} entries{}",
            path.display(),
            entries.len(),
            if skipped > 0 { format!(", {skipped} lines skipped") } else { String::new() }
        );
        builder.add_entries(entries);
    }
    eprintln!("connection: {}x{}, pos: {}", matrix.size, matrix.size, pos_names.len());
    if let Some(path) = &segmenter {
        let rules = parse_segmenter_def(&read(path)?)?;
        let table = compile_boundaries(&rules, &pos_names)?;
        eprintln!("{}: {} rules", path.display(), rules.len());
        builder.set_boundaries(table);
    }
    builder.set_connection(matrix);
    builder.set_pos_names(pos_names);
    let bytes = builder.build()?;
    std::fs::write(output, &bytes).with_context(|| format!("writing {}", output.display()))?;

    let dict = Dictionary::open(output)?;
    eprintln!(
        "wrote {} ({:.1} MiB, {} entries, {} readings) in {:.2?}",
        output.display(),
        bytes.len() as f64 / (1024.0 * 1024.0),
        dict.entry_count(),
        dict.key_count(),
        start.elapsed()
    );
    Ok(())
}

fn info(path: &Path) -> Result<()> {
    let dict = Dictionary::open(path)?;
    println!("entries:    {}", dict.entry_count());
    println!("readings:   {}", dict.key_count());
    println!("pos ids:    {}", dict.pos_count());
    println!("connection: {}x{}", dict.connection_size(), dict.connection_size());
    println!("segmenter:  {}", if dict.has_segmenter() { "yes" } else { "no" });
    Ok(())
}

fn lookup(path: &Path, reading: &str) -> Result<()> {
    let dict = Dictionary::open(path)?;
    for m in dict.common_prefix_search(reading) {
        println!("{}", &reading[..m.len]);
        for t in dict.tokens(m.first, m.count) {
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
    Ok(())
}
