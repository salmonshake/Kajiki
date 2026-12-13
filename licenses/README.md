# Third-party data in Kajiki

The dictionary `kajiki.dic` is compiled from the following data. Their notices
are reproduced in this folder (copied into `Kajiki.app/Contents/Resources/Licenses`).

| Data | Used for | License | Notice |
|---|---|---|---|
| Mozc OSS (`src/data/dictionary_oss`, emoji, symbols, typing model, zero query) | the base dictionary, connection costs, segmenter, symbols | BSD-3-Clause and the terms in Mozc's LICENSE | `Mozc-LICENSE.txt` |
| SudachiDict 20261015 (`small_lex.csv`, `core_lex.csv`), Works Applications Co., Ltd. | extra nouns (common nouns, proper nouns, person names; not place names) via `scripts/sudachi_to_mozc.py` | Apache License 2.0; includes UniDic (BSD-3-Clause) and part of mecab-unidic-NEologd | `Apache-2.0.txt`, `SudachiDict-LEGAL.txt` |
| Tatoeba (CC-BY 2.0 FR) and Japanese Wikipedia (CC BY-SA 4.0) | cost tuning tables in `data/tuning` | see the table's terms | `ATTRIBUTION.md` (in Resources) |

Changes made to SudachiDict data: only nouns are taken, readings are converted
from katakana to hiragana, parts of speech are mapped to Mozc's, entries Mozc
already has and spelling variants are dropped, and costs are replaced (the
median Mozc cost of the part of speech plus 1500).
