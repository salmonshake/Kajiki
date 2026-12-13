#!/usr/bin/env bash
# Fetches the dictionary sources (pinned versions) and compiles
# data/mozc/remozc.dic.
#
#   scripts/build-dictionary.sh
#
# Downloads (about 220 MB in all; skipped when already present):
#   - Mozc OSS at a fixed commit, only src/data (git sparse checkout)
#     -> data/mozc/repo
#   - SudachiDict 20261015 small_lex.zip and core_lex.zip (checked by SHA-256)
#     -> data/sudachi/20261015
# The cost-tuning tables come with this repository (data/tuning).
set -euo pipefail
cd "$(dirname "$0")/.."

MOZC_URL=https://github.com/google/mozc
MOZC_COMMIT=2b9916deb8204f121a91e6ddad7bf88f0567d706
SUDACHI_VERSION=20261015
SUDACHI_URL=https://sudachi.s3.ap-northeast-1.amazonaws.com/sudachidict-raw/v1/$SUDACHI_VERSION
SUDACHI_SMALL_SHA256=981b78cdc532ce058b34c76cd9acd3c9a6c771cc0ce528d7de92424b21172125
SUDACHI_CORE_SHA256=e9ac06222f0ce401a0fef9b129e61e93d59e3ff395a1b037f498962ee5b8ad8b

MOZC_DIR=data/mozc/repo
SUDACHI_DIR=data/sudachi/$SUDACHI_VERSION
OUT=data/mozc/remozc.dic

# 1. Mozc's data at the pinned commit.
if [ ! -d "$MOZC_DIR/.git" ]; then
  echo "fetching Mozc OSS data ($MOZC_COMMIT)"
  mkdir -p data/mozc
  # --sparse checks out only the top level; then only src/data is added.
  git clone --quiet --filter=blob:none --sparse "$MOZC_URL" "$MOZC_DIR"
  git -C "$MOZC_DIR" sparse-checkout set src/data
fi
if [ "$(git -C "$MOZC_DIR" rev-parse HEAD 2>/dev/null)" != "$MOZC_COMMIT" ]; then
  git -C "$MOZC_DIR" fetch --quiet origin "$MOZC_COMMIT" 2>/dev/null || true
  git -C "$MOZC_DIR" checkout --quiet --detach "$MOZC_COMMIT"
fi
[ -f "$MOZC_DIR/src/data/dictionary_oss/id.def" ] || {
  echo "$MOZC_DIR has no src/data/dictionary_oss; remove it and run again" >&2
  exit 1
}

# 2. SudachiDict sources, verified.
fetch_sudachi() {
  local name=$1 sha=$2
  local zip=$SUDACHI_DIR/$name.zip
  if [ ! -f "$zip" ] || ! echo "$sha  $zip" | shasum -a 256 -c --status; then
    echo "fetching SudachiDict $SUDACHI_VERSION $name.zip"
    curl -fL --retry 3 --progress-bar -o "$zip.part" "$SUDACHI_URL/$name.zip"
    mv "$zip.part" "$zip"
  fi
  echo "$sha  $zip" | shasum -a 256 -c --status || {
    echo "checksum mismatch for $zip" >&2
    exit 1
  }
  if [ ! -f "$SUDACHI_DIR/$name.csv" ] || [ "$zip" -nt "$SUDACHI_DIR/$name.csv" ]; then
    unzip -oq "$zip" "$name.csv" -d "$SUDACHI_DIR"
  fi
}
mkdir -p "$SUDACHI_DIR"
fetch_sudachi small_lex "$SUDACHI_SMALL_SHA256"
fetch_sudachi core_lex "$SUDACHI_CORE_SHA256"

# 3. SudachiDict nouns as an extra Mozc-format dictionary.
python3 scripts/sudachi_to_mozc.py --mozc-dir "$MOZC_DIR/src/data/dictionary_oss" \
  --source "$SUDACHI_DIR/small_lex.csv:1500" --source "$SUDACHI_DIR/core_lex.csv:1500" \
  --exclude-pos small_lex=固有名詞,地名,一般 --exclude-pos core_lex=固有名詞,地名,一般 \
  --out data/sudachi/sudachi_nouns.tsv

# 4. The dictionary.
cargo run --release -q -p ime-dictc -- build --mozc-dir "$MOZC_DIR/src/data/dictionary_oss" \
  --cost-deltas data/tuning/word_deltas.tsv --conn-deltas data/tuning/conn_deltas.tsv \
  --lex-bigrams data/tuning/lex_bigrams.tsv --dict data/sudachi/sudachi_nouns.tsv \
  -o "$OUT"
