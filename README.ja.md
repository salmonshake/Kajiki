# ReMozc

[English](README.md)

Rust で書いた macOS 用の日本語入力メソッドです。[Mozc](https://github.com/google/mozc)（Google 日本語入力の
オープンソース版）の辞書データを土台に、変換エンジン・画面・macOS との連携を新しく作っています。

個人のプロジェクトで、Google とは関係ありません。

## 主な機能

- ローマ字入力での変換と予測（ひらがな・カタカナ・半角カナ・全角英字・英字を、それぞれ別の入力ソースとして持ち、
  macOS の標準のキーで切り替え）
- 文節の移動と伸縮。直した区切りは学習します
- 選んだ候補と、よく続けて打つ次の語の学習（確定のあとに次の語を予測）
- キーボードの隣のキーを考えた、ローマ字の打ち間違いの補正
- 絵文字・記号・顔文字の候補
- ユーザー辞書、候補の一覧表示・グリッド表示、日本語・英語の画面
- 設定アプリ（ReMozc 設定）

Mozc の回帰テストと、調整に使っていない Tatoeba の例文で、現行の Mozc OSS のエンジンより多くの文を正しく変換し、
速さは 5〜6 倍、メモリも少なく済みます。詳しくは [docs/mozc-comparison.md](docs/mozc-comparison.md)。

## プライバシー

- ネットワークは一切使いません。
- 学習した内容は、この Mac の `~/Library/Application Support/ReMozc/` だけに置きます。
  ログインキーチェーンに置いた鍵で暗号化します（AES-256、改ざん検出は HMAC-SHA256）。
- 秘密らしい文字列は学習しません。4 桁以上の数字の並び（カード番号・暗証番号・電話番号）、メールアドレス、URL、
  パスワードらしい英数字です。入力メニューの「学習しないモード」にすると、学習を完全に止めます。
- ログ（`~/Library/Logs/ReMozc/`）に、打った文字は残しません。

## 動作環境

- macOS 14 以降、Apple Silicon（arm64）
- 最近の安定版 Rust ツールチェーン（edition 2024。開発に使ったのは Rust 1.100）
- Xcode か Command Line Tools（設定アプリとアイコンを作る Swift のため）
- git・curl・python3（辞書の材料の取得と変換のため）

## ビルドとインストール

```sh
git clone https://github.com/salmonshake/ReMozc.git
cd ReMozc

# 1. 辞書の材料（版は固定、合わせて約 220 MB）を取得して、data/mozc/remozc.dic を作る
scripts/build-dictionary.sh

# 2. ReMozc.app（入力メソッド。設定アプリも中に入る）を作る
scripts/bundle.sh

# 3. ~/Library/Input Methods に入れる
scripts/install.sh
```

そのあと、システム設定が開いていれば ⌘Q で終了して開き直し、「キーボード」→「入力ソース」→「編集…」→「＋」→
「日本語」から ReMozc を追加します。入力ソースの追加は、macOS の仕組み上ここからしかできません。

アプリはアドホック署名です。自分の Mac でビルドしたものを使うだけなら、これで十分です。
ただし、作り直した版は macOS から見ると別のアプリになるので、更新のあとに一度だけ
「ReMozc がキーチェーンの鍵を使ってよいか」をたずねられます。「常に許可」を選んでください。
（拒否しても ReMozc は使えますが、そのとき学習した内容は保存しません。それまでの学習が消えることはありません。）

更新は、pull して 3 つの手順をもう一度実行します。取り除くには:

```sh
scripts/install.sh --remove
```

を実行して、システム設定の入力ソースからも外します。学習した内容は、消すまで
`~/Library/Application Support/ReMozc/` に残ります（設定アプリの「変換学習をリセット」でも消せます）。

## 開発

```sh
cargo test --workspace     # data/test の小さな辞書を使う
cargo run --release -p ime-core --example convert -- data/mozc/remozc.dic kyouhaiitenkidesu
cargo run --release -p ime-core --example evaluate -- data/mozc/remozc.dic \
    data/mozc/repo/src/data/dictionary_oss/evaluation.tsv
```

普段使っている ReMozc に影響を与えずに変更を試すには、開発版を作って入れます。開発版は「ReMozc Dev」という別の
入力ソースで、学習履歴・設定・ログ・キーチェーンの鍵も別です:

```sh
scripts/bundle.sh --dev
scripts/install.sh --dev           # 取り除くときは scripts/install.sh --dev --remove
```

| クレート | 内容 |
|---|---|
| `crates/ime-dict` | Mozc のソースのパーサ、小さなバイナリ辞書の形式と、mmap で読むリーダ |
| `crates/ime-dictc` | 辞書コンパイラ |
| `crates/ime-core` | ローマ字→かな、ラティス、Viterbi と N-best 探索、文節分割、リライタ、学習 |
| `crates/ime-session` | 入力の状態機械（入力中・変換中・文節・候補・入力モード） |
| `crates/ime-bridge` | InputMethodKit のサーバ（ReMozc.app）と候補のパネル |
| `settings-app` | SwiftUI の設定アプリ |

設計のメモは [docs/design.md](docs/design.md)。Mozc OSS との比較には、Mozc 自体のビルドが要ります
（`scripts/compare_mozc.py` を参照）。

## ライセンス

コードは [BSD 3-Clause License](LICENSE) です。

辞書 `remozc.dic` は他者のデータから作るので、アプリにそれぞれの表示を同梱しています
（`licenses/`。`ReMozc.app/Contents/Resources/Licenses` にコピーされます）。

- Mozc OSS の辞書データ: BSD 3-Clause と Mozc の LICENSE の条件（このリポジトリには含めず、
  `scripts/build-dictionary.sh` が取得します）
- SudachiDict（株式会社ワークスアプリケーションズ）: Apache License 2.0。UniDic（BSD 3-Clause）と
  mecab-unidic-NEologd の一部を含みます（同じく取得します）
- `data/tuning` のコスト補正表は、[Tatoeba](https://tatoeba.org/)（CC-BY 2.0 FR）と
  [Wikipedia 日本語版](https://ja.wikipedia.org/)（CC BY-SA 4.0）から作った統計です。Wikipedia の分があるので、
  `data/tuning/lex_bigrams.tsv` と、それを組み込んだ辞書は CC BY-SA 4.0 です。再配布するときは、
  同じ帰属表示をして、同じ条件で提供してください。詳しくは
  [data/tuning/ATTRIBUTION.md](data/tuning/ATTRIBUTION.md)。
