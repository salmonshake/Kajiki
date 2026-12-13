# 実装ブリーフ: 候補ウィンドウ（GPUI）

- 対象スタック: Rust 1.100.1（edition 2024）、gpui 0.3.0 と gpui_platform 0.3.0（crates.io 版）。macOS（Apple Silicon）。gpui の API は渡した `api-excerpts.rs`・`styled.rs`・`hello_world.rs`・`list_example.rs` にあるものだけを使う（0.3 では `open_window` が `Task` を返す。`.detach_and_log_err(cx)` で受ける）。
- リポジトリ構成: Cargo ワークスペース。`crates/ime-dict`（辞書）、`crates/ime-core`（変換エンジン）、`crates/ime-ui`（今回の対象。Cargo.toml と lib.rs と `examples/spike.rs` だけある）。
- 既存 API: ime-ui は ime-core に依存しない（dev-dependency だけ）。デモでだけ `ime_core::{Engine, EngineConfig}` の `Engine::open(path, EngineConfig::default())` と `engine.convert(reading).candidates`（`Candidate { surface: String, source: CandidateSource, .. }`）を使う。`CandidateSource` は `Conversion, Hiragana, Katakana, HalfWidthKatakana, FullWidth, HalfWidth, Number, SingleKanji, Date, History`。
- 作るもの（crates/ime-ui/src）:
  1. `theme.rs`: tokens.json のライト/ダークの色を `Hsla` で持つ `Theme`、`Theme::for_appearance(WindowAppearance)`、寸法の定数（行 28px、外枠パディング 4、角丸 10/6、番号列 18、ギャップ 6、注釈最大 96、フッター 26、幅 220〜420、文字サイズ）。
  2. `strings.rs`: `Locale { Ja, En }` と `Locale::from_preferred(&[&str])`（先頭が `ja` で始まれば Ja、ほかは En、空なら Ja）。`Annotation` 列挙（design.md の文言表の注釈すべて＋`Other(SharedString)`）と `label(Locale)`。フッターのヒント、予測のヘッダー、入力モード名、読み上げ文言も文言表どおり。
  3. `model.rs`: 描画から独立した状態。`CandidateItem { text, annotation: Option<Annotation> }`、`CandidateList`（9 件ごとのページ、選択、次/前の候補・ページ、1〜9 での選択、`position_label()` = `3/27`、フッターを出すか）。`InputMode`（5 種と HUD の記号）。
  4. `placement.rs`: 純粋関数 `place_panel(segment: Bounds<Pixels>, panel: Size<Pixels>, visible: Bounds<Pixels>) -> Point<Pixels>`。座標は gpui の画面座標（左上原点、y は下向き）。design.md の S2 の規則（直下 4px、下端で上に反転、右端は 8px 内側へずらす、左端もはみ出さない）。パネル幅の計算 `panel_width(row_widths) -> Pixels`（220〜420 に収める）。
  5. `candidate_window.rs`・`mode_hud.rs`・`prediction.rs`: 各画面の `Render` 実装。モックアップの見た目に合わせる。候補・注釈は 1 行で末尾省略。ホバー行の表示。クリックで選択を通知するコールバック。
  6. `lib.rs` に各モジュールを公開する。
  7. `examples/demo.rs`（spike.rs は削除）: S1 の 3 例・S3・S4 をそれぞれ非アクティブのポップアップで並べて開く。引数に読み（例: `きしゃ`）と環境変数 `KAJIKI_DIC`（既定 `data/mozc/kajiki.dic`）があれば ime-core の実際の候補で S1 を出す。`--en` で英語表記、`--dark` は不要（OS の外観に従う）。
- 検証コマンド: `cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
- テストの方針: 描画はテストしない。`model.rs`（ページ送り・端での折り返しの有無・1〜9 選択・`3/27`）、`placement.rs`（4 方向の端、反転とずらしの同時発生）、`strings.rs`（言語判定、全注釈に英日の文言がある）、`theme.rs`（主要な文字色と背景のコントラスト比 4.5:1 以上を計算で確かめる）を単体テストする。
- 制約: 依存の追加なし。`unsafe` なし。ネットワークなし。ウィンドウの移動 API は gpui 0.3 に無いので、位置は開くときの `WindowBounds` で決める（移動は後で指揮役が実装する）。
- 参考ファイルの場所（必ず読む）: gpui 0.3.0 の API は `context/repo/private/tmp/claude-501/s/804018331418/scratchpad/gpui-ref/` の `api-excerpts.rs`（WindowOptions・WindowKind・WindowAppearance・open_window・Window・shape_line・TextRun・LineLayout）、`styled.rs`（スタイルのメソッド一覧）、`hello_world.rs`・`list_example.rs`（使い方の例）。ime-core の型は `context/repo/crates/ime-core/src/candidate.rs`。`Engine::open` は `Result<Engine, EngineError>` を返し、`convert(&self, reading: &str) -> Conversion`（`&self` なので `mut` は不要）。ここに無い API は使わない。
