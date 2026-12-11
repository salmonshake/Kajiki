//! IPC messages between ime-bridge and the candidate UI, framed as u32 LE length + JSON.

use std::io::{Error, ErrorKind, Read, Write};

use serde::{Deserialize, Serialize};

/// Screen rectangle in points, top-left origin (y grows downward), like GPUI.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Locale {
    Ja,
    En,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputMode {
    Hiragana,
    FullWidthKatakana,
    HalfWidthAlphanumeric,
    FullWidthAlphanumeric,
    HalfWidthKatakana,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Annotation {
    FullWidth,
    HalfWidth,
    PlatformDependent,
    OldKanji,
    Name,
    Company,
    ProperNoun,
    Date,
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub text: String,
    pub annotation: Option<Annotation>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ToUi {
    /// Show (or replace) the candidate window. `anchor` is the focused segment.
    Candidates {
        anchor: Rect,
        items: Vec<Item>,
        selected: usize,
        locale: Locale,
    },
    /// Show (or replace) the prediction list under the composition.
    Prediction {
        anchor: Rect,
        items: Vec<Item>,
        selected: Option<usize>,
        locale: Locale,
    },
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

impl Rect {
    /// Converts a rectangle in AppKit screen coordinates (bottom-left origin of
    /// the primary screen, y up) to this type's top-left coordinates.
    pub fn from_appkit(x: f64, y: f64, width: f64, height: f64, primary_screen_height: f64) -> Self {
        Rect { x, y: primary_screen_height - (y + height), width, height }
    }
}

/// Largest accepted frame body, to fail fast on a corrupt stream.
pub const MAX_FRAME_LEN: u32 = 1 << 20;

/// Writes one frame: body length as u32 little-endian, then the JSON body. Flushes.
pub fn write_frame<W: Write, T: Serialize>(w: &mut W, msg: &T) -> std::io::Result<()> {
    let body = serde_json::to_vec(msg).map_err(|e| Error::new(ErrorKind::InvalidData, e))?;
    let len = u32::try_from(body.len())
        .ok()
        .filter(|&n| n <= MAX_FRAME_LEN)
        .ok_or_else(|| Error::new(ErrorKind::InvalidData, "frame exceeds MAX_FRAME_LEN"))?;
    w.write_all(&len.to_le_bytes())?;
    w.write_all(&body)?;
    w.flush()
}

/// Reads one frame. Returns Ok(None) on a clean EOF before the length (peer closed).
/// A length over MAX_FRAME_LEN, an EOF inside a frame, or bad JSON is an Err
/// (ErrorKind::InvalidData for the length and the JSON, UnexpectedEof for a cut frame).
pub fn read_frame<R: Read, T: for<'de> Deserialize<'de>>(r: &mut R) -> std::io::Result<Option<T>> {
    let mut len_buf = [0u8; 4];
    let mut read_so_far = 0;
    while read_so_far < len_buf.len() {
        match r.read(&mut len_buf[read_so_far..]) {
            Ok(0) => {
                if read_so_far == 0 {
                    return Ok(None);
                }
                return Err(Error::new(
                    ErrorKind::UnexpectedEof,
                    "unexpected EOF while reading frame length",
                ));
            }
            Ok(n) => read_so_far += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }

    let len = u32::from_le_bytes(len_buf);
    if len > MAX_FRAME_LEN {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "frame exceeds MAX_FRAME_LEN",
        ));
    }

    let mut body = vec![0u8; len as usize];
    r.read_exact(&mut body)?;

    let msg = serde_json::from_slice(&body).map_err(|e| Error::new(ErrorKind::InvalidData, e))?;
    Ok(Some(msg))
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixStream;

    use super::*;

    fn sample_rect() -> Rect {
        Rect {
            x: 12.5,
            y: 34.0,
            width: 120.0,
            height: 24.0,
        }
    }

    #[test]
    fn converts_appkit_rect() {
        // A caret on a display above a 1169-pt-high primary screen.
        let r = Rect::from_appkit(651.0, 1222.0, 1.0, 18.0, 1169.0);
        assert_eq!(r, Rect { x: 651.0, y: -71.0, width: 1.0, height: 18.0 });
        // Near the bottom of the primary screen.
        let r = Rect::from_appkit(10.0, 100.0, 1.0, 20.0, 1000.0);
        assert_eq!(r, Rect { x: 10.0, y: 880.0, width: 1.0, height: 20.0 });
    }

    #[test]
    fn roundtrip_every_message() {
        let to_ui_messages = vec![
            ToUi::Candidates {
                anchor: sample_rect(),
                items: vec![
                    Item {
                        text: "変換".into(),
                        annotation: Some(Annotation::Other("x".into())),
                    },
                    Item {
                        text: "返還".into(),
                        annotation: None,
                    },
                ],
                selected: 0,
                locale: Locale::Ja,
            },
            ToUi::Prediction {
                anchor: sample_rect(),
                items: vec![Item {
                    text: "予測".into(),
                    annotation: Some(Annotation::ProperNoun),
                }],
                selected: Some(0),
                locale: Locale::En,
            },
            ToUi::ModeHud {
                anchor: sample_rect(),
                mode: InputMode::Hiragana,
            },
            ToUi::Hide,
        ];

        for msg in to_ui_messages {
            let mut buf = Vec::new();
            write_frame(&mut buf, &msg).unwrap();
            let mut cursor = buf.as_slice();
            let decoded: Option<ToUi> = read_frame(&mut cursor).unwrap();
            assert_eq!(decoded, Some(msg));
            assert!(cursor.is_empty());
        }

        let from_ui = FromUi::CandidateClicked { index: 3 };
        let mut buf = Vec::new();
        write_frame(&mut buf, &from_ui).unwrap();
        let mut cursor = buf.as_slice();
        let decoded: Option<FromUi> = read_frame(&mut cursor).unwrap();
        assert_eq!(decoded, Some(from_ui));
        assert!(cursor.is_empty());
    }

    #[test]
    fn several_frames_in_one_stream() {
        let messages = vec![
            ToUi::ModeHud {
                anchor: sample_rect(),
                mode: InputMode::FullWidthKatakana,
            },
            ToUi::Prediction {
                anchor: sample_rect(),
                items: vec![],
                selected: None,
                locale: Locale::Ja,
            },
            ToUi::Hide,
        ];

        let mut buf = Vec::new();
        for msg in &messages {
            write_frame(&mut buf, msg).unwrap();
        }

        let mut cursor = buf.as_slice();
        for expected in messages {
            let actual: Option<ToUi> = read_frame(&mut cursor).unwrap();
            assert_eq!(actual, Some(expected));
        }
        let eof: Option<ToUi> = read_frame(&mut cursor).unwrap();
        assert_eq!(eof, None);
    }

    #[test]
    fn rejects_oversized_length() {
        let buf = (MAX_FRAME_LEN + 1).to_le_bytes();
        let mut cursor = buf.as_slice();
        let err = read_frame::<_, ToUi>(&mut cursor).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidData);
    }

    #[test]
    fn cut_frame_is_unexpected_eof() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&10u32.to_le_bytes());
        buf.extend_from_slice(b"abc");
        let mut cursor = buf.as_slice();
        let err = read_frame::<_, ToUi>(&mut cursor).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::UnexpectedEof);
    }

    #[test]
    fn bad_json_is_invalid_data() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&3u32.to_le_bytes());
        buf.extend_from_slice(b"{x}");
        let mut cursor = buf.as_slice();
        let err = read_frame::<_, ToUi>(&mut cursor).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidData);
    }

    #[test]
    fn works_over_unix_socket() {
        let (mut writer, mut reader) = UnixStream::pair().unwrap();
        write_frame(&mut writer, &ToUi::Hide).unwrap();
        drop(writer);

        let decoded: Option<ToUi> = read_frame(&mut reader).unwrap();
        assert_eq!(decoded, Some(ToUi::Hide));

        let eof: Option<ToUi> = read_frame(&mut reader).unwrap();
        assert_eq!(eof, None);
    }
}
