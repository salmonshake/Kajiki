# タスク: ime-core に予測（入力途中の読みから候補を出す）を足す

調査は不要。必要な API と仕様はすべて下に書いてある。ライブラリのソースを探さない。

## やること
1. `crates/ime-core/src/history.rs` の `impl UserHistory` に `starting_with` を足す。
2. `crates/ime-core/src/engine.rs` の `impl Engine` に `predict` を足す（`learn` の直前に置く）。テストは同じファイルの `#[cfg(test)] mod tests` に追加する。

## 使う API（これ以外は使わない）
```rust
// ime_dict::Dictionary（Engine の中では self.dict。型は ime_dict::Dictionary）
pub struct PrefixMatch { pub len: usize, pub first: u32, pub count: u32 }
/// Readings starting with `prefix`, in UTF-8 byte order, at most `limit`.
pub fn predictive_search(&self, prefix: &str, limit: usize) -> Vec<(String, PrefixMatch)>;
pub struct EntryMeta { pub index: u32, pub lid: u16, pub rid: u16, pub cost: i16, pub tail: u32 }
/// Calls `f` for every entry of the group that starts at `first`.
pub fn for_each_group_entry(&self, first: u32, f: impl FnMut(EntryMeta));
/// Appends the decoded surface of an entry (given its `reading` and `tail`) to `out`.
pub fn push_entry_surface(&self, reading: &str, tail: u32, out: &mut String);

// ime_core
impl Candidate { pub fn new(surface: impl Into<String>, reading: impl Into<String>, cost: i32, source: CandidateSource) -> Self; }
// CandidateSource::Conversion, CandidateSource::History
// Engine のフィールド: dict: Dictionary, history: RwLock<UserHistory>
// 読むとき: self.history.read().unwrap_or_else(PoisonError::into_inner)
// UserHistory のフィールド: entries: HashMap<String, HistoryEntry>（キーは format!("{reading}\t{surface}")）
pub struct HistoryEntry { pub count: u32, pub last_used: u64 }
```
`self.dict` の実際のフィールド名は engine.rs の `pub struct Engine` で確かめてよい（このファイルの中だけ）。

## 追加する関数
```rust
impl UserHistory {
    /// Entries whose reading starts with `prefix` and is longer than it
    /// (in chars), newest first (`last_used` descending), as (reading, surface, entry).
    pub fn starting_with(&self, prefix: &str) -> Vec<(String, String, HistoryEntry)>;
}

impl Engine {
    /// Completions of a partly typed reading, best first, at most `limit`.
    /// Only readings longer than `prefix` count (the exact reading is what
    /// conversion is for).
    pub fn predict(&self, prefix: &str, limit: usize) -> Vec<Candidate>;
}
```

## predict の仕様
1. `prefix` が空、または `limit == 0` なら空の Vec。
2. 履歴: `history.starting_with(prefix)` の順に `Candidate::new(surface, reading, 0, CandidateSource::History)` を並べる。
3. 辞書: `self.dict.predictive_search(prefix, 1000)` の各 `(reading, m)` について、読みの文字数（`chars().count()`）が `prefix` より多いものだけ、`for_each_group_entry(m.first, ..)` で各エントリの表層を `push_entry_surface(&reading, e.tail, &mut s)` で作る。
   表層が読みと同じ（ひらがなのまま）エントリは飛ばす。
   `Candidate::new(surface, reading, e.cost as i32, CandidateSource::Conversion)` を集め、`cost` の昇順に安定ソートする。
4. 2 の後ろに 3 を続け、同じ `surface` の 2 件目以降を消し、先頭 `limit` 件を返す。

## テスト（engine.rs の tests に追加。既存の `engine()` と `surfaces()` を使う）
テスト用辞書には次の読みがある: `にほん`→日本(3000), `にほんご`→日本語(3000), `てんき`→天気(3500)/転機(5500), `てん`→点(4500)/天(5000), `きかい`→機会(3000)/機械(3500)。
- `predict_completes_longer_readings`: `predict("にほ", 10)` → surfaces が ["日本", "日本語"]（同コストなので読みのバイト順のまま）。
- `predict_skips_the_exact_reading`: `predict("てん", 10)` → ["天気", "転機"]（「点」「天」は読みが同じ長さなので入らない）。
- `predict_orders_by_cost_and_limits`: `predict("きか", 1)` → ["機会"]。
- `predict_empty_inputs`: `predict("", 5)` と `predict("にほ", 0)` が空。`predict("ぬぬ", 5)` も空。
- `predict_puts_history_first`: `e.learn(&Candidate::new("転機", "てんき", 0, CandidateSource::Conversion))` の後、`predict("てん", 10)` → ["転機", "天気"]、先頭の `source` が `CandidateSource::History`。
- history.rs の tests に `starting_with_filters_and_orders`: `record("てんき", "天気")`, `record("てんき", "転機")`, `record("てん", "点")`, `record("にほん", "日本")` の順に記録 → `starting_with("てん")` の (reading, surface) が [("てんき","転機"), ("てんき","天気")]。
