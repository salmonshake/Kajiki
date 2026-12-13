# Tuning Data Attribution & Reproducibility

The statistical tuning tables in this directory (`word_deltas.tsv`, `conn_deltas.tsv`, `lex_bigrams.tsv`) are derived from the **Tatoeba** Japanese corpus (all three) and the **Wikipedia Japanese (`jawiki`)** corpus (`lex_bigrams.tsv` only).

## Source & License
- **Source**: [Tatoeba](https://tatoeba.org/) (`https://downloads.tatoeba.org/exports/per_language/jpn/`)
  - `jpn_sentences.tsv.bz2` (snapshot 2026-12-05, ~3.4 MB)
  - `jpn_transcriptions.tsv.bz2` (snapshot 2026-12-05, ~4.3 MB)
- **License**: **CC-BY 2.0 FR** ([Creative Commons Attribution 2.0 France](https://creativecommons.org/licenses/by/2.0/fr/))
  - Attribution required when distributing dictionaries compiled with these tables.
  - No ShareAlike (SA) restriction; compatible with Kajiki's BSD-3-Clause license.

## Wikipedia Japanese (`jawiki`)

- **Source**: Wikimedia CirrusSearch index dumps ([https://dumps.wikimedia.org/other/cirrus_search_index/](https://dumps.wikimedia.org/other/cirrus_search_index/))
  - `jawiki_content-20261206-00000.json.bz2` … `jawiki_content-20261206-00014.json.bz2`
  - all 15 shards, snapshot 2026-12-06.
- **Contributors**: Wikipedia contributors ([https://ja.wikipedia.org/](https://ja.wikipedia.org/))
- **License**: **CC BY-SA 4.0** ([https://creativecommons.org/licenses/by-sa/4.0/](https://creativecommons.org/licenses/by-sa/4.0/))
- **License scope**:
  - `lex_bigrams.tsv` contains Wikipedia-derived data and is distributed under CC BY-SA 4.0 (attribution and share-alike). `word_deltas.tsv` and `conn_deltas.tsv` are trained on Tatoeba only.
  - Binary dictionaries built with `lex_bigrams.tsv` incorporate Wikipedia-derived data and must be distributed with the same CC BY-SA 4.0 attribution and share-alike terms.
  - Kajiki's source code itself remains licensed under BSD-3-Clause.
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

1. Build baseline dictionary (`kajiki-base.dic`) from Mozc OSS `dictionary_oss`.
2. Train word & connection cost deltas (`word_deltas.tsv`, `conn_deltas.tsv`):
   ```bash
   cargo run --release -p ime-core --example train_costs -- \
     kajiki-base.dic train.tsv \
     --out-word data/tuning/word_deltas.tsv \
     --out-conn data/tuning/conn_deltas.tsv \
     --epochs 3 --step-cap 40 --conn-step-cap 15 --margin 250 \
     --max-word-delta 700 --max-conn-delta 250 \
     --min-updates 10 --min-abs-delta 60 --l2-decay 0.90
   ```
3. Build intermediate cost-tuned dictionary (`kajiki-step3.dic`) and extract content-word stem bigrams (`lex_bigrams.tsv`):
   ```bash
   cargo run --release -p ime-core --example extract_lex_bigrams -- \
     kajiki-step3.dic train.tsv \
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
     -o data/kajiki-tuned.dic
   ```

### Reproducing with Wikipedia (`jawiki`) data (current tables)

The tables in this directory were built as follows (2026-12-12). Word and connection
cost deltas come from Tatoeba alone, so Wikipedia's topic mix does not shift word
preferences; Wikipedia contributes only to the content-word pair table (LEXB).

1. Build the untuned base dictionary:
   ```bash
   cargo run --release -p ime-dictc -- build \
     --mozc-dir <mozc>/src/data/dictionary_oss -o kajiki-base.dic
   ```
2. Clean all 15 CirrusSearch shards, assign readings, split dev by article title, and
   exclude every evaluation set (7.42 M training sentences, 2,000 dev sentences):
   ```bash
   cargo run --release -p ime-core --example prepare_wikipedia -- \
     kajiki-base.dic jawiki_content-20261206-000*.json.bz2 \
     --out-train wiki_train.tsv --out-dev wiki_dev.tsv \
     --exclude <mozc>/src/data/dictionary_oss/evaluation.tsv \
     --exclude data/eval/everyday_modern.tsv --exclude data/eval/long_sentences.tsv \
     --exclude test.tsv --exclude dev.tsv
   ```
   The shards are `https://dumps.wikimedia.org/other/cirrus_search_index/20261206/index_name=jawiki_content/`.
3. Train word & connection cost deltas on Tatoeba only:
   ```bash
   cargo run --release -p ime-core --example train_costs -- \
     kajiki-base.dic train.tsv \
     --out-word data/tuning/word_deltas.tsv --out-conn data/tuning/conn_deltas.tsv \
     --epochs 3 --step-cap 40 --conn-step-cap 15 --margin 250 \
     --max-word-delta 700 --max-conn-delta 250 \
     --min-updates 10 --min-abs-delta 60 --l2-decay 0.90 --batch-size 512
   ```
4. Build the cost-tuned dictionary without LEXB (`kajiki-step3.dic`) and extract the
   pair table from Tatoeba (weight 8) and Wikipedia (weight 1), leaving out
   noun + する pairs:
   ```bash
   cargo run --release -p ime-dictc -- build --mozc-dir <mozc>/src/data/dictionary_oss \
     --cost-deltas data/tuning/word_deltas.tsv --conn-deltas data/tuning/conn_deltas.tsv \
     -o kajiki-step3.dic
   cargo run --release -p ime-core --example extract_lex_bigrams -- kajiki-step3.dic \
     --input train.tsv:8 --input wiki_train.tsv:1.0 --out data/tuning/lex_bigrams.tsv \
     --min-count 2 --min-pmi 1.0 --k0 3.0 --pmi-scale 450 --max-bonus 2400 \
     --max-entries 629000 --skip-suru
   ```
5. Compile the final dictionary with all three tables (README has the command).
