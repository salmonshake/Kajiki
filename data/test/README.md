# テスト用サブセット辞書

Mozc の `src/data/dictionary_oss/` と同じ形式で作った、テスト用の小さな辞書。品詞 ID とコストは本物の Mozc とは無関係（形式だけ合わせている）。

- `id.def` — 品詞 ID と品詞名（IPA 形式 7 フィールド）
- `dictionary00.txt`, `dictionary01.txt` — `読み\tlid\trid\tcost\t表層形`（`#` 始まりはコメント）
- `connection_single_column.txt` — `gen_connection.py` が生成する。1 行目が品詞数 N、続く N×N 行が `rid * N + lid` の順のコスト
