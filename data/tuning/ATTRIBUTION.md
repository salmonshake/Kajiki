# Tuning Data Attribution & Reproducibility

The statistical tuning tables in this directory (`word_deltas.tsv`, `conn_deltas.tsv`, `lex_bigrams.tsv`) are derived from the **Tatoeba** Japanese corpus and the **Wikipedia Japanese (`jawiki`)** corpus.

## Source & License
- **Source**: [Tatoeba](https://tatoeba.org/) (`https://downloads.tatoeba.org/exports/per_language/jpn/`)
  - `jpn_sentences.tsv.bz2` (snapshot 2026-12-05, ~3.4 MB)
  - `jpn_transcriptions.tsv.bz2` (snapshot 2026-12-05, ~4.3 MB)
- **License**: **CC-BY 2.0 FR** ([Creative Commons Attribution 2.0 France](https://creativecommons.org/licenses/by/2.0/fr/))
  - Attribution required when distributing dictionaries compiled with these tables.
  - No ShareAlike (SA) restriction; compatible with ReMozc's BSD-3-Clause license.

## Wikipedia Japanese (`jawiki`)

- **Source**: Wikimedia CirrusSearch content dumps ([https://dumps.wikimedia.org/other/cirrussearch/](https://dumps.wikimedia.org/other/cirrussearch/))
  - `jawiki_content-20261206-00000.json.bz2`
  - `jawiki_content-20261206-00001.json.bz2`
  - 2 of 15 shards, snapshot 2026-12-06.
- **Contributors**: Wikipedia contributors ([https://ja.wikipedia.org/](https://ja.wikipedia.org/))
- **License**: **CC BY-SA 4.0** ([https://creativecommons.org/licenses/by-sa/4.0/](https://creativecommons.org/licenses/by-sa/4.0/))
- **License scope**:
  - The statistical tables in this directory that contain Wikipedia-derived data (`word_deltas.tsv`, `conn_deltas.tsv`, `lex_bigrams.tsv`) are distributed under CC BY-SA 4.0 (attribution and share-alike).
  - Binary dictionaries built with those tables incorporate Wikipedia-derived data and must be distributed with the same CC BY-SA 4.0 attribution and share-alike terms.
  - ReMozc's source code itself remains licensed under BSD-3-Clause.
  - Article text is not included in this repository; only the derived statistics are stored.

## Data Split & Leakage Prevention
- Furigana transcriptions (`Hrkt`) were parsed, verified against `jpn_sentences.tsv.bz2`, and filtered to clean pure-hiragana readings.
- Deterministic SHA-256 split (`seed = 42`) with zero overlap in `reading`, `surface`, `reading[:8]`, or `surface[:8]` across splits:
  - `train.tsv`: 175,551 pairs (used exclusively for training/extraction)
  - `dev.tsv`: 500 pairs (used for hyperparameter selection)
  - `test.tsv`: 500 pairs (held out until final evaluation)
- Modern everyday benchmark (`data/eval/everyday_modern.tsv`, 100 sentences) is independently authored and never used for training.
- Wikipedia (`jawiki`) preprocessing and leakage prevention:
  - Document text is cleaned and reading-assigned with an inverse-lookup lattice over the current dictionary (`reading` / `ReverseDict`) instead of trusting dump annotations.
  - Candidate sentences are filtered with a Forward-Backward minimum marginal filter so that only high-confidence alignments are kept as `reading\tsurface\tmargin` rows.
  - The train/dev split is performed per article title with a deterministic hash (`--seed`, `--dev-mod`, `--dev-count`), so all sentences from one article stay in a single split.
  - Every evaluation set is passed via repeated `--exclude` options (`data/mozc/repo/src/data/dictionary_oss/evaluation.tsv`, `data/eval/everyday_modern.tsv`, `data/eval/long_sentences.tsv`) so their readings and surfaces are removed from all training data.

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

### Reproducing with Wikipedia (`jawiki`) data

The commands below reproduce the Wikipedia-assisted pipeline. The hyperparameters shown are
the values adopted for the Tatoeba run; replace them with the final adopted values once the
Wikipedia training run has been evaluated and its parameters are fixed.

1. Clean the two CirrusSearch shards, assign readings, split by article title, and exclude
   all evaluation sets:
   ```bash
   cargo run --release -p ime-core --example prepare_wikipedia -- \
     remozc-base.dic \
     jawiki_content-20261206-00000.json.bz2 \
     jawiki_content-20261206-00001.json.bz2 \
     --out-train data/tuning/wikipedia_train.tsv \
     --out-dev data/tuning/wikipedia_dev.tsv \
     --dev-count 2000 --dev-mod 200 --seed 42 \
     --min-chars 10 --max-chars 80 \
     --exclude data/mozc/repo/src/data/dictionary_oss/evaluation.tsv \
     --exclude data/eval/everyday_modern.tsv \
     --exclude data/eval/long_sentences.tsv
   ```
2. Train word & connection cost deltas from Tatoeba plus the Wikipedia split:
   ```bash
   cargo run --release -p ime-core --example train_costs -- \
     remozc-base.dic train.tsv \
     --input data/tuning/wikipedia_train.tsv \
     --out-word data/tuning/word_deltas.tsv \
     --out-conn data/tuning/conn_deltas.tsv \
     --epochs 3 --step-cap 40 --conn-step-cap 15 --margin 250 \
     --max-word-delta 700 --max-conn-delta 250 \
     --min-updates 10 --min-abs-delta 60 --l2-decay 0.90
   ```
3. Build the intermediate cost-tuned dictionary (`remozc-step3.dic`) without LEXB:
   ```bash
   cargo run --release -p ime-dictc -- build \
     --mozc-dir <mozc>/src/data/dictionary_oss \
     --cost-deltas data/tuning/word_deltas.tsv \
     --conn-deltas data/tuning/conn_deltas.tsv \
     -o remozc-step3.dic
   ```
4. Extract content-word stem bigrams (`lex_bigrams.tsv`) from the same corpora:
   ```bash
   cargo run --release -p ime-core --example extract_lex_bigrams -- \
     remozc-step3.dic train.tsv \
     --input data/tuning/wikipedia_train.tsv \
     --out data/tuning/lex_bigrams.tsv \
     --min-count 2 --min-pmi 1.0 --k0 3.0 \
     --pmi-scale 300 --max-bonus 1600 --max-entries 39000
   ```
5. Compile the final dictionary with all three tuning tables:
   ```bash
   cargo run --release -p ime-dictc -- build \
     --mozc-dir <mozc>/src/data/dictionary_oss \
     --cost-deltas data/tuning/word_deltas.tsv \
     --conn-deltas data/tuning/conn_deltas.tsv \
     --lex-bigrams data/tuning/lex_bigrams.tsv \
     -o data/remozc-tuned.dic
   ```