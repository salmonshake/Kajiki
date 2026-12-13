#!/usr/bin/env python3
"""Compares ReMozc with the current Mozc OSS on the same inputs.

Both engines convert the same readings (whole-sentence top-1, no user history):
- Mozc: `quality_regression_main` built from data/mozc/repo (see bench_vs_mozc.sh).
- ReMozc: the `evaluate` example on data/mozc/remozc.dic.

Prints accuracy per set (Mozc's own regression criterion for evaluation.tsv;
exact sentence match and character accuracy for the sentence sets), speed and
memory under /usr/bin/time -l, startup cost, and sizes. Writes the raw numbers
to the JSON path given as the first argument (optional).

Usage: scripts/compare_mozc.py [out.json]   (REPEAT=20 by default)
"""

import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
MOZC_SRC = ROOT / "data/mozc/repo/src"
MOZC_BIN = MOZC_SRC / "bazel-bin/converter/quality_regression_main"
MOZC_DATA = MOZC_SRC / "bazel-bin/data_manager/oss/mozc.data"
EVAL = MOZC_SRC / "data/dictionary_oss/evaluation.tsv"
DIC = Path(os.environ.get("COMPARE_DIC", ROOT / "data/mozc/remozc.dic"))
REPEAT = int(os.environ.get("REPEAT", "20"))
TARGET = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
OURS = TARGET / "release/examples/evaluate"

# (name, path, reading column, expected column)
SENTENCE_SETS = [
    ("long_sentences", ROOT / "data/eval/long_sentences.tsv"),
    ("everyday_modern", ROOT / "data/eval/everyday_modern.tsv"),
    ("tatoeba_test", ROOT / "data/corpus/tatoeba/test.tsv"),
    ("tatoeba_dev", ROOT / "data/corpus/tatoeba/dev.tsv"),
]


def read_pairs(path):
    pairs = []
    for line in path.read_text(encoding="utf-8").splitlines():
        if not line or line.startswith("#"):
            continue
        cols = line.split("\t")
        if len(cols) >= 2 and cols[0] and cols[1]:
            pairs.append((cols[0], cols[1]))
    return pairs


def evaluation_cases():
    """Conversion cases of Mozc's evaluation.tsv: (reading, command, regex)."""
    cases = []
    for line in EVAL.read_text(encoding="utf-8").splitlines():
        if line.startswith("#"):
            continue
        cols = line.split("\t")
        if len(cols) >= 5 and cols[3].startswith("Conversion"):
            cases.append((cols[1], cols[3], cols[4]))
    return cases


def write_mozc_input(path, cases, repeat=1):
    with open(path, "w", encoding="utf-8") as f:
        for _ in range(repeat):
            for i, (reading, command, regex) in enumerate(cases):
                f.write(f"case{i}\t{reading}\t{regex}\t{command}\n")


def write_ours_input(path, cases, repeat=1):
    with open(path, "w", encoding="utf-8") as f:
        for _ in range(repeat):
            for reading, command, regex in cases:
                f.write(f"OK:\t{reading}\t-\t{command}\t{regex}\t-\n")


def run_mozc(cases, work):
    inp, out = work / "mozc_in.tsv", work / "mozc_out.tsv"
    write_mozc_input(inp, cases)
    subprocess.run(
        [MOZC_BIN, f"--test_files={inp}", f"--data_file={MOZC_DATA}", "--data_type=oss",
         "--engine_type=desktop", f"--output={out}"],
        check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    outputs, oks = {"_order": []}, {"_order": []}
    for line in out.read_text(encoding="utf-8").splitlines():
        cols = line.split("\t")
        if len(cols) >= 3 and cols[0] in ("OK:", "FAILED:"):
            outputs[cols[1]] = cols[2]
            oks[cols[1]] = cols[0] == "OK:"
            outputs["_order"].append(cols[2])
            oks["_order"].append(cols[0] == "OK:")
    return outputs, oks


def run_ours(cases, work):
    inp, dump = work / "ours_in.tsv", work / "ours_dump.tsv"
    write_ours_input(inp, cases)
    subprocess.run([OURS, DIC, inp, "--dump", dump], check=True,
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    outputs, oks = {"_order": []}, {"_order": []}
    for line in dump.read_text(encoding="utf-8").splitlines():
        cols = line.split("\t")
        if len(cols) >= 5:
            outputs[cols[0]] = cols[4]
            oks[cols[0]] = cols[3] == "1"
            outputs["_order"].append(cols[4])
            oks["_order"].append(cols[3] == "1")
    return outputs, oks


def edit_distance(a, b):
    prev = list(range(len(b) + 1))
    for i, ca in enumerate(a, 1):
        cur = [i]
        for j, cb in enumerate(b, 1):
            cur.append(min(prev[j] + 1, cur[j - 1] + 1, prev[j - 1] + (ca != cb)))
        prev = cur
    return prev[-1]


def sentence_scores(pairs, outputs):
    exact = sum(outputs.get(r) == e for r, e in pairs)
    dist = sum(edit_distance(outputs.get(r, ""), e) for r, e in pairs)
    chars = sum(len(e) for _, e in pairs)
    return {"cases": len(pairs), "exact": exact, "char_acc": 1 - dist / chars}


def measure(cmd):
    proc = subprocess.run(["/usr/bin/time", "-l", *map(str, cmd)], stdout=subprocess.DEVNULL,
                          stderr=subprocess.PIPE, text=True, check=True)
    err = proc.stderr
    def num(pattern):
        m = re.search(pattern, err)
        return float(m.group(1)) if m else float("nan")
    line = re.search(r"([\d.]+) real\s+([\d.]+) user\s+([\d.]+) sys", err)
    return {
        "wall": float(line.group(1)) if line else float("nan"),
        "cpu": float(line.group(2)) + float(line.group(3)) if line else float("nan"),
        "rss_mb": num(r"(\d+)\s+maximum resident set size") / 1048576,
        "footprint_mb": num(r"(\d+)\s+peak memory footprint") / 1048576,
        "instructions": num(r"(\d+)\s+instructions retired"),
    }


def timing(cases, work, repeat):
    mozc_in, ours_in = work / "mozc_rep.tsv", work / "ours_rep.tsv"
    write_mozc_input(mozc_in, cases, repeat)
    write_ours_input(ours_in, cases, repeat)
    mozc = measure([MOZC_BIN, f"--test_files={mozc_in}", f"--data_file={MOZC_DATA}",
                    "--data_type=oss", "--engine_type=desktop", "--output=/dev/null"])
    ours = measure([OURS, DIC, ours_in])
    return {"conversions": len(cases) * repeat, "mozc": mozc, "remozc": ours}


def median_wall(cmd, runs=21):
    import time
    times = []
    for _ in range(runs):
        start = time.perf_counter()
        subprocess.run(list(map(str, cmd)), check=True, stdout=subprocess.DEVNULL,
                       stderr=subprocess.DEVNULL)
        times.append(time.perf_counter() - start)
    return sorted(times)[runs // 2]


def best_of(n, fn):
    """Runs fn n times and keeps the run with the least wall time (less noise)."""
    runs = [fn() for _ in range(n)]
    return min(runs, key=lambda r: r["mozc"]["wall"] + r["remozc"]["wall"])


def main():
    subprocess.run(["cargo", "build", "-q", "--release", "-p", "ime-core", "--example", "evaluate"],
                   cwd=ROOT, check=True)
    result = {"repeat": REPEAT, "sets": {}, "timing": {}}
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)

        # Mozc's own regression set, with its own pass/fail rule.
        cases = evaluation_cases()
        mozc_out, mozc_ok = run_mozc(cases, work)
        ours_out, ours_ok = run_ours(cases, work)
        # Per case, in order: the set repeats some readings with other checks.
        mozc_ok_list, ours_ok_list = mozc_ok["_order"], ours_ok["_order"]
        mozc_out_list, ours_out_list = mozc_out["_order"], ours_out["_order"]
        assert len(mozc_ok_list) == len(ours_ok_list) == len(cases)
        pairs = list(zip(mozc_ok_list, ours_ok_list))
        result["sets"]["mozc_evaluation"] = {
            "cases": len(cases),
            "mozc_ok": sum(m for m, _ in pairs),
            "remozc_ok": sum(o for _, o in pairs),
            "only_mozc": sum(m and not o for m, o in pairs),
            "only_remozc": sum(o and not m for m, o in pairs),
            "same_output": sum(a == b for a, b in zip(mozc_out_list, ours_out_list)),
        }
        all_cases = {"mozc_evaluation": cases}

        for name, path in SENTENCE_SETS:
            pairs = read_pairs(path)
            cases = [(r, "Conversion Match", ".*") for r, _ in pairs]
            mozc_out, _ = run_mozc(cases, work)
            ours_out, _ = run_ours(cases, work)
            m = sentence_scores(pairs, mozc_out)
            o = sentence_scores(pairs, ours_out)
            result["sets"][name] = {
                "cases": len(pairs),
                "mozc_exact": m["exact"], "remozc_exact": o["exact"],
                "mozc_char_acc": m["char_acc"], "remozc_char_acc": o["char_acc"],
                "only_mozc": sum(mozc_out.get(r) == e != ours_out.get(r) for r, e in pairs),
                "only_remozc": sum(ours_out.get(r) == e != mozc_out.get(r) for r, e in pairs),
                "same_output": sum(mozc_out.get(r) == ours_out.get(r) for r, _ in pairs),
                "avg_reading_chars": sum(len(r) for r, _ in pairs) / len(pairs),
                "examples_only_mozc": [
                    {"reading": r, "expected": e, "mozc": mozc_out.get(r), "remozc": ours_out.get(r)}
                    for r, e in pairs if mozc_out.get(r) == e != ours_out.get(r)][:8],
                "examples_only_remozc": [
                    {"reading": r, "expected": e, "mozc": mozc_out.get(r), "remozc": ours_out.get(r)}
                    for r, e in pairs if ours_out.get(r) == e != mozc_out.get(r)][:8],
            }
            all_cases[name] = cases

        for name, cases in all_cases.items():
            if os.environ.get("SKIP_TIMING"):
                break
            if name == "tatoeba_dev":
                continue
            result["timing"][name] = best_of(3, lambda c=cases: timing(c, work, REPEAT))
        if not os.environ.get("SKIP_TIMING"):
            # Startup: a process converting one short reading, best of 5 for the
            # counters; wall time is the median of 21 runs (time -l rounds to 10 ms).
            one = [("きょう", "Conversion Match", ".*")]
            result["startup"] = best_of(5, lambda: timing(one, work, 1))
            write_mozc_input(work / "one_mozc.tsv", one)
            write_ours_input(work / "one_ours.tsv", one)
            mozc_cmd = [MOZC_BIN, f"--test_files={work / 'one_mozc.tsv'}", f"--data_file={MOZC_DATA}",
                        "--data_type=oss", "--engine_type=desktop", "--output=/dev/null"]
            ours_cmd = [OURS, DIC, work / "one_ours.tsv"]
            result["startup"]["mozc"]["wall"] = median_wall(mozc_cmd)
            result["startup"]["remozc"]["wall"] = median_wall(ours_cmd)

    result["sizes"] = {
        "mozc_data_bytes": MOZC_DATA.stat().st_size,
        "remozc_dic_bytes": DIC.stat().st_size,
    }
    if len(sys.argv) > 1:
        Path(sys.argv[1]).write_text(json.dumps(result, ensure_ascii=False, indent=1))
    print(json.dumps(result, ensure_ascii=False, indent=1))


if __name__ == "__main__":
    main()
