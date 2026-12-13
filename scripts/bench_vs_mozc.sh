#!/usr/bin/env bash
# Compares Kajiki with the current Mozc OSS on the same conversion cases.
#
# Prerequisites (see README): Mozc checked out at data/mozc/repo, Kajiki's dictionary at
# data/mozc/kajiki.dic, and Mozc's runner built with
#   (cd data/mozc/repo/src && bazelisk build -c opt --macos_minimum_os=12.0 \
#      --host_macos_minimum_os=12.0 //converter:quality_regression_main \
#      //data_manager/oss:mozc_dataset_for_oss)
set -euo pipefail
cd "$(dirname "$0")/.."

REPEAT=${REPEAT:-20}
MOZC_SRC=data/mozc/repo/src
MOZC_BIN=$MOZC_SRC/bazel-bin/converter/quality_regression_main
MOZC_DATA=$MOZC_SRC/bazel-bin/data_manager/oss/mozc.data
EVAL=$MOZC_SRC/data/dictionary_oss/evaluation.tsv
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

cargo build -q --release -p ime-core --example evaluate
OURS=${CARGO_TARGET_DIR:-target}/release/examples/evaluate

# The same conversion cases in each engine's input format.
cat $MOZC_SRC/data/test/quality_regression_test/{oss,regression}.tsv \
  | grep -v '^#' | awk -F'\t' '$4 ~ /^Conversion/' > "$WORK/mozc.tsv"
grep -v '^#' "$EVAL" | awk -F'\t' '$4 ~ /^Conversion/' > "$WORK/ours.tsv"
for _ in $(seq "$REPEAT"); do cat "$WORK/mozc.tsv"; done > "$WORK/mozc_n.tsv"
for _ in $(seq "$REPEAT"); do cat "$WORK/ours.tsv"; done > "$WORK/ours_n.tsv"
echo "cases: $(wc -l < "$WORK/ours.tsv") x $REPEAT"

measure() {
  /usr/bin/time -l "$@" 2>&1 >/dev/null | awk '
    / real/ {r=$1; u=$3; s=$5}
    /maximum resident/ {m=$1}
    /instructions retired/ {i=$1}
    END {printf "wall %.2fs  cpu %.2fs  peak RSS %.0f MB  instructions %.1fG\n", r, u+s, m/1048576, i/1e9}'
}

echo -n "Mozc OSS: "
measure "$MOZC_BIN" --test_files="$WORK/mozc_n.tsv" --data_file="$MOZC_DATA" \
  --data_type=oss --engine_type=desktop --output=/dev/null
echo -n "Kajiki:   "
measure "$OURS" data/mozc/kajiki.dic "$WORK/ours_n.tsv"

echo
echo "accuracy (one pass):"
"$MOZC_BIN" --test_files="$WORK/mozc.tsv" --data_file="$MOZC_DATA" --data_type=oss \
  --engine_type=desktop --output="$WORK/mozc_out.tsv" 2>/dev/null
echo "Mozc OSS: $(grep -c '^OK:' "$WORK/mozc_out.tsv") / $(wc -l < "$WORK/mozc_out.tsv") OK"
"$OURS" data/mozc/kajiki.dic "$EVAL" | grep -E '^all conversion'
