#!/usr/bin/env python3
"""Converts SudachiDict source CSVs into an extra Mozc-format dictionary TSV.

Only nouns are taken (common nouns, proper nouns, person and place names):
verbs and adjectives would need Mozc's inflection classes per form. Entries
Mozc already has (same reading and surface, any POS) and Sudachi's spelling
variants (a NormalizedForm other than the word itself) are skipped.

Each word gets the median Mozc cost of its POS plus an offset, so it never
outranks an existing Mozc word of the same reading but can win where Mozc
has nothing for the whole reading (e.g. a full name).

Output lines: reading <TAB> lid <TAB> rid <TAB> cost <TAB> surface
(pass with `ime-dictc build --dict <file>`).

Usage:
  scripts/sudachi_to_mozc.py --mozc-dir data/mozc/repo/src/data/dictionary_oss \
      --source small_lex.csv:500 --source core_lex.csv:500 --source notcore_lex.csv:1500 \
      [--exclude-pos notcore_lex=固有名詞,人名,一般] --out data/sudachi/sudachi_nouns.tsv

SudachiDict (c) Works Applications Co., Ltd., Apache License 2.0; it includes
UniDic and part of mecab-ipadic-NEologd.
"""

import argparse
import csv
import glob
import statistics
import sys
from collections import Counter, defaultdict
from pathlib import Path

# Sudachi POS (first four fields) -> Mozc id.def POS.
POS_MAP = {
    ("名詞", "普通名詞", "一般", "*"): "名詞,一般,*,*,*,*,*",
    ("名詞", "普通名詞", "サ変可能", "*"): "名詞,サ変接続,*,*,*,*,*",
    ("名詞", "普通名詞", "サ変形状詞可能", "*"): "名詞,サ変接続,*,*,*,*,*",
    ("名詞", "普通名詞", "形状詞可能", "*"): "名詞,形容動詞語幹,*,*,*,*,*",
    ("名詞", "固有名詞", "一般", "*"): "名詞,固有名詞,一般,*,*,*,*",
    ("名詞", "固有名詞", "人名", "一般"): "名詞,固有名詞,人名,一般,*,*,*",
    ("名詞", "固有名詞", "人名", "名"): "名詞,固有名詞,人名,名,*,*,*",
    ("名詞", "固有名詞", "人名", "姓"): "名詞,固有名詞,人名,姓,*,*,*",
    ("名詞", "固有名詞", "地名", "一般"): "名詞,固有名詞,地域,一般,*,*,*",
    ("名詞", "固有名詞", "地名", "国"): "名詞,固有名詞,地域,国,*,*,*",
}

MAX_READING = 24
MAX_SURFACE = 32


def to_hiragana(katakana):
    out = []
    for ch in katakana:
        code = ord(ch)
        if 0x30A1 <= code <= 0x30F6:
            out.append(chr(code - 0x60))
        elif ch == "ー":
            out.append(ch)
        else:
            return None
    return "".join(out)


def is_hiragana_reading(text):
    return all(0x3041 <= ord(c) <= 0x3096 or c == "ー" for c in text)


def clean_surface(text):
    if not text or len(text) > MAX_SURFACE:
        return None
    if any(c in "\t\n\r" or ord(c) < 0x20 for c in text):
        return None
    if "\\u" in text:  # escaped commas and the like
        return None
    return text


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--mozc-dir", required=True)
    ap.add_argument("--source", action="append", required=True,
                    help="CSV path:cost-offset (repeatable)")
    ap.add_argument("--exclude-pos", action="append", default=[],
                    help="source=POS2,POS3,POS4 to skip, e.g. notcore_lex=固有名詞,人名,一般")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    mozc_dir = Path(args.mozc_dir)
    pos_ids = {}
    for line in (mozc_dir / "id.def").read_text(encoding="utf-8").splitlines():
        pid, pos = line.split(" ", 1)
        pos_ids[pos.strip()] = int(pid)
    wanted_ids = {pos_ids[p] for p in POS_MAP.values()}

    existing = set()
    costs = defaultdict(list)
    for path in sorted(glob.glob(str(mozc_dir / "dictionary0*.txt"))):
        for line in open(path, encoding="utf-8"):
            cols = line.rstrip("\n").split("\t")
            existing.add((cols[0], cols[4]))
            lid = int(cols[1])
            if lid in wanted_ids:
                costs[lid].append(int(cols[3]))
    median = {lid: int(statistics.median(v)) for lid, v in costs.items()}

    excludes = defaultdict(set)  # source name -> POS tails
    for item in args.exclude_pos:
        name, _, pos = item.partition("=")
        excludes[name].add(pos)

    added = {}
    stats = Counter()
    for spec in args.source:
        path, _, offset = spec.rpartition(":")
        offset = int(offset)
        name = Path(path).stem
        with open(path, encoding="utf-8", newline="") as fh:
            reader = csv.reader(fh)
            next(reader)  # header
            for row in reader:
                if len(row) < 13:
                    stats["short row"] += 1
                    continue
                key = tuple(row[5:9])
                mozc_pos = POS_MAP.get(key)
                if mozc_pos is None:
                    stats["other POS"] += 1
                    continue
                if ",".join(row[6:9]) in excludes[name]:
                    stats["excluded POS"] += 1
                    continue
                surface = clean_surface(row[4] or row[0])
                reading = to_hiragana(row[11])
                if surface is None or not reading:
                    stats["bad surface/reading"] += 1
                    continue
                if not (2 <= len(reading) <= MAX_READING) or not is_hiragana_reading(reading):
                    stats["reading length"] += 1
                    continue
                if surface == reading:
                    stats["surface is the reading"] += 1
                    continue
                normalized = row[12]
                if normalized and normalized.split(",")[0] != surface:
                    stats["spelling variant"] += 1
                    continue
                if (reading, surface) in existing:
                    stats["already in Mozc"] += 1
                    continue
                if (reading, surface) in added:
                    stats["duplicate"] += 1
                    continue
                pid = pos_ids[mozc_pos]
                cost = min(median[pid] + offset, 32767)
                added[(reading, surface)] = (pid, cost)
                stats[f"added from {name}"] += 1

    with open(args.out, "w", encoding="utf-8") as out:
        for (reading, surface), (pid, cost) in sorted(added.items()):
            out.write(f"{reading}\t{pid}\t{pid}\t{cost}\t{surface}\n")
    for key, n in sorted(stats.items()):
        print(f"{key}: {n}", file=sys.stderr)
    print(f"wrote {len(added)} entries to {args.out}", file=sys.stderr)


if __name__ == "__main__":
    main()
