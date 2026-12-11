use std::cell::RefCell;
use std::collections::HashMap;

use super::*;

pub(crate) struct Fake {
    table: HashMap<String, Conversion>,
    pub(crate) learned: RefCell<Vec<String>>,
}

impl Converter for Fake {
    fn convert(&self, reading: &str) -> Conversion {
        self.table.get(reading).cloned().unwrap_or_default()
    }

    fn learn(&self, c: &Candidate) {
        self.learned.borrow_mut().push(c.surface.clone());
    }
}

/// `segs`: (segment reading, surfaces). Builds segments with char offsets, and
/// whole candidates = the first surfaces joined (one candidate).
fn conv(reading: &str, segs: &[(&str, &[&str])]) -> Conversion {
    let mut offset = 0;
    let mut segments = Vec::with_capacity(segs.len());
    let mut whole_surface = String::new();
    for &(seg_reading, surfaces) in segs {
        let len = seg_reading.chars().count();
        let begin = offset;
        let end = offset + len;
        offset = end;
        if let Some(&first) = surfaces.first() {
            whole_surface.push_str(first);
        }
        let candidates = surfaces
            .iter()
            .enumerate()
            .map(|(i, &s)| Candidate::new(s, seg_reading, i as i32, CandidateSource::Conversion))
            .collect();
        segments.push(ime_core::Segment {
            begin,
            end,
            reading: seg_reading.to_string(),
            candidates,
        });
    }
    let candidates = if whole_surface.is_empty() {
        Vec::new()
    } else {
        vec![Candidate::new(
            whole_surface,
            reading,
            0,
            CandidateSource::Conversion,
        )]
    };
    Conversion {
        reading: reading.to_string(),
        candidates,
        segments,
    }
}

pub(crate) fn fake() -> Fake {
    let mut table = HashMap::new();
    let mut add = |reading: &str, segs: &[(&str, &[&str])]| {
        table.insert(reading.to_string(), conv(reading, segs));
    };
    add("きしゃ", &[("きしゃ", &["記者", "汽車", "帰社"])]);
    add(
        "きしゃにのる",
        &[("きしゃに", &["記者に", "汽車に"]), ("のる", &["乗る", "載る"])],
    );
    add("きしゃに", &[("きしゃに", &["記者に", "汽車に"])]);
    add("のる", &[("のる", &["乗る", "載る"])]);
    add("にのる", &[("にのる", &["に乗る", "に載る"])]);
    add("きし", &[("きし", &["岸", "騎士"])]);
    add("ゃにのる", &[("ゃにのる", &["ゃに乗る"])]);
    Fake {
        table,
        learned: RefCell::new(Vec::new()),
    }
}

fn press(s: &mut Session<Fake>, keys: &[Key]) -> Response {
    let mut resp = Response::default();
    for &key in keys {
        resp = s.handle(key);
    }
    resp
}

fn type_str(s: &mut Session<Fake>, text: &str) -> Response {
    let mut resp = Response::default();
    for c in text.chars() {
        resp = s.handle(Key::Char(c));
    }
    resp
}

#[test]
fn typing_shows_kana_preedit() {
    let mut s = Session::new(fake());
    let resp = type_str(&mut s, "kisha");
    assert!(resp.handled);
    assert_eq!(resp.preedit.text(), "きしゃ");
    assert_eq!(resp.preedit.parts.len(), 1);
    assert_eq!(resp.preedit.parts[0].style, SegmentStyle::Input);
    assert!(resp.candidates.is_none());
}

#[test]
fn pending_romaji_is_shown() {
    let mut s = Session::new(fake());
    let resp = type_str(&mut s, "ky");
    assert_eq!(resp.preedit.text(), "ky");
}

#[test]
fn enter_commits_kana() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kisha");
    let resp = s.handle(Key::Enter);
    assert!(resp.handled);
    assert_eq!(resp.commit, Some("きしゃ".to_string()));
    assert!(resp.preedit.is_empty());
}

#[test]
fn backspace_to_empty() {
    let mut s = Session::new(fake());
    type_str(&mut s, "ka");
    let resp = s.handle(Key::Backspace);
    assert!(resp.handled);
    assert!(resp.preedit.is_empty());

    let resp2 = s.handle(Key::Backspace);
    assert!(!resp2.handled);
}

#[test]
fn escape_discards() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kisha");
    let resp = s.handle(Key::Escape);
    assert!(resp.handled);
    assert_eq!(resp.commit, None);
    assert!(resp.preedit.is_empty());
}

#[test]
fn space_converts() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kisha");
    let resp = s.handle(Key::Space);
    assert!(resp.handled);
    assert_eq!(resp.preedit.text(), "記者");
    assert_eq!(resp.preedit.parts.len(), 1);
    assert_eq!(resp.preedit.parts[0].style, SegmentStyle::Focused);
    assert!(resp.candidates.is_none());
}

#[test]
fn two_segments() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kishaninoru");
    let resp = s.handle(Key::Space);
    assert_eq!(
        resp.preedit.parts,
        vec![
            PreeditPart {
                text: "記者に".to_string(),
                style: SegmentStyle::Focused,
            },
            PreeditPart {
                text: "乗る".to_string(),
                style: SegmentStyle::Converted,
            },
        ]
    );
}

#[test]
fn enter_in_conversion_commits_and_learns() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kishaninoru");
    s.handle(Key::Space);
    let resp = s.handle(Key::Enter);
    assert!(resp.handled);
    assert_eq!(resp.commit, Some("記者に乗る".to_string()));
    assert!(resp.preedit.is_empty());
    assert_eq!(*s.converter.learned.borrow(), vec!["記者に", "乗る"]);
}

#[test]
fn unknown_reading_falls_back_to_hiragana() {
    let mut c = Composer::new();
    for ch in "zzz".chars() {
        c.push(ch);
    }
    let expected = c.finish();

    let mut s = Session::new(fake());
    type_str(&mut s, "zzz");
    let resp = s.handle(Key::Space);
    assert_eq!(resp.preedit.parts.len(), 1);
    assert_eq!(resp.preedit.parts[0].text, expected);
}

#[test]
fn direct_mode_passes_everything() {
    let mut s = Session::new(fake());
    s.mode = Mode::Direct;
    let resp = s.handle(Key::Char('a'));
    assert!(!resp.handled);
}

#[test]
fn keys_on_empty_are_not_handled() {
    let mut s = Session::new(fake());
    for key in [Key::Enter, Key::Space, Key::Backspace, Key::Left] {
        let resp = press(&mut s, &[key]);
        assert!(!resp.handled, "{key:?} should not be handled on empty");
    }
}

#[test]
fn focus_utf16_points_at_focused_part() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kishaninoru");
    let resp = s.handle(Key::Space);
    assert_eq!(resp.preedit.focus_utf16(), 0);

    assert_eq!(Preedit { parts: vec![] }.focus_utf16(), 0);

    let p = Preedit {
        parts: vec![
            PreeditPart {
                text: "𠮟".to_string(),
                style: SegmentStyle::Converted,
            },
            PreeditPart {
                text: "る".to_string(),
                style: SegmentStyle::Focused,
            },
        ],
    };
    assert_eq!(p.focus_utf16(), 2);
}
