# タスク: ime-session の文節の伸縮と入力モード

調査は不要。必要な API と仕様はすべて下に書いてある。ライブラリのソースを探さない。

## やること
`crates/ime-session/src/lib.rs` で、変換中の `ShiftLeft` / `ShiftRight`（注目文節を 1 文字縮める/伸ばす）と、`Eisu` / `Kana`（入力モードの切り替え）を実装する。テストは `crates/ime-session/src/tests.rs` に追加する（既存のテストと `fake()` は変えない）。

## 前提（前のタスクまでで書いたもの）
```rust
enum State { Empty, Composing(Composer), Converting(Converting) }
struct Seg { reading: String, candidates: Vec<Candidate>, selected: usize }   // candidates は必ず 1 件以上
struct Converting { segments: Vec<Seg>, focus: usize, window_open: bool }
pub enum Mode { Hiragana, Direct }
fn respond(&self, handled: bool, commit: Option<String>) -> Response;
pub fn commit_all(&mut self) -> Option<String>;
fn start_conversion(&mut self, reading: String) -> Response;  // Conversion → Vec<Seg> の写し方はここにある
```
`start_conversion` の中の「`Conversion` から `Vec<Seg>` を作る部分」を `fn segs_from(conv: Conversion, reading: &str) -> Vec<Seg>` に切り出して、ここでも使う（振る舞いは変えない）。

## 文節の伸縮（変換中のみ）
- `ShiftLeft`: 注目文節の読みが 2 文字以上なら、末尾の 1 文字を後ろへ回す。
- `ShiftRight`: 後ろに文節があれば、その先頭の 1 文字を注目文節の末尾へ移す。
- 伸縮したら次のとおり作り直す。注目より前の文節はそのまま。
  1. 注目文節の新しい読み `r` で `converter.convert(&r)` を呼ぶ。結果の `segments` がちょうど 1 つならその `candidates`、そうでなければ結果の `candidates` を候補にする。空なら `Candidate::new(r, r, 0, CandidateSource::Hiragana)` の 1 件。selected は 0。
  2. 注目より後ろの読みをすべて連結した `rest` を作る（空でなければ）。`segs_from(converter.convert(&rest), &rest)` で作り直して後ろに付ける。
  3. focus はそのまま。ウィンドウは閉じる。
- 縮められない（1 文字）・伸ばせない（最後の文節）ときは何も変えず `handled: true`。
- 文字数は `char` で数える（バイトで切らない）。

## 入力モード
- `Eisu`: 入力中・変換中なら `commit_all()` して `commit` に入れる。`mode = Direct`、`mode_changed: Some(Mode::Direct)`、`handled: true`。Direct のときも同じ（`mode_changed` を返して HUD を出させる）。
- `Kana`: `mode = Hiragana`、`mode_changed: Some(Mode::Hiragana)`、`handled: true`。入力中・変換中の内容はそのまま残す。
- Direct モードでは `Eisu` と `Kana` だけを処理し、ほかのキーは今までどおり `handled: false`。

## テスト（`src/tests.rs` に追加）
- `shift_left_shrinks_focused_segment`: "kishaninoru" + Space + ShiftLeft → preedit の部分が ("記者", Focused), ("に乗る", Converted)。続けて Space + Space → candidates の items が ["記者", "汽車", "帰社"]。
- `shift_right_extends_back`: 上の状態（ShiftLeft の直後）から ShiftRight → ("記者に", Focused), ("乗る", Converted)。
- `shift_left_until_one_char`: "kisha" + Space + ShiftLeft → ("岸", Focused), ("ゃ", Converted)（"ゃ" は fake に無いのでひらがなの候補）。もう 1 回 ShiftLeft → ("き", Focused), ("しゃ", Converted)（どちらも fake に無い）。さらに ShiftLeft → 変わらず `handled: true`。
- `shift_right_on_last_segment_is_noop`: "kisha" + Space + ShiftRight → 変わらない。
- `shift_closes_window`: "kishaninoru" + Space + Space + ShiftLeft → candidates None。
- `eisu_commits_and_switches_to_direct`: "kisha" + Eisu → commit `Some("きしゃ")`、`mode_changed: Some(Direct)`、`mode()` が Direct。続けて `Char('a')` → `handled: false`。
- `kana_switches_back`: Direct で Kana → `mode_changed: Some(Hiragana)`、`handled: true`。続けて "ka" → preedit "か"。
- `kana_keeps_composition`: "ka" + Kana → preedit "か" のまま、`mode_changed: Some(Hiragana)`。
- `eisu_in_direct_reports_mode`: Direct で Eisu → `handled: true`、`mode_changed: Some(Direct)`、commit None。
