# 実装ブリーフ: Kajiki 設定アプリ（第 2 段）

- 対象スタック: 第 1 段と同じ（Swift 6、SwiftUI、macOS 14 以降、外部パッケージなし、Command Line Tools のみ）。
  `settings-app/Package.swift` は変更しない。**SwiftUI の `Settings` シーンと型名がぶつかるので、アプリ側では `KajikiSettings`（SettingsCore の typealias）を使う**。
- 既存コード（-c で渡す）: settings-app/Sources 以下の全ファイル。第 1 段で「準備中」（`ComingSoonBadge`・`.disabled(true)`・ダミーの `@State`）にした項目がある。
- 取り決め（Rust 側は実装済み。`crates/ime-core/src/settings.rs`・`crates/ime-core/src/user_dict.rs` が正。-c で渡す）:
  - settings.json に追加されたキー: `emoji_candidates_enabled`(bool, 既定 true)、`candidate_layout`("list"|"grid", 既定 "list")、
    `input_modes`（オブジェクト `{"katakana":bool,"fullwidth_roman":bool,"halfwidth_katakana":bool}`、各既定 true、部分指定可）。
  - `user_dictionary.json`（settings.json と同じディレクトリ）: `{"version":1,"entries":[{"reading":"めあど","word":"mail@example.com","pos":"abbreviation"}]}`。
    `pos` は "noun"|"personal_name"|"place_name"|"proper_noun"|"abbreviation"（省略時 noun）。上限 10,000 件、reading は 1〜64 文字で空白・制御文字なし、
    word は 1〜256 文字で制御文字なし、同じ (reading, word) は 1 件だけ。書き込みは設定アプリだけ: `user_dictionary.json.tmp` に書いて rename、パーミッション 0600。
    保存後に settings.json と同じ分散通知 `io.github.salmonshake.inputmethod.Kajiki.SettingsChanged` を送る（IME はファイルの変化を見て読み直す）。読んだファイルの未知のキーは保持する。
- 作るもの:
  1. SettingsCore: 3 つの設定キーをモデルに追加（読み書き往復・既定値・部分指定の `input_modes`）。ユーザー辞書のモデル・読み込み（壊れていたら空として扱い、上書き前に確認できるよう読み込み失敗を区別する）・検証（Rust と同じ規則。違反の理由を返す）・原子的保存・通知。
     macOS の「ユーザ辞書」（システム設定 › キーボード › ユーザ辞書）の読み込み: `NSSpellChecker.shared.userReplacementsDictionary`（[入力: 変換]）を使い、
     入力がひらがなだけのものを reading、変換を word、品詞 "abbreviation" として取り込む。ひらがな以外の入力は取り込まず件数を返す。重複は既存を優先。
     日英の文字列表に第 2 段の文言を追加（design/settings/design.md の対訳表にあるものを使い、無いものは同じ調子で作る）。
  2. KajikiSettings: 「準備中」を外して有効にする項目 — 入力モード（3 つのチェックボックス）、候補の並べ方（縦一列／グリッド）、絵文字と記号を候補に出す、ユーザー辞書。
     **引き続き準備中のまま**: 入力方式（ローマ字／かな）、ローマ字の打ち間違いを直す。
     ユーザー辞書: 一覧（よみ・単語・品詞の表、検索、件数）、追加・編集（シート。入力中に検証してエラーを出し、保存ボタンを無効にする）・削除（複数選択可、確認つき）、
     「macOS のユーザ辞書から読み込む」（結果を「n 件を追加、m 件はひらがな以外のため対象外、k 件は登録済み」と表示）。空のときの表示。デザインは design/settings/ に従う。
  3. SettingsCoreCheck: 新しい設定キーの往復と既定値・部分指定、ユーザー辞書の往復・未知キー保持・検証規則（境界値）・重複除去・上限・ひらがな判定・macOS 取り込みの変換関数（NSSpellChecker を呼ばない純粋関数にして検査）。
- 検証コマンド（ワーカー）: `cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`（Swift はワーカーのサンドボックスでビルドできないので、指揮役が外で
  `SDKROOT=/Library/Developer/CommandLineTools/SDKs/MacOSX26.sdk swift build --package-path settings-app && ... swift run --package-path settings-app SettingsCoreCheck` を回す）。
  そのため**コンパイルが通るよう、Swift 6 の厳格な並行性（@MainActor、Sendable）に気をつけて書く**。
- テストの方針: ファイル I/O は一時ディレクトリで検査（実際の ~/Library には書かない）。UI はテストしない。
- 制約: 依存の追加なし。Rust のコードは変更しない。ログや画面に辞書の中身を出すのはこの画面の表だけ（ログには出さない）。
