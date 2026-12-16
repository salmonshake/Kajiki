# Kajiki 設計方針（旧名 ReMozc）

macOS (Apple Silicon) 向け日本語 IME。Mozc の OSS 辞書データを使い、変換エンジン・UI・OS 統合は Rust で新しく設計する。
LLM／AI 推論は使わない。

## 1. 全体アーキテクチャ（1 プロセス）

```
┌──────────────── Kajiki.app（~/Library/Input Methods/） ────────────────┐
│  ime-bridge（実行ファイル, objc2）                                      │
│   ├ NSApplication + IMKServer + IMKInputController サブクラス           │
│   ├ キー → ime-session（状態機械）→ ime-core Engine（mmap した辞書）     │
│   └ 候補・予測・入力モード HUD は同じプロセスの NSPanel に AppKit で描く  │
└─────────────────────────────────────────────────────────────────────────┘
```

- **変換エンジンは同じプロセスに置く**: キー入力ごとの変換は数 ms 以内に返す必要がある。IPC を挟まず、mmap した辞書を直接引く。
  エンジンの API は `Send + Sync` にしておく。こうすれば、将来 Mozc の mozc_server のような別プロセスに分けたくなっても移せる。
- **候補ウィンドウも同じプロセスで AppKit で描く**（2026-12-11 に GPUI から切り替え）: 当初は GPUI で描き、GPUI と IMK がそれぞれ
  NSApplication のループを握るため UI を別プロセス（ヘルパー＋Unix ソケット）にしていた。GPUI の Metal 描画は、描画中に約 97 MB
  （待機中でも 19〜25 MB）を使い、プロセスと通信も 1 つずつ増える。小さなパネルには AppKit の文字描画とシステムの部品で足りるので、
  IME 本体の中で NSPanel に描く形に変えた。IME のプロセス全体で約 14 MB になった。

## 2. クレート構成

| クレート | 種別 | 役割 | フェーズ |
|---|---|---|---|
| `crates/ime-dict` | lib | バイナリ辞書の形式定義・Mozc ソースのパース・ビルダ・mmap リーダ | 1 |
| `crates/ime-dictc` | bin | 辞書コンパイラ CLI（Mozc の `data/dictionary_oss` → `kajiki.dic`） | 1 |
| `crates/ime-core` | lib | ローマ字→かな、ラティス、Viterbi＋N-best、文節化、リライタ、学習、Engine | 1 |
| `crates/ime-session` | lib | 入力の状態機械（入力中・変換中・文節・候補選択）。macOS 非依存 | 3 |
| `crates/ime-bridge` | bin | objc2 による IMKServer / IMKInputController と、候補・予測・HUD の NSPanel（`ui/`） | 3 |
| `scripts/bundle.sh` | script | `.app` バンドル生成・ad-hoc 署名（インストールは別手順） | 3 |

## 3. バイナリ辞書 `kajiki.dic`（ime-dict）

1 ファイルを mmap し、セクションごとにゼロコピーで読む。数値はすべてリトルエンディアン。

```
Header:  magic "RMZCDIC\0" (8) | version u32 (=5) | section_count u32
Section table: section_count × { tag [u8;4] | offset u64 | len u64 }   （各セクションは 8 バイト境界に揃える）
Sections:
  "KEYS" 2 段の MARISA 風 Patricia LOUDS トライ（keys.rs）。読みを順序を保つ 1〜2 バイトの符号
         （ひらがな・ー・よく使う ASCII は 1 バイト）にし、枝分かれのない部分の文字列は
         逆向きの 2 段目のトライにしまう。終端ノードの順位がそのまま key_id になる（値を別に持たない）
  "POSP" count u32 | (lid u16, rid u16)[count]   エントリでの出現の多い順（Mozc 辞書で 11,286 組）
  "ENTR" key_id 順のエントリ群をハフマン符号のビット列にしたもの。群の先頭位置は Elias-Fano で引く。
         API には 32 bit の tail（文字列番号 20 | 読みの先頭から借りる文字数 3 | 末尾から借りる文字数 4 |
         先頭・末尾がカタカナか 各 1 | 種類 2 | 群の末尾 1）を組み立てて渡す
  "STRS" 表層の文字列プール（strings.rs）。2 回以上使う MULTI（頻度で 2 段に分けて辞書順）と、
         1 回だけの ONCE（key_id 順）に分け、32 件ずつ前の文字列との共通部分を省く。
         文字はカノニカル・ハフマン符号（11 bit の早引き表つき）。読みの先頭・末尾と同じ部分は持たない
  "CONN" 連接表（connection.rs）: 行ごとの最頻値 + 例外セル。似た列を 64 列ずつに並べ替えて
         ビットマップの 0 ワードを増やし、例外値は 64 列ごとに 4〜13 bit で詰める（全セルが同じ差なら値を持たない）
  "SEGB" 文節境界: rid / lid ごとのクラス番号 + クラス × クラスのビット（Mozc で 40 × 31 クラス）
  "BDRY" boundary.def の PREFIX / SUFFIX ペナルティ（品詞 ID ごとの u16）
  "COLL" fst::Set   コロケーション
  "POSC" count u32 | u8[count]       品詞 ID → PosClass（id.def から導出）
  "POSN" 品詞名（16 件ずつ前との共通部分を省く）
  "LEXB" 内容語の語幹 2-gram（任意。下の 7b）
  "SYMB" 絵文字・記号・顔文字（任意。Mozc の emoji_data.tsv / symbol.tsv / emoticon.tsv から。読みの二分探索表。約 16,000 件・0.3 MiB）
  "TYPO" ローマ字の打鍵言語モデル（任意。Mozc の typing/qwerty.tsv、1〜3 文字の並びのコスト 6,417 件、約 38 KiB）
  "ZQRY" 確定直後の予測（任意。Mozc の zero_query.def 220 件と zero_query_number.def 501 件。(種類, キー) の二分探索表）
```

- 読みの検索: トライを 1 文字ずつたどり、入力の各接頭辞で終端に達したところを列挙する（common prefix search）。かな 1 文字目は早引き表、2 文字目はキャッシュで引く。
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

- **コスト**: `word_cost + connection(prev.rid, lid)` の総和が最小の経路を選ぶ。学習履歴はラティスのコストに入れない（下の「学習」）。
- **N-best**: 前向き Viterbi で各ノードから BOS までの最小コストを求め、EOS 側からの A*（優先度付きキュー）で上位 k 経路を厳密な順序で列挙する。
- **文節**: 付属語（助詞・助動詞・非自立・接尾）は直前の文節に付き、接頭詞は直後に付く。それ以外の自立語は新しい文節を始める。
- **学習**: 確定した（読み, 表層）と文節の組を、頻度と最終使用時刻つきで保存する（JSON、`~/Library/Application Support/Kajiki/`）。次回から、同じ読みの文・文節の候補順に反映する（学習した候補を先頭へ）。
  ラティスの単語コストには入れない。以前は学習した語に -1000〜-4000 を足していたが、「し」「来（き）」「語（ご）」のような短い語まで強くなり、
  別の文の区切りを壊した（「勉強しました」を確定すると「せつぞくしとか → 接続しとか」）。Tatoeba 3,000 文を確定した想定で、長文 51/60 → 0/60。
  同音語の中だけで先頭にする形、品詞が同じ同音語に限る形、文節の内容語を一致させて広げる形も試したが、どれも学習していない文の精度を下げた
  （「暑い/厚い」「取る/撮る」のように文脈で決まる語が、最後に使った字に引っぱられる）。今の形は、3,000 文を確定した後も長文 45〜49/60・日常文 87/100 を保ち、
  確定した文をもう一度打つと 483/500 を再現する（学習なし 385/500）。
- **精度の評価**: 精度は「Mozc 同等以上」を目標にする。フル辞書を取り込んだ後、読みと期待表層の評価セットで正解率を測る回帰テスト（`ime-core/tests/quality.rs`）を作り、Mozc の結果と比べながら改善する。

## 5. UI（ime-bridge の `ui/`）

- 寸法と文言は、最初に作ったデザイン案（GPUI 時代のモックアップ）から引き継いでいる。案のファイルは 0.2.0 で整理した（git の履歴に残っている）。
- `ui/layout.rs`（純粋なロジック、テストあり）: 9 件ずつのページ、文言（日本語/英語）、パネルの大きさ、置く場所、クリックした行。
  画面の座標は AppKit のまま（左下原点）。クライアントのカーソル矩形も NSScreen も NSWindow も同じ座標なので変換しない。
  カーソルの下に置き、入りきらなければ上に出す。左右は画面の端から 8pt 内側に収める。カーソルがある画面（無ければ一番近い画面）を使う。
- `ui/panel.rs`: 枠なし・フォーカスを奪わない NSPanel（`NSPopUpMenuWindowLevel`、全スペース・フルスクリーンでも出る）。
  背景は NSVisualEffectView（popover、角丸 10pt）、中身は上下反転した NSView に NSAttributedString で描く。色はシステムカラー
  （選択行は `selectedContentBackgroundColor`）なので、ライト/ダークとアクセントカラーは OS に従う（変わったら描き直す）。長い候補は末尾を「…」で省く。
  描くのは `drawRect:` ではなく `updateLayer`: CPU でビットマップ 1 枚（ウィンドウの色空間）に描き、層の `contents` に渡す（§14）。
- 入力モードの HUD は 1 秒で消す（`performSelector:withObject:afterDelay:`）。
- メモリ（2026-12-11 計測）: IME のプロセス全体で約 21〜22 MB。うち約 9.4 MB は AppKit と InputMethodKit そのもの（辞書なしで起動しても同じ）、
  使用中のヒープが約 7.7 MB、残り約 6 MB はメモリ割り当て（xzone malloc）が手元に残す分と AppKit・CoreText の文字描画のキャッシュ。
  パネルを 90 回出し入れしても 20〜26 MB で頭打ちになる。`malloc_zone_pressure_relief` は 0 KB しか返さず、文字属性の使い回しも効果がなかった（どちらも採らなかった）。
  変換エンジンは 200 語の打鍵をまねても 6.8 MB（ほぼ断片化なし）。パネルを最初に出した直後だけ一時的に約 92 MB になり 1〜2 秒で戻る（すりガラスを外しても同じ。macOS 側の GPU の初期化とみている）。
  → 実機で打つと何十秒も続き繰り返していた。原因は描画の GPU 化で、CPU で描くようにした（§14）。
- `ime-bridge --demo-panel` で、候補・予測・HUD を 2 秒ずつ画面に出して確かめられる。

## 6. OS 統合（ime-bridge, フェーズ 3）

```
キー入力 ─▶ ime-bridge（IMKInputController.handleEvent:client:）
              │ NSEvent → ime_session::Key
              ▼
           ime-session（状態機械。ime-core の Engine で変換）
              │ Response { handled, commit, preedit, candidates, mode }
              ├─▶ client.insertText / setMarkedText（下線つきの未確定文字列）
              └─▶ ui::Panel（同じプロセスの NSPanel）
```

- **ime-session**（lib、macOS に依存しない）: 入力の状態機械。状態は「空」「入力中（ローマ字→かな）」「変換中（文節・注目文節・候補の選択）」。
  変換は `Converter` トレイト越しに呼ぶので、テストでは辞書なしの偽物を使える。1 キーごとに `Response` を返し、bridge はそれを画面に写すだけにする。
- **ime-bridge**（bin、objc2）: `IMKInputController` を `define_class!` でサブクラス化し、`initWithServer:delegate:client:` で状態を初期化、`handleEvent:client:` でキーを受ける。
  クライアント（`IMKTextInput`）の `insertText:replacementRange:`・`setMarkedText:selectionRange:replacementRange:`・`attributesForCharacterIndex:lineHeightRectangle:` は `msg_send!` で呼ぶ（objc2-input-method-kit にバインディングがない）。
  IMK の候補ウィンドウ（`IMKCandidates`）は使わない。
- **バンドル**: `Kajiki.app/Contents/MacOS/ime-bridge`、`Contents/Resources/kajiki.dic`（と表示名の `*.lproj/InfoPlist.strings`）。Info.plist に
  `InputMethodConnectionName`・`InputMethodServerControllerClass`・`ComponentInputModeDict`（`tsInputModeListKey`）・`LSBackgroundOnly`・`TISIntendedLanguage`。
  バンドル ID には `.inputmethod.` を含める。ad-hoc 署名して `~/Library/Input Methods/` に置き、システム設定の「入力ソース」で追加する。

### インストールでつまずいた点（2026-12-11、実機）

- **入力ソースの一覧に出ない（1）**: ビルド用フォルダの `Kajiki.app`（同じバンドル ID）が LaunchServices に登録されていると、
  `~/Library/Input Methods` のほうが一覧に出ない。`install.sh` は、ビルド用のコピーの登録を外し（`lsregister -u`）、
  インストール先を登録する（`lsregister -f`）。
- **入力ソースの一覧に出ない（2）**: システム設定の「キーボード」画面は、入れた入力ソースの一覧を
  `$(getconf DARWIN_USER_CACHE_DIR)com.apple.Keyboard-Settings.extension/com.apple.IntlDataCache.le.kbdx` に持ち、新しく入れたものに気づかない。
  `install.sh` はこのキャッシュを消す。システム設定は開き直す。
- **有効化はユーザーが行う**: 有効なサードパーティ入力ソースの一覧（`com.apple.inputsources` の `AppleEnabledThirdPartyInputSources`）は
  `com.apple.macl` で保護され、`defaults` でも `TISEnableInputSource` でも変えられない（後者はエラーを返さずに無視される）。
- **中身を消すと外せなくなる**: 有効にしたまま `.app` を消すと、システム設定で灰色になり「−」で外せない。
  一度戻して外してから消す（`install.sh --remove` の前に、システム設定から外しておく）。
- **候補ウィンドウを出す画面**（GPUI 版のとき）: GPUI の `PlatformDisplay::bounds` は画面ごとの原点 0 から測った値なので、カーソルがどの画面にあるか判別できない。
  画面の範囲は NSScreen から全画面共通の座標で取る（上下に並べたモニターで、上の画面の下端の候補が下の画面に出ていた）。
- 候補ウィンドウは最初の Space で開く（Mozc は 2 回目。実際に使って 1 回目で開くほうにした）。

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

## 7a. Tatoeba の統計による補正（2026-12-12）

普段使いの長めの文では Kajiki と Mozc の出力が完全に同じで、外れ（雨が古そう、機能友達、お昼ゴハン、温かい格好）は Mozc OSS の辞書と連接コストの限界だった。
Gemini 4 Neon High がユーザーと方針を決めて、次を作った（指揮役が検証して取り込み）。

- **辞書を作るときのコストの補正**: Tatoeba の日本語の例文（CC-BY 2.0 FR、振り仮名つき約 17.6 万文）に強制アラインメントをかけ、
  外れを直す向きに語のコスト（3,249 語）と連接コスト（1,259 組）を学習した（`train_costs`）。`ime-dictc build --cost-deltas --conn-deltas`。
- **内容語の組み合わせ（LEXB）**: 学習文から内容語の語幹の 2-gram を平滑化 PMI で 39,000 組取り出し（`extract_lex_bigrams`）、
  辞書の任意セクション LEXB（6 バイトのオープンアドレス表、約 384 KiB）に入れた。変換の N-best と文節候補の並べ替えに使う。LEXB の無い辞書は従来どおり。
- **評価**: 学習に使わない日常文 100 本（`data/eval/everyday_modern.tsv`）と、Tatoeba の取り分けたテスト 500 文。

| | Mozc OSS | 補正前 | 補正後 |
|---|---:|---:|---:|
| 日常文 100 本 | 75% | 75% | 85% |
| 指揮役の長い文 20 本（Neon は未見） | 14 | 14 | 18 |
| Mozc の評価セット 614 件 | 468 | 482 | 489（改善 24・悪化 17） |
| Tatoeba テスト 500 文（Neon の計測） | 66.2% | 66.4% | 73.0% |

悪化した例: そういう → そう言う（3 件）、勇気が入ります、時間に負われている、見に覚えのない。学習元（田中コーパス由来）の漢字の多い書き方の影響とみている。
速度は 0.43 → 0.46 秒、命令数 +11.5%、辞書 +0.38 MiB。LEXB の表は HashMap の順で作っていて辞書が毎回変わっていたので、BTreeMap にして再現できるようにした。

## 7b. Wikipedia による内容語の組み合わせと、文脈込みの探索（2026-12-12）

7a のあとも、長文の外れは「前後の語から決まる同音異義語」（乗り継ぎの便/瓶、海面/界面、延長戦/延長線）だった。
Tatoeba では組み合わせの量が足りず、LEXB を N-best の並べ替えにしか使っていなかったので、正解が上位に無いと救えなかった。
Gemini 4 Neon High が設計し、DeepSeek（dsh-worker）が実装し、指揮役が学習・評価した。

- **Wikipedia の本文に読みを付ける**（`prepare_wikipedia`、`ime_core::reading`）: CirrusSearch の本文ダンプ（全 15 シャード）から、
  括弧を除き、英数字・記号を含まずひらがなで終わる文を取り出す。Kajiki の辞書を表記から逆引きしたラティスで読みを決め、
  前向き・後ろ向きの Viterbi で「別の読みになる最安経路との差」を求めて、あいまいな文や人名を含む文を落とす。
  5,667 万文 → 学習 742 万文・dev 2,000 文（記事単位で分離、評価セットは除外）。2 コア強で 13 分（bzip2 の展開が律速）。
- **文脈込みの 2 パス探索**（`lex_search`、`ViterbiScratch::compute_backward_pruned`）: 1 パス目の前向きと枝刈り付き後ろ向きで、
  最良の完全経路から +3200 以内のノードだけ残す（同品詞の同音語も 12 件まで展開する。1 パス目では畳み込まれて見えなかった）。
  2 パス目は「直前の内容語の語幹」（副詞の前の 1 語も）を状態に持つ Viterbi で、内容語の遷移ごとに LEXB を足す（位置ごと 24 状態まで）。
  N-best は後ろ向き A*。文節候補も左右の内容語の文脈で並べるので、文全体の選択が文節の組み立てで上書きされない。
  LEXB の無い辞書では従来と同じ結果。（以前あった「学習した語を文脈で減点しない」保護は、学習がラティスに入らなくなったので外した。）
- **学習**: 語・連接の補正は Tatoeba だけで学習する（Wikipedia で学習すると 返信 +300 / 変身 -164 のように分野の偏りが単語の好みに入り、
  「返信します → 変身します」が出た）。LEXB は Tatoeba（重み 8）＋Wikipedia の PMI で 62.9 万組（pmi-scale 450、max-bonus 2400）。
  「名詞＋する」の組（約 8,700 組）は、Wikipedia に多い名詞を押すだけなので外した（`--skip-suru`）。
  誤変換から LEXB を学ぶ識別学習（`train_lex_bigrams`、Averaged PA-I）も作ったが、珍しい組に極端な重みが付いて dev で PMI を下回ったので採用していない。
  PMI を強くしすぎる（pmi-scale 600 以上）と「犯人 → 半人」「返します → 変えします」が出る。

| | 7a（Tatoeba） | 7b |
|---|---:|---:|
| 長文 60 本（`data/eval/long_sentences.tsv`） | 47 | 51 |
| 日常文 100 本 | 85 | 91 |
| Tatoeba テスト 500 文 | 73.0% | 74.0% |
| Mozc の評価セット 614 件 | 489 | 499 |
| Wikipedia dev 2000 文 | 49.1% | 56.5% |
| Mozc 評価セットの変換 p50 | 33 µs | 36 µs |
| 長文 1 打鍵の最大（入力中の予測を含む） | 2.5 ms | 2.6 ms |
| 辞書 | 9.84 MiB | 15.5 MiB |

長文の残りの外れは 乗り継ぎの便 → 瓶 の 1 件で、ほかは表記の好み（程/ほど、あと/後、とき/時、わかる/分かる など）。
`lex_bigrams.tsv` と、それを組み込んだ辞書は CC BY-SA 4.0（`data/tuning/ATTRIBUTION.md`）。

## 7. フェーズ 1 の結果と、精度を上げるための次の手

### 計測結果（614 件の変換ケース、判定は Mozc の quality_regression_util と同じ規則）

| 時点 | Kajiki | Mozc OSS（記録値） | 片方だけ通る（Kajiki / Mozc） |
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

| | Mozc OSS | Kajiki（形式 v5＋補正） |
|---|---|---|
| 経過時間 | 3.2 秒（1 回あたり約 258 µs） | 0.46 秒（約 37 µs） |
| CPU 時間 | 3.2 秒 | 0.45 秒 |
| 実行命令数 | 671 億 | 73.0 億 |
| 最大常駐メモリ | 36 MB | 19 MB |
| プロセス専用メモリ（20 回分） | 10.5 MB | 4.8 MB |
| データファイル | 18.9 MB（18.0 MiB） | 10.3 MB（9.84 MiB、補正表込み） |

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
| KEYS を LOUDS トライ、ENTR・STRS をハフマン符号、CONN を列の並べ替え（形式 v5） | 9.46 MiB | 18 MB | 65.5 億 |
| Tatoeba の統計による補正（語・連接のコスト、内容語の組み合わせ LEXB） | 9.84 MiB | 19 MB | 73.0 億 |

最大常駐メモリの大半は mmap した辞書のページ（読み出し専用で、OS が必要に応じて捨てられる）。
評価セットを 1 回通したときのプロセス専用メモリ（`peak memory footprint`）は Kajiki 3.1 MB（形式 v4 の時点）、Mozc 7.6 MB。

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
- 形式 v4・v5 への変更の前後でも、36,000 件の入力の変換結果はバイト単位で同じ。
- 形式 v5 は Gemini 4 Neon High に「変換結果を変えずに辞書を小さく」という目標だけを渡して作らせたもの（78 分）。
  辞書は 22.0 → 9.46 MiB（KEYS 7.68 → 1.91、ENTR 8.13 → 4.19、STRS 3.26 → 1.68、CONN 2.76 → 1.58 MiB）、
  最大常駐メモリは 30 → 18 MB になった。代わりに文字列とエントリの復号が増え、実行命令数は 54.6 億 → 65.5 億（+20%）、
  経過時間は 0.29 → 0.43 秒になった。1 回の変換は約 34 µs で目標の数 ms より十分小さいので、サイズを優先して採った。
- 上の値は辞書形式 v5、精度 78.5% の時点のもの。以前の表（1.56 秒、380 億命令）は、
  スクリプトが `CARGO_TARGET_DIR` を見ずに古いバイナリを測っていた可能性がある（修正済み）。
- 速度と CPU 負荷は約 7.5 倍よく、データファイルも Mozc の約半分になった。ただし Mozc は絵文字・記号・予測など、
  Kajiki にまだ無い処理もしているので、機能が揃うと差は縮む可能性がある。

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

## 9. 設定（settings.json）とユーザー辞書

- 設定は `~/Library/Application Support/Kajiki/settings.json`。書くのは同梱の設定アプリ（`settings-app/`、SwiftUI）だけで、IME は読むだけ。
  保存のたびに分散通知 `io.github.salmonshake.inputmethod.Kajiki.SettingsChanged` が来て、IME は読み直す（入力ソースが有効になったときもファイルの変化を確かめる）。
  キー入力のたびには世代番号を 1 回比べるだけ。キーと既定値は `ime_core::settings::Settings`。ファイルが無ければ既定値＝従来の挙動。
- 学習のリセットは、設定アプリが `reset_history_seq` を増やし、IME が履歴を消して保存する（履歴は IME のメモリにあり、外から消すと上書きし戻されるため）。
  履歴ファイルにも適用済みの番号を残すので、IME が止まっているあいだのリセットも次の起動で 1 回だけ効く。
- 絵文字・記号・顔文字は文節の候補の後ろに足す（コスト 45,000〜。1 位と区切りは変えない）。辞書の SYMB セクションから引く。
- 候補のグリッド表示は 1 ページ 4 列 × 9 行。表示中は矢印キーで上下左右、Esc で閉じると左右キーは文節の移動に戻る。
- 入力モード: ひらがな・カタカナ・全角英字・半角カナ・英字。macOS の決まり（Mozc / Google 日本語入力と同じ形）で、モードごとに入力ソースを分ける。
  Info.plist の tsInputModeListKey のキーは Apple の標準のモード名（com.apple.inputmethod.Japanese / .Roman / .Japanese.Katakana など）で、
  IMK はそれを setValue:forTag:client: で渡してくる。fn（🌐）と ⌃⇧J / K / : / L / ; は macOS が入力ソースの切り替えとして処理する。
  英数・かなキーでのモード変更は selectInputMode: で入力ソースにも伝える。
  Info.plist は Mozc の src/mac/Info.plist にそろえる（モードごとのアイコン、最上位に TISInputSourceID を置かない、LSUIElement）。
  - 自前のモード名で登録したら、英字モードだけ追加した状態で Kajiki がグレーになり、日本語モードを追加できなくなった。
  - 入力ソースの ID を別のモード名に使い回すと、macOS が古い対応を覚えていて、そのモードを追加できない（第 1 段の ID `….Japanese` がそうだった）。
    ひらがなモードの ID は Mozc と同じ `….base` にした。ID を変えたら、有効な入力ソースの設定（com.apple.HIToolbox）に残った古い項目を消し、ログインし直す。
  - アイコンを全モードで 1 枚にしたら、入力ソースの一覧で空白（透明）に表示された。
- ユーザー辞書は `user_dictionary.json`（書くのは設定アプリ）。読みが一致する区間にコスト 500 で入れる。品詞は名詞・人名・地名・固有名詞・短縮よみ。
  短縮よみは入力全体と一致するときだけ使う（文中で区切りを作らない）。予測にも出す。空のときは変換に一切の負担をかけない。
  ログには件数とエラーの種類だけを書き、読み・単語は書かない。
- ローマ字の打ち間違い補正（`ime_core::typo`）: 打ったキー列（`Composer::raw_keys`）を左から右へビーム探索し（幅 40、2 編集まで、28 バイトまで）、
  QWERTY の隣接置換・入れ替え・抜け・余分を TYPO の打鍵モデルで評価する。かなにして辞書・予測・軽い Viterbi で照合し、元の読みより
  はっきり良いもの（コスト差 1,500 以上）だけを予測パネルの末尾に「修正」の注記で最大 3 件出す。入力が辞書の語や接頭辞に当たるあいだは何もしない。
  日常文 100 本から作った打ち間違い（`eval_typo`）で、語の正解が候補に入る割合 61.6%（入れ替え 83%、隣接 65%、余分 73%、抜け 26%）、
  打ち間違いの無い入力での余計な候補 2.0%（文では 4.0%）、1 回の補正の p99 は語で 1.4ms・文で 2.1ms。抜けが弱いのは、抜けた結果が
  辞書の語として成り立つ入力（`youha` → ようは）に手を出さないため。
- 確定直後の予測（Mozc の zero query）: 確定した直後に、学習した「確定の並び」（A の直後に B。キー 2,000・1 キー 16 件まで）、
  ZQRY の定型（最長の接尾辞一致。「よろしく」→「お願いします」）、数字の後の助数詞の順に出す。予測が出ているあいだ Kajiki が受け取るのは
  Tab（選ぶ）と Esc（消す）と文字キーだけで、何も選んでいない Enter・矢印・Backspace はアプリに渡す（エディタの改行や移動を壊さない）。
  選んでいるときは Enter で確定、↑↓・Tab で移動。設定は `next_word_prediction_enabled`（既定オン、`prediction_enabled` に従う）。
  未確定の文字が無いと、エディタやブラウザは Tab・矢印を IME に渡す前に自分で処理するので、そうしたアプリではパネルはクリックで選ぶ。
  （予測を出しているあいだ幅のない文字 U+200B を未確定の文字として置いて Tab を受け取る方法も試したが、チャットアプリで
  ひらがなのまま Enter で確定したときに送信されてしまったので戻した。）確定直後の位置は、選択範囲の矩形が (0,0,0,0) を返す
  アプリがあるので、未確定の文字と同じ attributesForCharacterIndex: で取る。
- 文節の区切りの学習（Mozc の user boundary history）: ⇧←/⇧→ で区切りを直して確定したら、入力全体の読みと、区切りが変わった最小の区間
  （4〜64 文字）の区切り方を学習履歴に覚える（5,000 件まで）。変換では文節分けのあと、覚えた区切りに合わせて文節を作り直し、その範囲で
  Viterbi をやり直す。学習が無いときは何もしない（結果は従来と同じ）。
- 学習しないモード: 入力メニューのチェック項目。オンのあいだは候補・区切り・確定の並びのどれも記録せず、履歴も保存しない（既存の学習の利用は続ける）。
  保存しないので Kajiki を再起動すると戻る。オンにした時点で「直前の確定」も忘れ、モード中の語が確定の並びに残らないようにしている。

## 10. 最適化と点検（2026-12-13）

- どの変更も、4 つの評価セット（Mozc evaluation.tsv・長文・日常文・Tatoeba dev）の変換結果がバイト単位で同じであることを条件にした。
  予測（17,778 件）・打ち間違い補正（1,000 件）・`convert_best` と `convert` の 1 位（13,121 件、学習・区切り・ユーザー辞書あり）も前後で照合した。
- 1 キーごとの処理（長文 70 キー、`bench_typing`）: 中央値 258→131µs、90% 1.56→0.36ms、最悪 2.33→0.6ms。主因は打ち間違い補正の実装の無駄
  （打鍵モデルの二分探索、ローマ字表の線形走査、文字列の作り直し）と、予測パネルのための N-best 全計算・読みが変わらないキーでの再計算。
- Space の変換: 長文 中央値 400→255µs・最悪 2.0→1.0ms（並列化は 64 字から。24 字からだと逐次より遅かった）。
- 学習履歴: 並べ替え済み配列＋小さな追加分の 2 層にして、前方一致は全件走査をやめた（5 万件で予測 669µs→4µs、メモリ 7→2.4MB）。
  保存はチェックサム付きバイナリ（`RMZCHIST`。旧 JSON も読める）で、ロック中はエンコードだけ（0.8ms）、書き込みと fsync はロックの外
  （保存中の確定の待ち 4.6ms→ほぼ 0）。差分ログ（WAL）は、壊れ方が増えるので採らなかった。上限に達したら 15/16 まで刈る（毎回の全件並べ替えをやめた）。
- 辞書: LEXB を CSR 形式にして 15.9→13.0 MiB（旧形式も読める）。
- 点検で直したもの: 学習履歴の JSON 読み込みエラーがログに中身を引用しうる問題、Objective-C から呼ばれる処理でのパニックが IME ごと落とす問題
  （全入口で受け止めてセッションを作り直す）、リリース版でパニックの文面を stderr に出す問題、開発用の環境変数がリリース版でも効く問題、
  入力中の文字数の上限（512 字）、設定ファイルの 1 項目が読めないと全設定が既定値に戻る問題。
- ファジング: 変換 30,000 件、キー操作 96 万回（700 キーの入力を含む）、壊した辞書 500 通り、壊した学習履歴 2,000 通りでパニック 0。
  新しい学習履歴は、前の作りを再現した参照実装と 40 通り×2 万操作で突き合わせて差 0。
- 残した指摘（低）: 辞書全体のチェックサムが無い（壊れても気づかない）。予測パネルのキャッシュは、入力中の 1 文のあいだに他のアプリで学習が増えても古いまま。

## 11. セキュリティ強化（2026-12-13）

- IME と設定アプリを強化ランタイム（`codesign --options runtime`）で署名。ライブラリの差し込み（DYLD_*）とデバッガの接続を防ぐ。
- 秘密らしい文字列は学習しない（`history::is_sensitive_text`）: 4 桁以上の数字の連続（カード番号・暗証番号・電話番号。「2026年」も対象）、
  メールアドレス、URL、英字と数字が混じった 8 文字以上の ASCII（パスワード）。全角も半角にそろえて判定。学習履歴・次の語・区切りのどれにも残さない。
- ファイル: 学習履歴・設定・ユーザー辞書の一時ファイルは、古いものを消してから O_EXCL|O_NOFOLLOW・0600 で作る（置かれたシンボリックリンクを通して書かない）。
  学習履歴は O_NOFOLLOW で読み、64 MiB まで。置き場所は本人の持ち物であることを確かめ、設定フォルダは 0700 にそろえる。
- 壊れた学習履歴の退避ファイルは新しい 2 つだけ残す。診断ログは 1 MiB で bridge.log.1 に入れ替え、O_NOFOLLOW で開く。
- 辞書に全体のチェックサム（`SUMS` 節、64 ビット、暗号的ではない）。開くときに確かめ、壊れていれば使わない（起動が約 3ms 増える）。
- 依存: `cargo audit` で脆弱性 0 件。メンテナンス終了の `chrono` を外し、小さな日付処理（`ime_core::date`）に置き換えた（依存 98→67 個）。
- 学習履歴の暗号化: 鍵（乱数 64 バイト）はログインキーチェーンに置き、AES-256-CBC で暗号化して HMAC-SHA256 で改ざんを検出する
  （CommonCrypto と Security。追加の依存なし）。ファイルは v2 形式で、先頭の reset_seq だけ平文（設定アプリが鍵なしで読める）。
  鍵があるときは、暗号化されていないファイル（平文の v1・JSON）を読まない（§12）。
  アドホック署名では作り直すたびに署名が変わり、macOS が「キーチェーンを使ってよいか」を一度たずねる。macOS は「たずねないで」という指定
  （kSecUseAuthenticationUIFail）を守らず待ち続けるので、鍵はいつも裏のスレッドで取り、エンジンは学習履歴なしで先に動かす
  （`Engine::attach_history`）。拒否されたとき、または鍵が使えないときは、ファイルに触らず、そのセッションの学習は保存しない。
  壊れている以外の理由で読めない学習履歴を上書きしないので、学習が消えることはない。

## 12. セキュリティ点検と見直し（2026-12-15）

全体を読み直して見つけた点と、その対応。致命的なものは無かった。

- **平文の学習履歴を読まない**: 鍵があるとき、v2（暗号化）でないファイルは `InvalidData` として退避する。以前は平文も読んでいたので、
  ファイルを書ける相手は HMAC を通さずに学習履歴を差し込めた。平文の学習履歴があったのは 0.1.0 より前の開発版だけ。
  鍵なしの読み込み（ツールとテスト）は今までどおり平文を読む。
- **リセットで退避ファイルも消す**: `apply_history_reset` は `history.json.corrupt-*` と `history.json.tmp` も消す（`remove_history_leftovers`）。
- **鍵が届く前の学習は捨てる**: `attach_history` は、それまでメモリにあった学習をファイルの学習履歴と混ぜずに捨て、件数だけをログに出す。
  混ぜると、認証していない状態で積んだ内容が暗号化ファイルに入る経路になるので、混ぜない。
- **設定とユーザー辞書の読み込み**: 通常ファイルだけ、大きさは設定 1 MiB・ユーザー辞書 32 MiB まで（`private_file`）。FIFO を置かれても待たない。
  この 2 つはシンボリックリンクをたどる（中身は設定だけで、読んでも外に出るものが無い）。学習履歴はたどらない。
- **秘密らしい文字列**: 文節ごとに加えて、確定した全体でも判定する。全体が当てはまれば、文節も区切りも学習しない。
- **鍵のメモリ**: 鍵は 1 つのヒープ領域（`KeyBytes`）に直接読み込み、借用だけで使い、手放すときに消す。
- **保存の間隔**: 確定の 2 秒後 → 30 秒後。保存のたびに全体を暗号化して書き直し、ディスクまで同期するため。プロセスが殺されると、最大 30 秒ぶんの学習が残らない。
- **置き場所**: `install.sh --system` で `/Library/Input Methods`（root 所有）に入れられる。`~/Library` 側は本人の権限で差し替えられ、
  入力監視の許可なしにキー入力を読む経路になる。完全な防御ではない（別の入力メソッドを登録することはできる）。
- **CI**: アクションをコミットで固定、ツールチェーンは runner の rustup で `rust-toolchain.toml` の版を入れる、`cargo audit` のジョブを追加。
- 見送り: サンドボックス化（アドホック署名では設定アプリとのファイル共有が難しい）。

## 13. 構造の整理（2026-12-15）

- **辞書クレートの切り分け**: Mozc の材料を正規表現で読む部分（`boundary`・`segmenter`・`mozc_extra`）は辞書を作るときにしか使わないので、
  ime-dict の `source-parsers` フィーチャーの下に置いた（ime-dictc とテストが有効にする）。辞書に入る表の型（`PenaltyTable`・`BoundaryTable`）は
  `ime_dict::tables` に移した。IME 本体（`cargo build -p ime-bridge`）の依存から regex・regex-automata・regex-syntax・aho-corasick が外れる。
  作り直した辞書はバイト単位で同じ。
- **設定の共通見本**: 設定の項目は Rust（ime-core）と Swift（設定アプリ）に 2 回定義されている。`data/test/settings/all-fields.json` を両方が読み、
  書き戻して同じになることを確かめる（ime-core のテストと設定アプリの SettingsCoreTests）。片方だけに項目を足すと、どちらかが失敗する。
- **学習の保存を Engine から分けた**: 学習履歴（メモリ上の本体と読み書きのロック）、保存先・暗号・保存してよいかの状態、読み込み・付け替え・リセット・保存は
  `ime_core::learning::Learning` が持つ。`Engine` は変換と、学習履歴を読むところだけを持ち、公開メソッドは `Learning` に渡すだけ。
  ロックの順序（保存の状態 → 学習履歴。ファイルの読み書きは学習履歴のロックを放してから）は `learning.rs` の中で閉じている。
  変換結果は 4 つの評価セットで変更前と同じ。

## 14. 実機での計測（2026-12-17）

- **道具**: キー処理（`key`）・変換（`session`）・パネルの描画（`draw`）に signpost を入れた（`signpost.rs`。名前だけで文字は載せない。
  記録していないときは判定 1 回）。`xcrun xctrace record --template 'Time Profiler' --instrument os_signpost --attach <pid>` で取り、
  `xctrace export` の `os-signpost` と `time-profile` の表を集計する。`scripts/bundle.sh --dev --profiling` は Dev 版だけを
  get-task-allow 付きで署名し、Instruments・heap・vmmap・leaks がつなげるようにする（そのあいだは同じユーザーの他のプログラムも
  メモリを読めるので、測り終えたら普通の `--dev` に入れ直す）。常用版はこの署名にできない。
- **1 打鍵**（Kajiki Dev で約 770 打鍵、自由に打った文）:

  | | 中央値 | 90% | 99% | 最大 |
  |---|---|---|---|---|
  | `handleEvent:client:` 全体 | 1.04 ms | 2.53 ms | 3.51 ms | 5.7 ms |
  | うち変換（`Session::handle`） | 0.18 ms | 1.41 ms | 2.55 ms | 3.0 ms |
  | パネルの `drawRect:` | 0.55 ms | 1.59 ms | 2.29 ms | 11.4 ms |
  | キー処理＋そのキーの描画 | 1.75 ms | 3.18 ms | 4.39 ms | 14.1 ms |

  CPU の内訳（IME プロセスのサンプル）: キー処理 30%（うち変換 16%、打ち間違い補正 9%、パネルの寸法計算 8%、入力中の文字列の
  受け渡し `setMarkedText` 4%）、Core Animation の確定と描画 27%（`drawRect:` 13%）。文字の組版（`NSAttributedString` の
  `size`・`boundingRect`・描画、`CTLineCreateWithAttributedString`）が寸法計算と描画で 2 回ずつ走り、合わせて 2 割ほどを占める。
  変換エンジンより画面まわりが重い。
- **メモリの跳ね上がり**: 打っているあいだ、使用メモリが約 27 MB と約 100 MB の間を何十秒単位で行き来する。ピークの内訳は
  GPU 側（`Owned physical footprint (unmapped) (graphics)`）が 69 MB で、ヒープは 12 MB。しばらく描かないと OS が回収できる分に
  なって外れ、次に描くと確保し直す。`--demo-panel` で再現する（ピーク 92〜100 MB）。
  - 描画を一切しなければ 11 MB。文字だけ・図形だけでも 69 MB を確保する。すりガラス・角丸のマスク・影・`drawsAsynchronously` を
    外しても変わらない。Core Animation が層への描画を GPU（Metal）で行う仕組みの初期化と作業領域とみている。
  - 試作: パネルを CPU でビットマップに描いて層の `contents` に渡すと、ピークは 16 MB、GPU 側は 16 KB。描画 1 回は 2.1〜3.2 ms
    （今の方式は最初の数回で 0.6〜2.5 ms）。
  - **採用（CPU で描く）**: `PanelView` は `wantsUpdateLayer` を返し、`updateLayer` で CGBitmapContext（8bit・BGRA 前乗算）に描いて
    `CGBitmapContextCreateImage` を層の `contents` にする。ビットマップは 1 枚だけ持ち（`ui/backing.rs`、1 辺 4096px・32 MiB で頭打ち）、
    画素の大きさと色空間が同じ間は使い回し、パネルを隠すと解放する。外観（ライト/ダーク・コントラスト）、システムカラー
    （`NSSystemColorsDidChangeNotification`）、解像度・色空間（`viewDidChangeBackingProperties`）が変わったら描き直す。
    寸法の計算で測った文字の大きさを描画でも使い、同じ文字列を 2 回組まない。
  - **色空間**: 最初は sRGB で描いたが、Core Animation の確定の 55% がディスプレイの色空間への変換（vImage）だった。
    ウィンドウの色空間（`NSWindow.colorSpace`）で描くと消えた。
  - 結果（`--demo-panel` を 9 行の候補で 300 回描き直した中央値／90%）:

    | | GPU（`drawRect:`） | CPU・sRGB | CPU・ウィンドウの色空間（採用） |
    |---|---|---|---|
    | 描画（`draw` の区間） | 0.81／1.05 ms | 1.16／1.55 ms | 1.66／2.13 ms |
    | Core Animation の確定全体 | 1.46／1.82 ms | 3.21／4.21 ms | 1.85／2.33 ms |
    | 見本表示のピーク | 92〜100 MB | — | 17〜20 MB |

    1 打鍵あたり 0.4 ms ほど遅くなる代わりに、使っているあいだの常駐が約 70 MB 減る。残りの時間は文字の組版と CPU での塗り
    （ビットマップ全体を消す `memset` が 2 割）。
  - キー処理・確定・描画の入口を autorelease pool で包む案は、ピークにも終了時のヒープ（16.4 MB 対 17.3 MB）にも差がなく、採らなかった。
- **エンジン単体**: `bench_engine`（学習 5 万件）のピークは 20 MB、`bench_typing`（長文 3 文）は 4.4 MB。メモリの跳ね上がりはエンジンではない。

