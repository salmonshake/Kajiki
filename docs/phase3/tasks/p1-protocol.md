# タスク: ime-protocol のメッセージとフレーミング

調査は不要。必要な API と仕様はすべて下に書いてある。ライブラリのソースを探さない。

## やること
`crates/ime-protocol/src/lib.rs` に、bridge → UI と UI → bridge のメッセージ型と、長さ付き JSON フレームの読み書きを実装する。テストも同じファイルに書く。

## 使う API（これ以外は使わない）
```rust
// serde 1（derive あり）, serde_json 1, std だけ
use serde::{Deserialize, Serialize};
serde_json::to_vec(&T) -> Result<Vec<u8>, serde_json::Error>
serde_json::from_slice::<T>(&[u8]) -> Result<T, serde_json::Error>
std::io::{Read, Write, Error, ErrorKind}
std::os::unix::net::UnixStream::pair() -> std::io::Result<(UnixStream, UnixStream)>   // テスト用
```

## 型（この名前・フィールド・derive のとおりに書く）
```rust
/// Screen rectangle in points, top-left origin (y grows downward), like GPUI.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rect { pub x: f64, pub y: f64, pub width: f64, pub height: f64 }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Locale { Ja, En }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputMode { Hiragana, FullWidthKatakana, HalfWidthAlphanumeric, FullWidthAlphanumeric, HalfWidthKatakana }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Annotation { FullWidth, HalfWidth, PlatformDependent, OldKanji, Name, Company, ProperNoun, Date, Other(String) }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item { pub text: String, pub annotation: Option<Annotation> }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ToUi {
    /// Show (or replace) the candidate window. `anchor` is the focused segment.
    Candidates { anchor: Rect, items: Vec<Item>, selected: usize, locale: Locale },
    /// Show (or replace) the prediction list under the composition.
    Prediction { anchor: Rect, items: Vec<Item>, selected: Option<usize>, locale: Locale },
    /// Show the input-mode HUD near the caret for about a second.
    ModeHud { anchor: Rect, mode: InputMode },
    /// Hide every panel.
    Hide,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FromUi {
    /// The user clicked a candidate (index into the last `ToUi::Candidates::items`).
    CandidateClicked { index: usize },
}

/// Largest accepted frame body, to fail fast on a corrupt stream.
pub const MAX_FRAME_LEN: u32 = 1 << 20;
```

## 関数（シグネチャのとおりに書く）
```rust
/// Writes one frame: body length as u32 little-endian, then the JSON body. Flushes.
pub fn write_frame<W: Write, T: Serialize>(w: &mut W, msg: &T) -> std::io::Result<()>;

/// Reads one frame. Returns Ok(None) on a clean EOF before the length (peer closed).
/// A length over MAX_FRAME_LEN, an EOF inside a frame, or bad JSON is an Err
/// (ErrorKind::InvalidData for the length and the JSON, UnexpectedEof for a cut frame).
pub fn read_frame<R: Read, T: for<'de> Deserialize<'de>>(r: &mut R) -> std::io::Result<Option<T>>;
```
- 長さを読むときは 4 バイトを `read` でループして読む。1 バイトも読めずに 0 が返ったら `Ok(None)`。途中で 0 なら `UnexpectedEof`。
- serde_json のエラーは `Error::new(ErrorKind::InvalidData, e)` に包む。
- ファイル先頭に `//! IPC messages between ime-bridge and the candidate UI, framed as u32 LE length + JSON.` を書く。

## テスト（`#[cfg(test)] mod tests`）
- `roundtrip_every_message`: `ToUi` の 4 種類（Candidates は items 2 件・注釈 `Some(Annotation::Other("x".into()))` を含める）と `FromUi::CandidateClicked { index: 3 }` を `Vec<u8>` に書いて読み戻し、元と等しい。
- `several_frames_in_one_stream`: 3 フレームを続けて書き、順に 3 つ読めて、4 回目は `Ok(None)`。
- `rejects_oversized_length`: 先頭 4 バイトが `MAX_FRAME_LEN + 1` の LE → `Err`、kind が `InvalidData`。
- `cut_frame_is_unexpected_eof`: 長さ 10 と本文 3 バイトだけ → kind が `UnexpectedEof`。
- `bad_json_is_invalid_data`: 長さ 3、本文 `b"{x}"` → kind が `InvalidData`。
- `works_over_unix_socket`: `UnixStream::pair()` の片方に `ToUi::Hide` を書き、もう片方で読める。
