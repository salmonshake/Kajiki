# タスク: ime-session の型と「入力中」の状態

調査は不要。必要な API と仕様はすべて下に書いてある。ライブラリのソースを探さない。

## やること
`crates/ime-session/src/lib.rs` に入力セッションの型と、「空」「入力中」の振る舞いを実装する。テストは `crates/ime-session/src/tests.rs`（`lib.rs` の末尾に `#[cfg(test)] mod tests;`）。「変換中」は最小限（下の「変換中（このタスクでは最小限）」）だけ。続きは次のタスクで書く。

## 使う API（これ以外は使わない）
```rust
// ime-core（依存に入っている）
use ime_core::{Candidate, CandidateSource, Composer, Conversion, Engine, Segment};
pub struct Candidate { pub surface: String, pub reading: String, pub cost: i32, pub source: CandidateSource, /* ほかのフィールドもある */ }
impl Candidate { pub fn new(surface: impl Into<String>, reading: impl Into<String>, cost: i32, source: CandidateSource) -> Self; }
pub enum CandidateSource { Conversion, Hiragana, Katakana, HalfWidthKatakana, FullWidth, HalfWidth, Number, SingleKanji, Date, History }
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Conversion { pub reading: String, pub candidates: Vec<Candidate>, pub segments: Vec<Segment> }
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment { pub begin: usize, pub end: usize, pub reading: String, pub candidates: Vec<Candidate> } // begin/end は読みの文字（char）位置
impl Engine { pub fn convert(&self, reading: &str) -> Conversion; pub fn learn(&self, candidate: &Candidate); }
// Composer: ローマ字→かな。非 ASCII の文字はそのまま足される。
impl Composer {
    pub fn new() -> Self;
    pub fn push(&mut self, c: char);
    pub fn backspace(&mut self);
    pub fn preedit(&self) -> String;   // かな + まだかなになっていないローマ字
    pub fn finish(&mut self) -> String; // 残りのローマ字も確定させて全体を返し、空にする
    pub fn is_empty(&self) -> bool;
}
```

## 公開する型（この名前・フィールド・derive のとおりに書く）
```rust
//! Input session: the state machine between key events and the text client.
//! It knows nothing about macOS; ime-bridge maps NSEvent to `Key` and applies `Response`.

/// A key event, already decoded by the bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key { Char(char), Space, Enter, Backspace, Escape, Left, Right, Up, Down, ShiftLeft, ShiftRight, Eisu, Kana }

/// What the session needs from the conversion engine (a fake in tests).
pub trait Converter {
    fn convert(&self, reading: &str) -> Conversion;
    fn learn(&self, candidate: &Candidate);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode { Hiragana, Direct }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentStyle { Input, Converted, Focused }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreeditPart { pub text: String, pub style: SegmentStyle }

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Preedit { pub parts: Vec<PreeditPart> }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateView { pub items: Vec<Candidate>, pub selected: usize }

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Response {
    /// false: the key was not consumed and the client should handle it.
    pub handled: bool,
    /// Text to insert (commit) before showing `preedit`.
    pub commit: Option<String>,
    /// The marked text after this key (empty = none).
    pub preedit: Preedit,
    /// The candidate window, when it is open.
    pub candidates: Option<CandidateView>,
    /// Set when the input mode changed on this key.
    pub mode_changed: Option<Mode>,
}

pub struct Session<C: Converter> { converter: C, mode: Mode, state: State }
```

非公開の型（このとおりに書く）:
```rust
enum State { Empty, Composing(Composer), Converting(Converting) }
struct Seg { reading: String, candidates: Vec<Candidate>, selected: usize }
struct Converting { segments: Vec<Seg>, focus: usize, window_open: bool }
```

## 関数
```rust
impl Converter for Engine { /* convert と learn をそのまま呼ぶ */ }
impl<T: Converter + ?Sized> Converter for std::sync::Arc<T> { /* (**self).convert(..) など */ }

impl Preedit {
    pub fn text(&self) -> String;          // parts の text を連結
    pub fn is_empty(&self) -> bool;        // parts が空、または全 text が空
    /// UTF-16 offset of the start of the Focused part, or of the end when none is focused.
    pub fn focus_utf16(&self) -> usize;
}

impl<C: Converter> Session<C> {
    pub fn new(converter: C) -> Self;      // mode = Hiragana, state = Empty
    pub fn mode(&self) -> Mode;
    pub fn handle(&mut self, key: Key) -> Response;
    /// Commits whatever is pending (the client lost focus). Learns converted candidates.
    pub fn commit_all(&mut self) -> Option<String>;
}
```
内部の補助（private）:
- `fn start_conversion(&mut self, reading: String) -> Response`: `converter.convert(&reading)` の `segments` を `Seg`（selected 0）に写して `Converting { focus: 0, window_open: false }` にする。`segments` が空なら `candidates` を 1 文節として使う。どの `Seg` も候補が 0 件なら `Candidate::new(読み, 読み, 0, CandidateSource::Hiragana)` を 1 件入れる。
- `fn preedit(&self) -> Preedit`: Empty → 空。Composing → `Input` の 1 部分（`composer.preedit()`）。Converting → 文節ごとに `candidates[selected].surface`、注目文節は `Focused`、ほかは `Converted`。
- `fn candidate_view(&self) -> Option<CandidateView>`: Converting かつ `window_open` のときだけ、注目文節の候補と選択位置。
- `fn respond(&self, handled: bool, commit: Option<String>) -> Response`: preedit と candidates を今の状態から埋める。`mode_changed` は None。

## 振る舞い
- **Direct モード**: どのキーも `handled: false`（このタスクでは Eisu/Kana も同じ。次のタスクで変える）。
- **空**: `Char(c)` で `c` が制御文字でも空白でもなければ Composing にして `push(c)`。それ以外のキーは `handled: false`。
- **入力中**:
  - `Char(c)`（制御文字・空白以外）→ `push(c)`。
  - `Backspace` → `backspace()`。空になったら Empty。`handled: true`。
  - `Escape` → Empty（入力は捨てる）。
  - `Enter` → `commit: Some(composer.finish())`、Empty。
  - `Space` または `Down` → `start_conversion(composer.finish())`。
  - そのほか（`Left`, `Right`, `Up`, `ShiftLeft`, `ShiftRight`, `Eisu`, `Kana`, 空白・制御文字の `Char`）→ 何も変えず `handled: true`。
- **変換中（このタスクでは最小限）**: `fn handle_converting(&mut self, key: Key) -> Response` を作り、`Enter` は `commit_all()` の結果を `commit` にして返す。ほかのキーは何も変えず `handled: true`。
- `commit_all`: Composing → `finish()`。Converting → 各文節の選択中の候補の `surface` を連結し、各候補を `converter.learn` に渡す。Empty → None。どの場合も Empty に戻す。

## テスト（`src/tests.rs`）
偽の変換器を作る（ほかのタスクもこれを使う）:
```rust
use std::cell::RefCell;
use std::collections::HashMap;
use super::*;

pub(crate) struct Fake { table: HashMap<String, Conversion>, pub(crate) learned: RefCell<Vec<String>> }
impl Converter for Fake {
    fn convert(&self, reading: &str) -> Conversion { self.table.get(reading).cloned().unwrap_or_default() }
    fn learn(&self, c: &Candidate) { self.learned.borrow_mut().push(c.surface.clone()) }
}
/// `segs`: (segment reading, surfaces). Builds segments with char offsets, and
/// whole candidates = the first surfaces joined (one candidate).
fn conv(reading: &str, segs: &[(&str, &[&str])]) -> Conversion { /* 実装する */ }
pub(crate) fn fake() -> Fake {
    // "きしゃ"        → [("きしゃ", ["記者", "汽車", "帰社"])]
    // "きしゃにのる"  → [("きしゃに", ["記者に", "汽車に"]), ("のる", ["乗る", "載る"])]
    // "きしゃに"      → [("きしゃに", ["記者に", "汽車に"])]
    // "のる"          → [("のる", ["乗る", "載る"])]
    // "にのる"        → [("にのる", ["に乗る", "に載る"])]
    // "きし"          → [("きし", ["岸", "騎士"])]
    // "ゃにのる"      → [("ゃにのる", ["ゃに乗る"])]
}
fn press(s: &mut Session<Fake>, keys: &[Key]) -> Response  // 最後の Response を返す
fn type_str(s: &mut Session<Fake>, text: &str) -> Response  // 各文字を Key::Char で送る
```
- `typing_shows_kana_preedit`: "kisha" → preedit の text が "きしゃ"、部分は 1 つで `Input`、candidates は None。
- `pending_romaji_is_shown`: "ky" → text "ky"。
- `enter_commits_kana`: "kisha" + Enter → commit `Some("きしゃ")`、preedit 空。
- `backspace_to_empty`: "ka" + Backspace（"か" が消えて空）→ preedit 空、`handled: true`。続けて Backspace → `handled: false`。
- `escape_discards`: "kisha" + Escape → commit None、preedit 空。
- `space_converts`: "kisha" + Space → preedit text "記者"、部分 1 つで `Focused`、candidates は None（ウィンドウはまだ閉じている）。
- `two_segments`: "kishaninoru" + Space → 部分が 2 つ（"記者に" `Focused`, "乗る" `Converted`）。
- `enter_in_conversion_commits_and_learns`: 前のテストの続きで Enter → commit `Some("記者に乗る")`、`learned` が `["記者に", "乗る"]`。
- `unknown_reading_falls_back_to_hiragana`: "zzz"（"ｚｚｚ" ではなく Composer の出力そのまま）+ Space → 部分 1 つで text は Composer が返した読みと同じ。
- `direct_mode_passes_everything`: `Session { mode: Direct, .. }` を作る（テストからは `s.mode = Mode::Direct;` で設定してよい）→ `Char('a')` が `handled: false`。
- `keys_on_empty_are_not_handled`: Empty で Enter, Space, Backspace, Left → すべて `handled: false`。
- `focus_utf16_points_at_focused_part`: 2 文節に変換した状態で `focus_utf16()` が 0、`Preedit { parts: vec![] }` で 0。"𠮟"（サロゲートペア）を含む Converted 部分の後ろに Focused 部分がある Preedit を手で作り、2 になる。
