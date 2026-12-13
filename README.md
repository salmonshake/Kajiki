# ReMozc（仮名）

macOS (Apple Silicon) 向けの日本語 IME を Rust で作るプロジェクト。Mozc の OSS 辞書データを使い、変換エンジン・UI・OS 統合は新しく設計する。設計は [docs/design.md](docs/design.md)。

## 現状（フェーズ 3: macOS の入力ソースとして動く）

| クレート | 内容 |
|---|---|
| `crates/ime-dict` | Mozc ソースのパーサ、バイナリ辞書（形式 v5、9.46 MiB）のビルダ、mmap リーダ |
| `crates/ime-dictc` | 辞書コンパイラ CLI |
| `crates/ime-core` | ローマ字→かな、並列ラティス構築、Viterbi＋A* N-best、文節分割、リライタ、学習、`Engine` |
| `crates/ime-session` | 入力の状態機械（入力中・変換中・文節の移動と伸縮・候補の選択・英数/かな） |
| `crates/ime-bridge` | InputMethodKit のサーバ（ReMozc.app の実行ファイル）と、AppKit で描く候補・予測・入力モードのパネル |

まだ無いもの: 設定画面、予測候補のクリックでの選択、絵文字・記号などの変換。

## 使い方

```bash
# テスト（同梱のサブセット辞書 data/test/ を使う）
cargo test --workspace

# Mozc の OSS 辞書を取得してコンパイル（data/mozc/ は .gitignore 済み）
git clone --depth 1 --filter=blob:none --sparse https://github.com/google/mozc data/mozc/repo
git -C data/mozc/repo sparse-checkout set src/data/dictionary_oss src/data/rules src/data/emoji src/data/symbol src/data/emoticon src/data/typing src/data/zero_query
# SudachiDict の名詞（20261015 の small_lex.zip と core_lex.zip を
# http://sudachi.s3-website-ap-northeast-1.amazonaws.com/sudachidict-raw/v1 から取得して
# data/sudachi/20261015/ に展開）を Mozc 形式に変換する
S=data/sudachi/20261015
python3 scripts/sudachi_to_mozc.py --mozc-dir data/mozc/repo/src/data/dictionary_oss \
    --source $S/small_lex.csv:1500 --source $S/core_lex.csv:1500 \
    --exclude-pos small_lex=固有名詞,地名,一般 --exclude-pos core_lex=固有名詞,地名,一般 \
    --out data/sudachi/sudachi_nouns.tsv
cargo run --release -p ime-dictc -- build --mozc-dir data/mozc/repo/src/data/dictionary_oss \
    --cost-deltas data/tuning/word_deltas.tsv --conn-deltas data/tuning/conn_deltas.tsv \
    --lex-bigrams data/tuning/lex_bigrams.tsv --dict data/sudachi/sudachi_nouns.tsv \
    -o data/mozc/remozc.dic

# 変換してみる
cargo run --release -p ime-core --example convert -- data/mozc/remozc.dic kyouhaiitenkidesu

# Mozc の回帰テストセット（evaluation.tsv）で精度と速度を測る
cargo run --release -p ime-core --example evaluate -- data/mozc/remozc.dic \
    data/mozc/repo/src/data/dictionary_oss/evaluation.tsv

# 普段使いの文 100 本で測る（Tatoeba の学習には使っていない）
cargo run --release -p ime-core --example eval_sentences -- data/mozc/remozc.dic data/eval/everyday_modern.tsv

# 現行の Mozc OSS と速度・負荷・精度を比べる（Mozc のビルドに bazelisk が必要。手順はスクリプト冒頭）
scripts/bench_vs_mozc.sh

# 入力ソースとして使う: ReMozc.app を作って ~/Library/Input Methods に入れる
scripts/bundle.sh
scripts/install.sh            # 取り除くときは scripts/install.sh --remove
```

`install.sh` のあと、システム設定を ⌘Q で終了して開き直し、「キーボード」→「入力ソース」→「編集…」→「＋」→「日本語」から ReMozc を追加する。
（追加と削除はシステム設定からしかできない。入力ソースの有効一覧は macOS が保護していて、スクリプトや TIS の API からは書き換えられない。）

## ライセンス

コードは BSD-3-Clause。Mozc の辞書データは Mozc のライセンス（`src/data/dictionary_oss/README.txt`）に従う。リポジトリには Mozc のデータを含めない。

変換の補正表（`data/tuning/`）は統計だけで、本文は含まない。語と連接の補正（`word_deltas.tsv`・`conn_deltas.tsv`）は
[Tatoeba](https://tatoeba.org/) の日本語の例文（CC-BY 2.0 FR）から、内容語の組み合わせ（`lex_bigrams.tsv`）は Tatoeba と
[Wikipedia 日本語版](https://ja.wikipedia.org/)（CC BY-SA 4.0）から作った。`lex_bigrams.tsv` と、それを組み込んだ辞書
（ReMozc.app に入るもの）は CC BY-SA 4.0 で、配布するときは両方の帰属表示と同じ条件での提供が要る。コードは BSD-3-Clause のまま。
出典と作り直し方は `data/tuning/ATTRIBUTION.md`（ReMozc.app にも同梱する）。
