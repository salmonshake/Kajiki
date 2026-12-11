# タスク: ime-session の「変換中」の振る舞い

調査は不要。必要な API と仕様はすべて下に書いてある。ライブラリのソースを探さない。

## やること
`crates/ime-session/src/lib.rs` の `handle_converting`（前のタスクでは Enter だけ）を、下の仕様どおりに書き直す。候補のクリック用に `select_candidate` を足す。テストは `crates/ime-session/src/tests.rs` に追加する（既存のテストと `fake()` は変えない）。

## 前提（前のタスクで書いたもの。変えない）
```rust
enum State { Empty, Composing(Composer), Converting(Converting) }
struct Seg { reading: String, candidates: Vec<Candidate>, selected: usize }   // candidates は必ず 1 件以上
struct Converting { segments: Vec<Seg>, focus: usize, window_open: bool }
fn respond(&self, handled: bool, commit: Option<String>) -> Response; // preedit と candidates を今の状態から埋める
pub fn commit_all(&mut self) -> Option<String>;                       // 確定・学習して Empty に戻す
fn start_conversion(&mut self, reading: String) -> Response;
```

## 追加する関数
```rust
impl<C: Converter> Session<C> {
    /// The user clicked candidate `index` of the focused segment in the window.
    /// Same as pressing its digit: select it and close the window (see below).
    /// Out of range or not converting → `handled: false`, nothing changes.
    pub fn select_candidate(&mut self, index: usize) -> Response;
}
```

## 振る舞い（変換中）
「注目文節」= `segments[focus]`。候補の添字は 0 始まり。ページは 9 件ずつ（`page = selected / 9`）。
- `Space` / `Down`: ウィンドウが閉じていれば開いて、選択を次へ進める（最初の Space は前のタスクで変換済みなので、2 回目の Space で 2 番目の候補になる）。開いていれば次へ。末尾の次は先頭に戻る。
- `Up`: 開いていれば前へ（先頭の前は末尾）。閉じていれば開くだけ（選択は変えない）。
- `Char('1')`〜`Char('9')` でウィンドウが開いているとき: 今のページの n 番目（`page * 9 + n - 1`）が存在すれば、それを選んでウィンドウを閉じ、注目を次の文節へ移す。最後の文節だったら `commit_all()` して `commit` に入れる。存在しなければ何もせず `handled: true`。
- `Left` / `Right`: ウィンドウを閉じ、注目を前/次の文節へ（端では動かない）。
- `Enter`: `commit_all()` の結果を `commit` に入れる。
- `Escape` / `Backspace`: ウィンドウが開いていれば閉じるだけ。閉じていれば変換を取り消して Composing に戻す。Composer には全文節の `reading` を連結した文字列を `push` で 1 文字ずつ入れる（かなはそのまま入る）。
- そのほかの `Char(c)`（制御文字・空白以外。ウィンドウが閉じているときの数字も含む）: 今の変換を `commit_all()` で確定して `commit` に入れ、新しく Composing を始めて `push(c)` する。
- `ShiftLeft` / `ShiftRight` / `Eisu` / `Kana`: このタスクでは何も変えず `handled: true`（次のタスクで書く）。
- どのキーでも、返す `Response` の `preedit` と `candidates` は処理の後の状態（`respond` で埋める）。

## テスト（`src/tests.rs` に追加）
- `second_space_opens_window_at_second_candidate`: "kisha" + Space + Space → candidates が `Some`、selected 1、items の surface が ["記者", "汽車", "帰社"]、preedit text "汽車"。
- `space_wraps_around`: "kisha" + Space×4 → selected 0（記者 → 汽車 → 帰社 → 記者）。
- `up_moves_back_and_wraps`: "kisha" + Space + Space（selected 1）+ Up → 0、もう一度 Up → 2。
- `digit_selects_and_commits_last_segment`: "kisha" + Space + Space + `Char('3')` → commit `Some("帰社")`、learned ["帰社"]、preedit 空。
- `digit_moves_to_next_segment`: "kishaninoru" + Space + Space + `Char('2')` → commit None、preedit の部分が ("汽車に", Converted), ("乗る", Focused)、candidates None。
- `digit_out_of_page_is_ignored`: "kisha" + Space + Space + `Char('7')` → selected は 1 のまま、`handled: true`。
- `left_right_move_focus`: "kishaninoru" + Space + Right → 2 番目が Focused。Right をもう一度 → 変わらない。Left → 1 番目が Focused。
- `escape_closes_window_then_cancels`: "kisha" + Space + Space + Escape → candidates None、preedit text "汽車"。もう一度 Escape → preedit が 1 部分で `Input`、text "きしゃ"。
- `typing_commits_conversion`: "kisha" + Space + `Char('a')` → commit `Some("記者")`、preedit text "あ"（Input）。
- `digit_with_closed_window_commits_and_types`: "kisha" + Space + `Char('1')` → commit `Some("記者")`、preedit text "1"。
- `select_candidate_by_click`: "kisha" + Space + Space、`select_candidate(2)` → commit `Some("帰社")`。変換していない状態で `select_candidate(0)` → `handled: false`。
