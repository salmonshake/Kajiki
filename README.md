# ReMozc（仮名）

macOS (Apple Silicon) 向けの日本語 IME を Rust で作るプロジェクト。Mozc の OSS 辞書データを使い、変換エンジン・UI・OS 統合は新しく設計する。設計は [docs/design.md](docs/design.md)。

## 現状（フェーズ 1: 辞書コンパイラ＋変換コア）

| クレート | 内容 |
|---|---|
| `crates/ime-dict` | Mozc ソース（`dictionary*.txt`・`connection_single_column.txt`・`id.def`・`segmenter.def`）のパーサ、バイナリ辞書のビルダ、mmap リーダ |
| `crates/ime-dictc` | 辞書コンパイラ CLI |
| `crates/ime-core` | ローマ字→かな、並列ラティス構築、Viterbi＋A* N-best、文節分割、リライタ、学習、`Engine` |

## 使い方

```bash
# テスト（同梱のサブセット辞書 data/test/ を使う）
cargo test --workspace

# Mozc の OSS 辞書を取得してコンパイル（data/mozc/ は .gitignore 済み）
git clone --depth 1 --filter=blob:none --sparse https://github.com/google/mozc data/mozc/repo
git -C data/mozc/repo sparse-checkout set src/data/dictionary_oss src/data/rules
cargo run --release -p ime-dictc -- build --mozc-dir data/mozc/repo/src/data/dictionary_oss -o data/mozc/remozc.dic

# 変換してみる
cargo run --release -p ime-core --example convert -- data/mozc/remozc.dic kyouhaiitenkidesu

# Mozc の回帰テストセット（evaluation.tsv）で精度と速度を測る
cargo run --release -p ime-core --example evaluate -- data/mozc/remozc.dic \
    data/mozc/repo/src/data/dictionary_oss/evaluation.tsv

# 現行の Mozc OSS と速度・負荷・精度を比べる（Mozc のビルドに bazelisk が必要。手順はスクリプト冒頭）
scripts/bench_vs_mozc.sh
```

## ライセンス

コードは BSD-3-Clause。Mozc の辞書データは Mozc のライセンス（`src/data/dictionary_oss/README.txt`）に従う。リポジトリには Mozc のデータを含めない。
