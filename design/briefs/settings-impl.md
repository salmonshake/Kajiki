# 実装ブリーフ: Kajiki 設定アプリ（第 1 段）

- 対象スタック: Swift 6（swift-tools-version 6.0、言語モード 6）、SwiftUI、macOS 14 以降。外部パッケージなし。Xcode は無く Command Line Tools のみ（`swift test` は使えない）。
- リポジトリ構成: `settings-app/Package.swift`（変更しない）に 3 ターゲット。
  - `Sources/SettingsCore/`: UI を持たないロジック（下の「作るもの 1」）
  - `Sources/KajikiSettings/`: SwiftUI アプリ（エントリは `main.swift` を置き換えて `@main struct KajikiSettingsApp: App` にしてよい。その場合 main.swift は消す）
  - `Sources/SettingsCoreCheck/main.swift`: SettingsCore の検査を実行し、失敗があれば `exit(1)` する小さなランナー（`swift test` の代わり）
- 既存 API（取り決め。Rust 側 `crates/ime-core/src/settings.rs` が正。-c で渡す）:
  - 設定ファイル `~/Library/Application Support/Kajiki/settings.json`（ディレクトリが無ければ 0700 で作る）。UTF-8 JSON オブジェクト。キーと値は Rust の `Settings` と同じ:
    `version`(1), `punctuation`("touten_kuten"|"comma_period"|"touten_period"|"comma_kuten"), `slash_key`("nakaguro"|"slash"),
    `yen_key`("yen"|"backslash"), `fullwidth_digits`(bool), `space_halfwidth`(bool), `prediction_enabled`(bool),
    `prediction_min_chars`(1...3), `prediction_count`(3...9), `candidate_font_size`("small"|"medium"|"large"),
    `learning_enabled`(bool), `reset_history_seq`(UInt64), `ui_language`("system"|"ja"|"en")。既定値は Rust の `Default` と同じ。
  - 書き込みは設定アプリだけ。同じディレクトリの `settings.json.tmp` に書いてから rename（原子的置換）。**読んだファイルにある未知のキーは保持して書き戻す**（将来の版のキーを消さない）。ファイルが無い・壊れているときは既定値で表示し、保存時に作り直す。
  - 保存のたびに分散通知 `io.github.salmonshake.inputmethod.Kajiki.SettingsChanged` を `DistributedNotificationCenter.default().postNotificationName(_, object: nil, userInfo: nil, deliverImmediately: true)` で送る。
  - 学習リセット: `history.json`（同じディレクトリ）は**読むだけ**で、トップレベルの `reset_seq`（無ければ 0）を見る。新しい `reset_history_seq` = max(今の reset_history_seq, history の reset_seq) + 1 を保存して通知する。
- 作るもの:
  1. SettingsCore: 設定モデル（Codable、列挙は上の文字列）、読み込み（未知キー保持・範囲のクランプ）、原子的保存、通知送信、リセット番号の計算、表示言語の解決（system → `Locale.preferredLanguages.first` が "ja" で始まれば日本語、それ以外は英語）、日英の文字列表（design/settings/design.md の対訳表をそのまま使う。実行中に言語を切り替えられるよう、.lproj ではなく Swift の表で持つ）
  2. KajikiSettings: design/settings/ のデザインどおりの 1 ウインドウ（サイドバー: 一般・入力・予測と候補・学習と辞書）。変更は即保存。第 1 段で無効表示（「準備中」）にする項目: 入力モード、入力方式、候補の並べ方、絵文字と記号、打ち間違い、ユーザー辞書。学習リセットは確認ダイアログつき
  3. SettingsCoreCheck: 既定値、全キーの読み書き往復、未知キーの保持、壊れた JSON は既定値、範囲外のクランプ、リセット番号の計算、言語の解決、日英の表に同じキーがそろっていること
- 検証コマンド: `cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && swift build --package-path settings-app && swift run --package-path settings-app SettingsCoreCheck`
- テストの方針: ファイル I/O は一時ディレクトリを渡して検査する（実際の ~/Library には書かない）。保存先ディレクトリは引数で差し替えられる設計にする。UI はテストしない
- 制約: 依存の追加なし。Package.swift と Rust のコードは変更しない。ログや画面に設定ファイル以外の利用者データを出さない
