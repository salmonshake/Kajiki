# フェーズ 3 の作業計画

設計は docs/design.md の 6 章。ここは誰が何をどの順でやるか。

## 担当

| # | 作業 | 担当 | 指示書 | 完了の判定 |
|---|---|---|---|---|
| 0 | `crates/ime-session`・`crates/ime-protocol` の雛形（Cargo.toml・空の lib.rs）、ワークスペースへの追加、`serde`/`serde_json`/`futures` の依存 | 指揮役 | — | `cargo check --workspace` |
| 1 | ime-protocol: メッセージとフレーミング | gemini-worker | tasks/p1-protocol.md | `cargo test -p ime-protocol` |
| 2 | ime-session: 型と「入力中」まで | gemini-worker | tasks/s1-session-compose.md | `cargo test -p ime-session` |
| 3 | ime-session: 「変換中」（候補の選択・文節の移動・確定・取り消し） | gemini-worker | tasks/s2-session-convert.md | 同上 |
| 4 | ime-session: 文節の伸縮と入力モード（英数/かなキー） | gemini-worker | tasks/s3-session-resize-mode.md | 同上 |
| 5 | UI ヘルパー `kajiki-candidates`（ソケット受信スレッド、メインスレッドへの受け渡し、パネルの移動） | 指揮役（並行処理・FFI） | — | デモ用の送信側から候補が出て動く |
| 6 | ime-bridge（objc2 の IMK コントローラ、キー変換、未確定文字列の属性、UI ヘルパーの起動） | 指揮役（FFI） | — | バンドルを起動して `IMKServer` ができる |
| 7 | `scripts/bundle.sh`（.app の組み立て・ad-hoc 署名） | 指揮役（ビルド設定） | — | `codesign -v` が通る |
| 8 | インストールと実機での入力確認 | ユーザーの了承のうえで指揮役。入力ソースへの追加はユーザー | — | TextEdit で「きしゃ」→「記者」が確定できる |

1〜4 は順番に流す（2〜4 は同じファイル）。1 と 2 は独立しているので、どちらからでもよい。
gemini-worker は全体で 1 本しか動かないので、Neon（辞書の軽量化）が終わってから始める。

## 指揮役がやる準備（作業 0 の中身）

- `crates/ime-protocol/Cargo.toml`: 依存 `serde = { version = "1", features = ["derive"] }`, `serde_json = "1"`。
- `crates/ime-session/Cargo.toml`: 依存 `ime-core = { path = "../ime-core" }`。
- ルートの `Cargo.toml` の members に 2 つを足す。
- `crates/ime-ui/Cargo.toml` に `futures = "0.3"` と `ime-protocol`（作業 5 で使う）。
- 各 lib.rs は doc コメント 1 行だけにして commit してから委譲する。
