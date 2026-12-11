# Tuning Data Attribution & Reproducibility

The statistical tuning tables in this directory (`word_deltas.tsv`, `conn_deltas.tsv`, `lex_bigrams.tsv`) are derived from the **Tatoeba** Japanese corpus.

## Source & License
- **Source**: [Tatoeba](https://tatoeba.org/) (`https://downloads.tatoeba.org/exports/per_language/jpn/`)
  - `jpn_sentences.tsv.bz2` (snapshot 2026-12-05, ~3.4 MB)
  - `jpn_transcriptions.tsv.bz2` (snapshot 2026-12-05, ~4.3 MB)
- **License**: **CC-BY 2.0 FR** ([Creative Commons Attribution 2.0 France](https://creativecommons.org/licenses/by/2.0/fr/))
  - Attribution required when distributing dictionaries compiled with these tables.
  - No ShareAlike (SA) restriction; compatible with ReMozc's BSD-3-Clause license.

## Data Split & Leakage Prevention
- Furigana transcriptions (`Hrkt`) were parsed, verified against `jpn_sentences.tsv.bz2`, and filtered to clean pure-hiragana readings.
- Deterministic SHA-256 split (`seed = 42`) with zero overlap in `reading`, `surface`, `reading[:8]`, or `surface[:8]` across splits:
  - `train.tsv`: 175,551 pairs (used exclusively for training/extraction)
  - `dev.tsv`: 500 pairs (used for hyperparameter selection)
  - `test.tsv`: 500 pairs (held out until final evaluation)
- Modern everyday benchmark (`data/eval/everyday_modern.tsv`, 100 sentences) is independently authored and never used for training.

## Reproducing the Tuned Dictionary

1. Build baseline dictionary (`remozc-base.dic`) from Mozc OSS `dictionary_oss`.
2. Train word & connection cost deltas (`word_deltas.tsv`, `conn_deltas.tsv`):
   ```bash
   cargo run --release -p ime-core --example train_costs -- \
     remozc-base.dic train.tsv \
     --out-word data/tuning/word_deltas.tsv \
     --out-conn data/tuning/conn_deltas.tsv \
     --epochs 3 --step-cap 40 --conn-step-cap 15 --margin 250 \
     --max-word-delta 700 --max-conn-delta 250 \
     --min-updates 10 --min-abs-delta 60 --l2-decay 0.90
   ```
3. Build intermediate cost-tuned dictionary (`remozc-step3.dic`) and extract content-word stem bigrams (`lex_bigrams.tsv`):
   ```bash
   cargo run --release -p ime-core --example extract_lex_bigrams -- \
     remozc-step3.dic train.tsv \
     --out data/tuning/lex_bigrams.tsv \
     --min-count 2 --min-pmi 1.0 --k0 3.0 \
     --pmi-scale 300 --max-bonus 1600 --max-entries 39000
   ```
4. Compile the final dictionary:
   ```bash
   cargo run --release -p ime-dictc -- build \
     --mozc-dir <mozc>/src/data/dictionary_oss \
     --cost-deltas data/tuning/word_deltas.tsv \
     --conn-deltas data/tuning/conn_deltas.tsv \
     --lex-bigrams data/tuning/lex_bigrams.tsv \
     -o data/remozc-tuned.dic
   ```
