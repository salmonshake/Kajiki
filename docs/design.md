# ReMozc 設計方針（仮名）

macOS (Apple Silicon) 向け日本語 IME。Mozc の OSS 辞書データを使い、変換エンジン・UI・OS 統合は Rust で新しく設計する。
LLM／AI 推論は使わない。

## 1. 全体アーキテクチャ（プロセス分離）

```
┌──────────────────────── ReMozc.app（/Library/Input Methods/） ────────────────────────┐
│  ime-bridge（メイン実行ファイル, objc2）                                                │
│   ├ NSApplication + IMKServer + IMKInputController サブクラス                           │
│   ├ キーイベント → Composer（ローマ字→かな）→ ime-core Engine（同一プロセス・mmap 辞書）  │
│   └ 候補表示は UDS（ime-protocol）で UI プロセスへ送る                                  │
│                                                                                         │
│  Contents/Helpers/ReMozcCandidates.app（ime-ui, GPUI, LSUIElement）                     │
│   └ NonactivatingPanel 候補ウィンドウ。描画だけを担当し、状態は bridge が持つ           │
└─────────────────────────────────────────────────────────────────────────────────────────┘
```

- **GPUI と IMK を別プロセスにする理由**: どちらも NSApplication のメインループを握る前提で設計されている。GPUI の `Application::run` と IMKServer の
  ライフサイクル（クライアントごとのコントローラ生成・破棄）を 1 つのループに同居させると、片方の前提が崩れる。UI プロセスが落ちても入力は止まらない（候補が出ないだけ）。
- **変換エンジンは bridge と同じプロセスに置く**: キー入力ごとの変換は数 ms 以内に返す必要がある。IPC を挟まず、mmap した辞書を直接引く。
  エンジンの API は `Send + Sync` にしておく。こうすれば、将来 Mozc の mozc_server のような別プロセスに分けたくなっても移せる。
- IPC: Unix Domain Socket。フレームは長さ（u32 LE）＋JSON。候補ウィンドウ向けのメッセージは小さく、頻度も 120Hz 未満なので JSON で十分で、デバッグしやすい。

## 2. クレート構成

| クレート | 種別 | 役割 | フェーズ |
|---|---|---|---|
| `crates/ime-dict` | lib | バイナリ辞書の形式定義・Mozc ソースのパース・ビルダ・mmap リーダ | 1 |
| `crates/ime-dictc` | bin | 辞書コンパイラ CLI（Mozc の `data/dictionary_oss` → `remozc.dic`） | 1 |
| `crates/ime-core` | lib | ローマ字→かな、ラティス、Viterbi＋N-best、文節化、リライタ、学習、Engine | 1 |
| `crates/ime-session` | lib | 入力の状態機械（入力中・変換中・文節・候補選択）。macOS 非依存 | 3 |
| `crates/ime-protocol` | lib | bridge ⇔ UI の IPC メッセージ（serde）とフレーミング | 3 |
| `crates/ime-ui` | lib + bin | GPUI 候補ウィンドウ・入力モード HUD・予測候補（NonactivatingPanel、ライト/ダーク追従）。bin `remozc-candidates` は UI ヘルパー | 2〜3 |
| `crates/ime-bridge` | bin | objc2 による IMKServer / IMKInputController | 3 |
| `scripts/bundle.sh` | script | `.app` バンドル生成・ad-hoc 署名（インストールは別手順） | 3 |

## 3. バイナリ辞書 `remozc.dic`（ime-dict）

1 ファイルを mmap し、セクションごとにゼロコピーで読む。数値はすべてリトルエンディアン。

```
Header:  magic "RMZCDIC\0" (8) | version u32 (=4) | section_count u32
Section table: section_count × { tag [u8;4] | offset u64 | len u64 }   （各セクションは 8 バイト境界に揃える）
Sections:
  "KEYS" fst::Map   読み(UTF-8) → その読みの先頭エントリの番号（単調増加なので FST が小さい）
  "POSP" count u32 | (lid u16, rid u16)[count]   (lid, rid) の組（Mozc 辞書で 11,286 組）
  "ENTR" ヘッダ（件数・レコード長・各フィールドのビット幅・cost の下駄）+ ビット詰めの固定長レコード
                    （Mozc 辞書で 7 バイト）: 末尾 1 | 種類 4 | 表層の位置 22 | pos_pair 14 | cost 15 bit
                    種類 = 文字列（読みの末尾 0〜13 文字を後ろに足す）/ 読みと同じ / 読みのカタカナ。
                    API には従来どおり 32 bit の tail（位置 25 | 末尾文字数 4 | 種類 2 | 末尾 1）を組み立てて渡す
  "STRS" 文字の符号表（出現の多い順。上位 233 字は 1 バイト、残りは 2 バイト）+ 文字列プール
         （重複なし、LEB128 のバイト長 + 符号）。表層のうち読みの末尾と同じ部分は持たない
         （書く / 書き / 書け は「書」を共有）。読み・カタカナと同じ表層は持たない
  "CONN" 圧縮した連接表: 行ごとの最頻値 + 例外セルのビットマップ（u64）+ ワード単位の累積数 + 例外値
         cost = bit が 0 なら default[rid]、1 なら values[row_start[rid] + rank + popcount]（O(1)）
  "SEGB" 文節境界: rid / lid ごとのクラス番号 + クラス × クラスのビット（Mozc で 40 × 31 クラス）
  "BDRY" boundary.def の PREFIX / SUFFIX ペナルティ（品詞 ID ごとの u16）
  "COLL" fst::Set   コロケーション
  "POSC" count u32 | u8[count]       品詞 ID → PosClass（id.def から導出）
  "POSN" count u32 | u32[count+1] オフセット | UTF-8   品詞名
```

- 読みの検索: FST をバイト単位で直接たどり、入力の各接頭辞で終端に達したところを列挙する（common prefix search）。予測変換用に前方一致検索（`fst::automaton::Str::starts_with`）も持つ。
- 同じ読みのエントリは連続して並べ、コスト昇順にソートする。
- Mozc ソースの形式:
  - `dictionary0X.txt`: `読み \t lid \t rid \t cost \t 表層形`
  - `connection_single_column.txt`: 1 行目が品詞数 N、続く N×N 行が `index = rid * N + lid` の順のコスト
  - `id.def`: `ID 品詞1,品詞2,...`（IPA 形式 7 フィールド）
- ビルドの並列化: 辞書ファイルごとの解析を rayon で並列化し、`par_sort` で整列する。
- テスト用に、Mozc と同じ形式のサブセット（`data/test/`）を同梱する。フル辞書は Mozc リポジトリから取り込む。

## 4. 変換パイプライン（ime-core）

```
ローマ字 ──Composer──▶ かな ──┬─▶ ラティス構築（開始位置ごとに rayon 並列で common prefix search）
                              │      └ 未知語ノード（1 文字ひらがな・連続カタカナ・数字列）
                              │   ▶ 前向き Viterbi（最小コスト・各ノードの最良前向きコスト）
                              │   ▶ 後ろ向き A* による N-best（前向きコストを厳密なヒューリスティックに使う）
                              │   ▶ 文節化（品詞クラスによる自立語＋付属語のまとまり）
                              │   ▶ 文節ごとの候補生成（境界を固定した部分 N-best、文節間を rayon 並列）
                              └─▶ リライタ群（rayon::join で並列）
                                     ひらがな / カタカナ / 半角カナ / 全角・半角英数 / 数字（漢数字・全角）
                                     / 単漢字 / 日付 / ユーザー履歴（学習）
                              ▶ マージ・重複除去・学習による並べ替え → Conversion
```

- **コスト**: `word_cost + connection(prev.rid, lid)` の総和が最小の経路を選ぶ。学習済みの（読み, 表層）を持つノードは、ラティス上でコストを下げる（文中の位置にかかわらず効く）。
- **N-best**: 前向き Viterbi で各ノードから BOS までの最小コストを求め、EOS 側からの A*（優先度付きキュー）で上位 k 経路を厳密な順序で列挙する。
- **文節**: 付属語（助詞・助動詞・非自立・接尾）は直前の文節に付き、接頭詞は直後に付く。それ以外の自立語は新しい文節を始める。
- **学習**: 確定した（読み, 表層）と文節の組を、頻度と最終使用時刻つきで保存する（JSON、`~/Library/Application Support/ReMozc/`）。次回からラティスのコストと候補順の両方に反映する。
- **精度の評価**: 精度は「Mozc 同等以上」を目標にする。フル辞書を取り込んだ後、読みと期待表層の評価セットで正解率を測る回帰テスト（`ime-core/tests/quality.rs`）を作り、Mozc の結果と比べながら改善する。

## 5. UI（ime-ui, フェーズ 2）

- GPUI のウィンドウを NSPanel（`NSWindowStyleMaskNonactivatingPanel`）として作り、フォーカスを奪わずに最前面に表示する。
- 背景は NSVisualEffectView（material: popover/menu）による透過（すりガラス）。角丸 10pt、0.5pt のヘアラインボーダー、SF Pro（システムフォント）。
- `NSApp.effectiveAppearance` を監視し、ライトとダークに追従する。選択ハイライトは accent color を使い、アニメーションで移動させる。ProMotion では 120Hz。

## 6. OS 統合（ime-bridge, フェーズ 3）

```
キー入力 ─▶ ime-bridge（IMKInputController.handleEvent:client:）
              │ NSEvent → ime_session::Key
              ▼
           ime-session（状態機械。ime-core の Engine で変換）
              │ Response { handled, commit, preedit, candidates, mode }
              ├─▶ client.insertText / setMarkedText（下線つきの未確定文字列）
              └─▶ ime-protocol（UDS）─▶ ReMozcCandidates.app（ime-ui）─▶ GPUI パネル
```

- **ime-session**（lib、macOS に依存しない）: 入力の状態機械。状態は「空」「入力中（ローマ字→かな）」「変換中（文節・注目文節・候補の選択）」。
  変換は `Converter` トレイト越しに呼ぶので、テストでは辞書なしの偽物を使える。1 キーごとに `Response` を返し、bridge はそれを画面に写すだけにする。
- **ime-protocol**（lib）: bridge → UI は表示したい状態をまるごと送る（候補・選択位置・注目文節の画面上の矩形）。差分を送らないので、UI が途中で落ちて再起動しても次のキーで元に戻る。
  UI → bridge は候補のクリックだけ。フレームは長さ（u32 LE）＋JSON。
- **ime-bridge**（bin、objc2）: `IMKInputController` を `define_class!` でサブクラス化し、`initWithServer:delegate:client:` で状態を初期化、`handleEvent:client:` でキーを受ける。
  クライアント（`IMKTextInput`）の `insertText:replacementRange:`・`setMarkedText:selectionRange:replacementRange:`・`attributesForCharacterIndex:lineHeightRectangle:` は `msg_send!` で呼ぶ（objc2-input-method-kit にバインディングがない）。
  IMK の候補ウィンドウ（`IMKCandidates`）は使わない。
- **UI ヘルパー**（ime-ui の bin `remozc-candidates`）: ソケットを読むスレッドから `futures::channel::mpsc` で GPUI のメインスレッドへ渡し、パネルの中身・大きさ・位置を更新する。
  gpui 0.3 にはウィンドウを動かす API がないので、`HasWindowHandle` で NSView を取り、その NSWindow の `setFrameOrigin:` を呼ぶ（AppKit は左下原点なので y を反転する）。
- **バンドル**: `ReMozc.app/Contents/MacOS/ime-bridge`、`Contents/Helpers/ReMozcCandidates.app`、`Contents/Resources/remozc.dic`。Info.plist に
  `InputMethodConnectionName`・`InputMethodServerControllerClass`・`ComponentInputModeDict`（`tsInputModeListKey`）・`LSBackgroundOnly`・`TISIntendedLanguage`。
  バンドル ID には `.inputmethod.` を含める。ad-hoc 署名して `~/Library/Input Methods/` に置き、システム設定の「入力ソース」で追加する。

### フェーズ 3 に入る前の検証（2026-12-11、試作はリポジトリに入れていない）

| 確かめたこと | 結果 |
|---|---|
| GPUI のパネルを表示中に動かす（NSWindow `setFrameOrigin:`） | 動く。6 回動かし、GPUI 側の `window.bounds()` も指定どおりの位置になった |
| 別スレッド → GPUI メインスレッドへのメッセージ（`futures` の mpsc） | 20 通で平均 82µs、最悪 116µs |
| objc2 で `IMKInputController` のサブクラスを定義し、`.app` にして起動 | ビルド・ad-hoc 署名・起動とも成功し、`IMKServer` が作れた（接続名とバンドル ID も Info.plist から読めた） |
| 実際のアプリでのキー入力（TextEdit、`~/Library/Input Methods/` に入れて入力ソースに追加） | 動く。`handleEvent:client:` にキーが届き、`setMarkedText:` で未確定文字列、Return の `insertText:` で確定できた。確定後は次の未確定文字列の位置が確定した分だけ右へ動いた |
| 未確定文字列の位置（`attributesForCharacterIndex:lineHeightRectangle:`） | 取れる。AppKit の座標（左下原点・全画面共通）で返る。メインの画面の上に置いた外部ディスプレイでは y=1222（メインの高さ 1169 より上）だった |

試作で分かった注意点:
- objc2 0.6 では、ivar を持つクラスは `#[unsafe(method_id(initWithServer:delegate:client:))]` で init を上書きし、そこで `set_ivars` する（IMK がコントローラを作るため）。
- `IMKServer` を作る前に `Controller::class()` を呼んでクラスを登録しておく。
- `define_class!` の中で `Retained` を返すメソッドは `method_id` を使う（`method` では Encode エラーになる）。
- 矩形を GPUI の座標（メインの画面の左上原点、y は下向き）に直すときは `y_gpui = メインの画面の高さ − (rect.y + rect.height)`。外部ディスプレイ上では負になる。
- アプリのウィンドウを切り替えると、IMK は別のコントローラを作る。未確定のまま残さないよう `commitComposition:` で確定させる（試作では入力途中の文字が消えた）。
- TIS への登録は `TISRegisterInputSource`（Carbon）で、ログアウトせずに入力ソースの一覧に出せる。有効化はユーザーがシステム設定で行う。

## 7. フェーズ 1 の結果と、精度を上げるための次の手

### 計測結果（614 件の変換ケース、判定は Mozc の quality_regression_util と同じ規則）

| 時点 | ReMozc | Mozc OSS（記録値） | 片方だけ通る（ReMozc / Mozc） |
|---|---|---|---|
| フェーズ 1 完了時 | 70.4% | 76.2% | 19 / 55 |
| 未知語・数字を Mozc に合わせた後 | 72.1% | 76.2% | 21 / 46 |
| Mozc の追加辞書・コロケーション書き換え | 74.6% | 76.2% | 22 / 32 |
| boundary.def の文頭・文末ペナルティ | 76.4% | 76.2% | 19 / 18 |
| 数字候補の位置・「10万」形式、助詞省略ボーナス | 78.3% | 76.2% | 18 / 5 |
| reading_correction.tsv | **78.5%** | 76.2% | 18 / 4 |

Mozc に合わせて取り込んだもの:
- `aux_dictionary.tsv`、`dictionary_manual/*.tsv`、`dictionary_filter.tsv`、`reading_correction.tsv`（誤読み語、コスト +2302）を
  Mozc のビルドと同じ規則で辞書に統合（`ime-dictc build`、`--no-extras` で無効化）
- `collocation.txt` と CollocationRewriter（上位 12 候補、コスト差 3453 以内）
- `rules/boundary.def`: 変換範囲の先頭ノードに PREFIX（lid）、末尾ノードに SUFFIX（rid）のペナルティ（`ApplyPrefixSuffixPenalty`）
- 助詞省略ボーナス: 内容語の名詞・代名詞 → 活用する内容語の接続コストを -1000（0 未満にしない。Viterbi と N-best の両方）
- NumberRewriter の挿入位置: 数字の別表記は、同じ表記で最も上位の候補の直後に入れる。1 万以上は「10万」形式も出す

残りの Mozc だけが通るケース（4 件）: 単漢字辞書（`single_kanji.tsv`）由来の「桾」、低頻度語「稲㧡」の順位、
「機関設計」「三十に重なる」の文節内の選択。

Mozc OSS の値は、現行の Mozc を実際にビルドして同じケースを回した結果（468 / 614）で、evaluation.tsv の記録とも一致する
（Mozc の CI が `evaluation_diff_test` で、evaluation.tsv と現行 Mozc の出力の一致を確認している）。

### 現行 Mozc OSS との速度・負荷の比較（`scripts/bench_vs_mozc.sh`）

同じ 614 件の変換ケースを 20 回（12,280 回の変換）。Apple Silicon、Mozc は `-c opt` でビルドした `quality_regression_main`。

| | Mozc OSS | ReMozc |
|---|---|---|
| 経過時間 | 3.2〜3.5 秒（1 回あたり約 260 µs） | 0.3 秒（約 25 µs） |
| CPU 時間 | 3.2 秒 | 0.29 秒 |
| 実行命令数 | 670 億 | 55 億 |
| 最大常駐メモリ | 36 MB | 30〜31 MB |
| データファイル | 18.9 MB | 23.1 MB（22.0 MiB） |

辞書の圧縮の経過（同じベンチ）:

| 時点 | 辞書 | 最大常駐メモリ | 実行命令数 |
|---|---|---|---|
| 圧縮前（形式 v1） | 53 MB | 55 MB | 461 億 |
| 連接表を圧縮 | 42.2 MiB | 48 MB | 504 億（境界チェックを外す前は 638 億） |
| KEYS / ENTR / STRS を圧縮 | 29.5 MiB | 38 MB | 506 億 |
| STRS を UTF-16、SEGB をクラス化（形式 v3） | 26.0 MiB | 36 MB | 530 億 |
| （高速化、行キャッシュを外す） | 26.0 MiB | 35 MB | 54 億 |
| 表層の送り仮名を読みと共有 | 24.3 MiB | 33.5 MB | 54 億 |
| STRS を頻度順の 1〜2 バイト符号に | 23.2 MiB | 32.5 MB | 54 億 |
| ENTR をビット詰め（8 → 7 バイト、形式 v4） | 22.0 MiB | 31.4 MB | 55 億 |

最大常駐メモリの大半は mmap した辞書のページ（読み出し専用で、OS が必要に応じて捨てられる）。
評価セットを 1 回通したときのプロセス専用メモリ（`peak memory footprint`）は ReMozc 3.1 MB、Mozc 7.6 MB。

- 高速化（Gemini 4 Neon High に目標だけを渡して最適化させ、指揮役が不具合を直したもの）で、
  経過時間は 2.1 秒から 0.24 秒、実行命令数は 530 億から 47 億になった。主な中身は、
  変換ごとの作業領域をスレッドごとに使い回す、連接表の行をスレッドごとに展開してキャッシュする、
  かな 1〜2 文字の FST 早引き表、表層文字列の復号のキャッシュ、N-best 探索の作り直し。
- 最初の版は連接表の行をスレッドごとに展開してキャッシュしていた（47 億命令）が、上限がなく、
  ベンチで約 7 MB、使い続けると全 2,672 行で約 14 MB まで増える。圧縮した表を直接引くようにして
  キャッシュを外した（54 億命令、0.24 秒 → 0.28 秒）。上限つきのキャッシュも試したが、
  上限 512 行で 65 億、256 行で 97 億命令と、行の展開し直しが高くつくので採らなかった。
- 高速化の前後で、評価セットの結果は完全に同じ。評価セット以外も含む 36,000 件の入力でも、
  違いは同じコストの候補どうしの並び順と、候補数の上限での同点の選び方だけ（1 位が変わった入力は 0 件）。
- 形式 v4 への変更の前後でも、36,000 件の入力の変換結果はバイト単位で同じ。
- 上の値は辞書形式 v4、精度 78.5% の時点のもの。以前の表（1.56 秒、380 億命令）は、
  スクリプトが `CARGO_TARGET_DIR` を見ずに古いバイナリを測っていた可能性がある（修正済み）。
- 速度と CPU 負荷は約 10 倍よい。ただし Mozc は絵文字・記号・予測など、ReMozc にまだ無い処理もしているので、機能が揃うと差は縮む可能性がある。
- データファイルはまだ Mozc が小さい（Mozc は読みと表層を LOUDS トライで圧縮している）。
  残りの大きいセクションは ENTR 8.1 MiB、KEYS 7.7 MiB、STRS 3.3 MiB、CONN 2.8 MiB。
  KEYS をさらに縮めるには、FST を LOUDS トライなどに置き換える必要がある。
- 圧縮で命令数は増える（連接表のビット演算、文字列の復号、レコードのビット取り出し）。v4 の変更では約 2%。

負荷: 入力が短いと並列化の利得はなく、CPU 時間だけが増えていた（既定の 15 スレッドで 1 スレッドの約 4.7 倍）。
エンジン専用の小さなスレッドプール（既定 4）を持ち、24 文字以上の入力だけを並列化するようにした。
評価セット全体の CPU 時間は 0.57 秒から 0.08 秒になった。

計測方法: Mozc の回帰テストセット `src/data/dictionary_oss/evaluation.tsv` を `cargo run --release -p ime-core --example evaluate` で回す。
このファイルの各行には「Mozc OSS がそのケースに通るか」（OK / FAILED）が記録されているので、同じケースで Mozc と直接比べられる。
ただし、Mozc の不具合修正に合わせて足されてきたテストなので、Mozc に有利な偏りがある。

Mozc に追いつく・超えるための候補（効果が大きそうな順）:
1. 単漢字辞書（`data/single_kanji/`）と、低頻度語を深い順位まで出す候補の並べ方
2. Mozc の Resegment（数字＋助数詞、姓＋名の分割）と、名詞,一般の「一階」型の数字書き換え（counter_suffix）
3. 文節単位の学習（Mozc の user_segment_history 相当）。品詞グループ（`user_segment_history_pos_group.def`）を使う
4. 誤り分析のための差分レポート（`--verbose` で Mozc だけが通るケースを列挙）を回し、コストの補正規則を足していく
5. SudachiDict などでの新語補強（ライセンスを確認したうえで、Mozc 形式の TSV に変換して `--dict` で追加する）
