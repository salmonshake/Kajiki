# タスク: ime-session に予測候補（入力中に出す候補）を足す

調査は不要。必要な API と仕様はすべて下に書いてある。ライブラリのソースを探さない。

## やること
`crates/ime-session/src/lib.rs` で、入力中に予測候補を引いて `Response` に載せ、Tab で選んで Enter で確定できるようにする。テストは `crates/ime-session/src/tests.rs` に追加する（既存のテストは変えない。`Fake` には予測の表を足す）。

## 使う API（これ以外は使わない）
```rust
// ime_core（前のタスクで追加済み）
impl Engine { pub fn predict(&self, prefix: &str, limit: usize) -> Vec<Candidate>; }
// Composer（既存）
impl Composer { pub fn peek_finished(&self) -> String; } // 残りのローマ字も確定させた場合のかな（内部は変えない）
```

## 変更・追加する型（このとおりに書く）
```rust
pub enum Key { /* 既存のすべて */ Tab }          // 末尾に Tab を足す

pub trait Converter {
    fn convert(&self, reading: &str) -> Conversion;
    fn learn(&self, candidate: &Candidate);
    /// Completions of a partly typed reading, best first. Default: none.
    fn predict(&self, _prefix: &str, _limit: usize) -> Vec<Candidate> {
        Vec::new()
    }
}
// impl Converter for Engine と impl Converter for Arc<T> にも predict を足す（そのまま呼ぶ / 転送する）

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PredictionView { pub items: Vec<Candidate>, pub selected: Option<usize> }

// Response に 1 フィールド足す（Default は None）:
    /// Predictions for the text being typed (composing only).
    pub predictions: Option<PredictionView>,
```
`Session` に非公開フィールド `prediction: Option<PredictionView>` を足す（`new` では None）。

定数: `const MIN_PREDICT_CHARS: usize = 2;`、`const PREDICT_LIMIT: usize = 5;`

## 振る舞い
- **予測の更新**（入力中に `Char` か `Backspace` を処理して、まだ入力中のとき）: `let reading = composer.peek_finished();` の文字数が `MIN_PREDICT_CHARS` 以上なら `converter.predict(&reading, PREDICT_LIMIT)`。結果が空なら `prediction = None`、空でなければ `Some(PredictionView { items, selected: None })`。2 文字未満なら None。
- **入力中のキー**（下以外は今までどおり）:
  - `Tab`: 予測があれば、選択なし → 0、i → (i+1) % 件数。予測がなければ何もしない。どちらも `handled: true`。
  - `Up`: 予測を選んでいれば、0 → 選択なし、i → i-1。選んでいなければ今までどおり（何もしない）。
  - `Enter`: 予測を選んでいれば、その候補の `surface` を `commit` に入れ、`converter.learn(&候補)`、Empty に戻す。選んでいなければ今までどおり。
  - `Escape`: 予測を選んでいれば選択を外すだけ。選んでいなければ今までどおり（入力を捨てる）。
  - `Char` / `Backspace`: 今までどおり処理してから予測を更新する（選択は外れる）。
- **Empty での `Tab`**: `handled: false`。**変換中の `Tab`**: 何もせず `handled: true`。
- 入力中でなくなったら（確定・変換開始・取り消し・Empty）、`prediction = None`。
- **preedit**: 入力中に予測を選んでいるときは、選んだ候補の `surface` を 1 部分・`SegmentStyle::Focused` で出す。それ以外は今までどおり。
- **`respond`**: `predictions` に今の `prediction` を入れる（入力中以外は None）。
- `Mode::Direct` のときは今までどおり何もしない。

## テスト（`src/tests.rs`）
`Fake` に予測の表を足す: `pred: HashMap<String, Vec<String>>` と、`predict` で表にあればその表層を `Candidate::new(表層, 読み, 0, CandidateSource::Conversion)` にして先頭 `limit` 件を返す実装。`fake()` には今の変換の表に加えて、
`"きし"` → ["記者会見", "岸辺"]、`"きしゃ"` → ["記者会見"] を入れる。
- `predictions_appear_from_two_chars`: "ki" → `predictions` が None。"kishi"（"きし"）→ items の表層が ["記者会見", "岸辺"]、selected None、preedit "きし"。
- `tab_cycles_predictions`: "kishi" + Tab → selected Some(0)、preedit の部分が 1 つで ("記者会見", Focused)。Tab → Some(1)。Tab → Some(0)。
- `up_steps_back_to_input`: "kishi" + Tab + Up → selected None、preedit "きし"（Input）。
- `enter_commits_prediction_and_learns`: "kishi" + Tab + Enter → commit `Some("記者会見")`、learned に "記者会見"、preedit 空、predictions None。
- `escape_unselects_then_discards`: "kishi" + Tab + Escape → selected None、preedit "きし"。もう一度 Escape → preedit 空。
- `typing_refreshes_predictions`: "kishi" + Tab のあと "ya"（"きしゃ"）→ selected None、items ["記者会見"]。
- `space_still_converts`: "kisha" + Space → predictions None、preedit "記者"。
- `tab_on_empty_passes_through`: Empty で Tab → `handled: false`。
- `enter_without_selection_commits_kana`: "kishi" + Enter → commit `Some("きし")`（予測は使わない）。
