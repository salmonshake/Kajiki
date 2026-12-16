# Kajiki

[English](README.md)

Rust で書いた macOS 用の日本語入力メソッドです。いちばんの目標は速さです。

Kajiki は、Google 日本語入力のオープンソース版である [Mozc](https://github.com/google/mozc) から着想を得て、
Mozc をベースに作りました。システム辞書、品詞と連接コスト、文節の区切りの規則、絵文字・記号のデータ、
打鍵のモデル、回帰テストのセットは Mozc のものを使っています。変換エンジン、辞書の形式、画面、macOS との連携は、
Rust で一から新しく書いています。

名前の由来: Mozc の読みは「もずく」（海藻）です。Kajiki（カジキ）は、海でいちばん速い魚と言われるバショウカジキから
取りました。（0.2.0 より前は ReMozc という名前でした。）

個人のプロジェクトで、Google とは関係ありません。

## 主な機能

- ローマ字入力での変換と予測（ひらがな・カタカナ・半角カナ・全角英字・英字を、それぞれ別の入力ソースとして持ち、
  macOS の標準のキーで切り替え）
- 文節の移動と伸縮。直した区切りは学習します
- 選んだ候補と、よく続けて打つ次の語の学習（確定のあとに次の語を予測）
- キーボードの隣のキーを考えた、ローマ字の打ち間違いの補正
- 絵文字・記号・顔文字の候補
- ユーザー辞書、候補の一覧表示・グリッド表示、日本語・英語の画面
- 設定アプリ（Kajiki 設定）

## Mozc との比較

同じ読みを両方のエンジンで変換して比べました（文全体の 1 位候補、学習なし）。Mozc OSS はソースから `-c opt` で
ビルドしたもの、Apple Silicon の Mac で測りました。`scripts/compare_mozc.py` で再現でき、詳しい報告は
[docs/mozc-comparison.md](docs/mozc-comparison.md) にあります。

| 正しく変換できた文 | Mozc OSS | Kajiki |
|---|---:|---:|
| Mozc の回帰テスト（614 件、Mozc 自身の合否基準） | 76.2% | **81.8%** |
| 長文（60 件、平均 38 字） | 73.3% | **85.0%** |
| 日常文（100 件） | 75.0% | **91.0%** |
| Tatoeba test（500 件、調整に一度も使っていない） | 66.2% | **74.0%** |
| 新しい言葉・人名（25 語） | 18 | **21** |

| 速さとサイズ | Mozc OSS | Kajiki |
|---|---:|---:|
| 1 回の変換（長文） | 1.73 ms | **0.27 ms** |
| 1 回の変換（Tatoeba の文） | 777 µs | **145 µs** |
| 1 回の変換の実行命令数 | 7.5〜10.5 倍多い | — |
| 最大常駐メモリ | 36.5 MB | **22.8 MB** |
| 起動して 1 語変換するまで | 11.2 ms | **5.6 ms** |
| 辞書・データファイル | 18.9 MB | **15.0 MB** |

精度の数字は割り引いて読んでください。長文・日常文・回帰テストは開発中に見てきたセットで、Kajiki のコストは
Tatoeba の別の例文で調整しているため、表記の好みが Tatoeba に寄っています。また、これは変換エンジン同士の比較で、
入力メソッドとしての使い心地全体の比較ではありません（Mozc の製品版である Google 日本語入力は測っていません）。

## プライバシー

- ネットワークは一切使いません。
- 学習した内容は、この Mac の `~/Library/Application Support/Kajiki/` だけに置きます。
  ログインキーチェーンに置いた鍵で暗号化します（AES-256、改ざん検出は HMAC-SHA256）。
- 秘密らしい文字列は学習しません。4 桁以上の数字の並び（カード番号・暗証番号・電話番号）、メールアドレス、URL、
  パスワードらしい英数字（英字と数字が混じった 8 文字以上）です。見た目で判定しているだけなので、保証ではありません。
  3 桁の番号や、英字だけのパスワードは当てはまりません。入力メニューの「学習しないモード」にすると、学習を完全に止めます。
- ログ（`~/Library/Logs/Kajiki/`）に、打った文字は残しません。

## 動作環境

- macOS 14 以降、Apple Silicon（arm64）
- 最近の安定版 Rust ツールチェーン（edition 2024。開発に使ったのは Rust 1.100）
- Xcode か Command Line Tools（設定アプリとアイコンを作る Swift のため）
- git・curl・python3（辞書の材料の取得と変換のため）

## ビルドとインストール

```sh
git clone https://github.com/salmonshake/Kajiki.git
cd Kajiki

# 1. 辞書の材料（版は固定、合わせて約 220 MB）を取得して、data/mozc/kajiki.dic を作る
scripts/build-dictionary.sh

# 2. Kajiki.app（入力メソッド。設定アプリも中に入る）を作る
scripts/bundle.sh

# 3. ~/Library/Input Methods に入れる
scripts/install.sh
```

そのあと、システム設定が開いていれば ⌘Q で終了して開き直し、「キーボード」→「入力ソース」→「編集…」→「＋」→
「日本語」から Kajiki を追加します。入力ソースの追加は、macOS の仕組み上ここからしかできません。

アプリはアドホック署名です。自分の Mac でビルドしたものを使うだけなら、これで十分です。
ただし、作り直した版は macOS から見ると別のアプリになるので、更新のあとに一度だけ
「Kajiki がキーチェーンの鍵を使ってよいか」をたずねられます。「常に許可」を選んでください。
（拒否しても Kajiki は使えますが、そのとき学習した内容は保存しません。それまでの学習が消えることはありません。）

更新は、pull して 3 つの手順をもう一度実行します。取り除くには:

```sh
scripts/install.sh --remove
```

を実行して、システム設定の入力ソースからも外します。学習した内容は、消すまで
`~/Library/Application Support/Kajiki/` に残ります（設定アプリの「変換学習をリセット」でも消せます）。

### Mac 全体に入れる（任意。より安全）

入力メソッドは、打ったキーをすべて受け取ります。`~/Library/Input Methods` に置いた Kajiki は、
あなたの権限で動くどのプログラムでも、確認なしに差し替えられます。差し替えに管理者の権限が要るようにするには、
`/Library/Input Methods` に入れます:

```sh
scripts/install.sh --system
```

パスワードをたずねられます（sudo）。ホームフォルダ側のコピーを取り除き、root が所有するコピーを入れます。
この Mac のどのアカウントからも追加できるようになります。更新も同じコマンドで、取り除くのは
`scripts/install.sh --remove` です。入れたあと入力メニューから Kajiki が消えていたら、システム設定でもう一度追加してください。
これは差し替えを難しくするもので、完全な防御ではありません。あなたの権限で動くソフトウェアは、
別の入力メソッドを自分で登録することもできます。

## 開発

```sh
cargo test --workspace     # data/test の小さな辞書を使う
swift test --package-path settings-app   # 設定アプリ（Xcode が要る）
cargo run --release -p ime-core --example convert -- data/mozc/kajiki.dic kyouhaiitenkidesu
cargo run --release -p ime-core --example evaluate -- data/mozc/kajiki.dic \
    data/mozc/repo/src/data/dictionary_oss/evaluation.tsv
```

普段使っている Kajiki に影響を与えずに変更を試すには、開発版を作って入れます。開発版は「Kajiki Dev」という別の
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
| `crates/ime-bridge` | InputMethodKit のサーバ（Kajiki.app）と候補のパネル |
| `settings-app` | SwiftUI の設定アプリ |

設計のメモは [docs/design.md](docs/design.md)。Mozc OSS との比較には、Mozc 自体のビルドが要ります
（`scripts/compare_mozc.py` を参照）。

## 謝辞

Kajiki は Mozc なしには生まれませんでした。Mozc をオープンソースとして公開してくださった Google の Mozc の開発者の
みなさんと、Mozc とその辞書に貢献してきたすべての方に、心から感謝します。

辞書の材料をお借りしている、SudachiDict のワークスアプリケーションズ、UniDic と NEologd のプロジェクト、
Tatoeba と Wikipedia の投稿者のみなさんにも感謝します。

## 不具合の報告・貢献・セキュリティ

Issue やプルリクエストを歓迎します。セキュリティの問題は、公開の Issue ではなく
[SECURITY.md](SECURITY.md) の方法で非公開でお知らせください。変更点は [CHANGELOG.md](CHANGELOG.md) にあります。

## ライセンス

コードは [BSD 3-Clause License](LICENSE) です。

辞書 `kajiki.dic` は他者のデータから作るので、アプリにそれぞれの表示を同梱しています
（`licenses/`。`Kajiki.app/Contents/Resources/Licenses` にコピーされます）。

- Mozc OSS の辞書データ: BSD 3-Clause と Mozc の LICENSE の条件（このリポジトリには含めず、
  `scripts/build-dictionary.sh` が取得します）
- SudachiDict（株式会社ワークスアプリケーションズ）: Apache License 2.0。UniDic（BSD 3-Clause）と
  mecab-unidic-NEologd の一部を含みます（同じく取得します）
- `data/tuning` のコスト補正表は、[Tatoeba](https://tatoeba.org/)（CC-BY 2.0 FR）と
  [Wikipedia 日本語版](https://ja.wikipedia.org/)（CC BY-SA 4.0）から作った統計です。Wikipedia の分があるので、
  `data/tuning/lex_bigrams.tsv` と、それを組み込んだ辞書は CC BY-SA 4.0 です。再配布するときは、
  同じ帰属表示をして、同じ条件で提供してください。詳しくは
  [data/tuning/ATTRIBUTION.md](data/tuning/ATTRIBUTION.md)。
