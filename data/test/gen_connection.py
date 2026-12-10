#!/usr/bin/env python3
"""Generates connection_single_column.txt for the test subset (Mozc format).

Line 1 is the POS count N; then N*N costs where index = rid * N + lid.
"""
import sys

N = 22
NOUN = {1, 2, 3, 12, 16, 19, 21}
NUM, SUFFIX = 4, 5
PARTICLE = {6, 7}
FINAL = 17
AUX = {8, 20}
ADJ = {9, 10}
VERB = {11, 13}
PREFIX, SYMBOL, ADVERB = 14, 15, 18
CONTENT = NOUN | {NUM} | ADJ | VERB | {PREFIX, ADVERB, SYMBOL}


def cost(rid, lid):
    if rid == 0 and lid == 0:
        return 0
    if lid == 0:  # -> EOS
        if rid in AUX or rid == FINAL:
            return 100
        if rid in ADJ:
            return 700
        if rid in VERB:
            return 500
        if rid in NOUN or rid in (NUM, SUFFIX):
            return 800
        if rid in PARTICLE:
            return 1500
        return 3000
    if rid == 0:  # BOS ->
        return 500 if lid in CONTENT else 4000
    if rid == PREFIX:
        return 200 if lid in NOUN else 5000
    if rid == NUM:
        return {NUM: 50, SUFFIX: 100}.get(lid, 300 if lid in PARTICLE else 2500)
    if rid in NOUN or rid == SUFFIX:
        if lid in PARTICLE or lid == FINAL:
            return 200
        if lid in AUX:
            return 300 if rid != 19 else 200
        if lid == SUFFIX:
            return 3000
        if lid in VERB and rid == 12:
            return 300
        return 2500
    if rid in PARTICLE:
        return 500 if lid in CONTENT else 3500
    if rid in AUX:
        return 200 if lid == FINAL else 2000
    if rid in ADJ:
        if lid in NOUN:
            return 400
        if lid in AUX or lid == FINAL:
            return 300
        return 2000
    if rid in VERB:
        if lid == FINAL:
            return 400
        if lid in NOUN:
            return 1500
        return 2000
    if rid == ADVERB:
        return 300 if lid in ADJ | VERB else 1500
    if rid == FINAL:
        return 3000
    return 1000


def main(out):
    with open(out, "w", encoding="utf-8") as f:
        f.write(f"{N}\n")
        for rid in range(N):
            for lid in range(N):
                f.write(f"{cost(rid, lid)}\n")


if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) > 1 else "connection_single_column.txt")
