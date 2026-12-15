use std::cell::Cell;
use std::cell::RefCell;
use std::collections::HashMap;

use ime_core::{Punctuation, SlashKey};

use super::*;

/// (full reading, initial lengths, final lengths) of a boundary edit.
pub(crate) type BoundaryEdit = (String, Vec<usize>, Vec<usize>);

pub(crate) struct Fake {
    table: HashMap<String, Conversion>,
    pred: HashMap<String, Vec<String>>,
    next_pred: HashMap<String, Vec<String>>,
    typos: HashMap<String, Vec<Candidate>>,
    typo_calls: Cell<usize>,
    convert_calls: Cell<usize>,
    predict_calls: Cell<usize>,
    pub(crate) learned: RefCell<Vec<String>>,
    pub(crate) learned_bigrams: RefCell<Vec<(String, String)>>,
    pub(crate) boundary_edits: RefCell<Vec<BoundaryEdit>>,
}

impl Converter for Fake {
    fn convert(&self, reading: &str) -> Conversion {
        self.convert_calls.set(self.convert_calls.get() + 1);
        self.table.get(reading).cloned().unwrap_or_default()
    }

    fn learn(&self, c: &Candidate) {
        self.learned.borrow_mut().push(c.surface.clone());
    }

    fn learn_boundaries(&self, reading: &str, initial_lengths: &[usize], final_lengths: &[usize]) {
        self.boundary_edits.borrow_mut().push((
            reading.to_string(),
            initial_lengths.to_vec(),
            final_lengths.to_vec(),
        ));
    }

    fn predict(&self, prefix: &str, limit: usize) -> Vec<Candidate> {
        self.predict_calls.set(self.predict_calls.get() + 1);
        self.pred
            .get(prefix)
            .map(|surfaces| {
                surfaces
                    .iter()
                    .take(limit)
                    .map(|s| Candidate::new(s, prefix, 0, CandidateSource::Conversion))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn predict_next(&self, prev_surface: &str, limit: usize) -> Vec<Candidate> {
        self.next_pred
            .get(prev_surface)
            .map(|surfaces| {
                surfaces
                    .iter()
                    .take(limit)
                    .map(|s| Candidate::new(s, prev_surface, 0, CandidateSource::Conversion))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn learn_next_word(&self, prev_surface: &str, next_surface: &str) {
        self.learned_bigrams
            .borrow_mut()
            .push((prev_surface.to_string(), next_surface.to_string()));
    }

    fn correct_typos(
        &self,
        raw_keys: &str,
        _romaji_config: RomajiConfig,
        limit: usize,
    ) -> Vec<Candidate> {
        self.typo_calls.set(self.typo_calls.get() + 1);
        self.typos
            .get(raw_keys)
            .map(|candidates| candidates.iter().take(limit).cloned().collect())
            .unwrap_or_default()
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
        &[
            ("きしゃに", &["記者に", "汽車に"]),
            ("のる", &["乗る", "載る"]),
        ],
    );
    add("きしゃに", &[("きしゃに", &["記者に", "汽車に"])]);
    add("のる", &[("のる", &["乗る", "載る"])]);
    add("にのる", &[("にのる", &["に乗る", "に載る"])]);
    add("きし", &[("きし", &["岸", "騎士"])]);
    add("ゃにのる", &[("ゃにのる", &["ゃに乗る"])]);
    let mut pred = HashMap::new();
    pred.insert(
        "きし".to_string(),
        vec!["記者会見".to_string(), "岸辺".to_string()],
    );
    pred.insert("きしゃ".to_string(), vec!["記者会見".to_string()]);
    Fake {
        table,
        pred,
        next_pred: HashMap::new(),
        typos: HashMap::new(),
        typo_calls: Cell::new(0),
        convert_calls: Cell::new(0),
        predict_calls: Cell::new(0),
        learned: RefCell::new(Vec::new()),
        learned_bigrams: RefCell::new(Vec::new()),
        boundary_edits: RefCell::new(Vec::new()),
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
    // The window opens on the first Space, at the top candidate.
    let view = resp.candidates.expect("window opens on the first Space");
    assert_eq!(view.selected, 0);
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
fn a_secret_split_over_segments_is_not_learned() {
    // Neither "12" nor "34" looks secret alone; the commit "1234" does.
    let mut converter = fake();
    converter.table.insert(
        "きしゃにのる".to_string(),
        conv("きしゃにのる", &[("きしゃに", &["12"]), ("のる", &["34"])]),
    );
    let mut s = Session::new(converter);
    type_str(&mut s, "kishaninoru");
    s.handle(Key::Space);
    let resp = s.handle(Key::Enter);
    assert_eq!(resp.commit, Some("1234".to_string()));
    assert!(s.converter.learned.borrow().is_empty());
    assert!(s.converter.learned_bigrams.borrow().is_empty());
    assert!(s.converter.boundary_edits.borrow().is_empty());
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

#[test]
fn second_space_opens_window_at_second_candidate() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kisha");
    let resp = press(&mut s, &[Key::Space, Key::Space]);
    let view = resp.candidates.expect("candidate window should be open");
    assert_eq!(view.selected, 1);
    let surfaces: Vec<&str> = view.items.iter().map(|c| c.surface.as_str()).collect();
    assert_eq!(surfaces, vec!["記者", "汽車", "帰社"]);
    assert_eq!(resp.preedit.text(), "汽車");
}

#[test]
fn space_wraps_around() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kisha");
    let resp = press(&mut s, &[Key::Space, Key::Space, Key::Space, Key::Space]);
    let view = resp.candidates.expect("candidate window should be open");
    assert_eq!(view.selected, 0);
}

#[test]
fn up_moves_back_and_wraps() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kisha");
    press(&mut s, &[Key::Space, Key::Space]);
    let resp1 = s.handle(Key::Up);
    assert_eq!(resp1.candidates.unwrap().selected, 0);
    let resp2 = s.handle(Key::Up);
    assert_eq!(resp2.candidates.unwrap().selected, 2);
}

#[test]
fn digit_selects_and_commits_last_segment() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kisha");
    let resp = press(&mut s, &[Key::Space, Key::Space, Key::Char('3')]);
    assert_eq!(resp.commit, Some("帰社".to_string()));
    assert_eq!(*s.converter.learned.borrow(), vec!["帰社"]);
    assert!(resp.preedit.is_empty());
}

#[test]
fn digit_moves_to_next_segment() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kishaninoru");
    let resp = press(&mut s, &[Key::Space, Key::Space, Key::Char('2')]);
    assert_eq!(resp.commit, None);
    assert_eq!(
        resp.preedit.parts,
        vec![
            PreeditPart {
                text: "汽車に".to_string(),
                style: SegmentStyle::Converted,
            },
            PreeditPart {
                text: "乗る".to_string(),
                style: SegmentStyle::Focused,
            },
        ]
    );
    assert!(resp.candidates.is_none());
}

#[test]
fn digit_out_of_page_is_ignored() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kisha");
    let resp = press(&mut s, &[Key::Space, Key::Space, Key::Char('7')]);
    assert!(resp.handled);
    assert_eq!(resp.candidates.unwrap().selected, 1);
}

#[test]
fn left_right_move_focus() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kishaninoru");
    let resp1 = press(&mut s, &[Key::Space, Key::Right]);
    assert_eq!(resp1.preedit.parts[1].style, SegmentStyle::Focused);

    let resp2 = s.handle(Key::Right);
    assert_eq!(resp2.preedit.parts[1].style, SegmentStyle::Focused);

    let resp3 = s.handle(Key::Left);
    assert_eq!(resp3.preedit.parts[0].style, SegmentStyle::Focused);
}

#[test]
fn escape_closes_window_then_cancels() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kisha");
    let resp1 = press(&mut s, &[Key::Space, Key::Space, Key::Escape]);
    assert!(resp1.candidates.is_none());
    assert_eq!(resp1.preedit.text(), "汽車");

    let resp2 = s.handle(Key::Escape);
    assert_eq!(
        resp2.preedit.parts,
        vec![PreeditPart {
            text: "きしゃ".to_string(),
            style: SegmentStyle::Input,
        }]
    );
}

#[test]
fn typing_commits_conversion() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kisha");
    let resp = press(&mut s, &[Key::Space, Key::Char('a')]);
    assert_eq!(resp.commit, Some("記者".to_string()));
    assert_eq!(
        resp.preedit.parts,
        vec![PreeditPart {
            text: "あ".to_string(),
            style: SegmentStyle::Input,
        }]
    );
}

#[test]
fn digit_with_closed_window_commits_and_types() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kisha");
    // Close the window (Escape), then a digit is plain text again.
    let resp = press(&mut s, &[Key::Space, Key::Escape, Key::Char('1')]);
    assert_eq!(resp.commit, Some("記者".to_string()));
    assert_eq!(resp.preedit.text(), "1");
}

#[test]
fn digit_right_after_conversion_picks_a_candidate() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kisha");
    let resp = press(&mut s, &[Key::Space, Key::Char('2')]);
    assert_eq!(resp.commit, Some("汽車".to_string()));
    assert!(resp.preedit.is_empty());
}

#[test]
fn select_candidate_by_click() {
    let mut s = Session::new(fake());
    assert!(!s.select_candidate(0).handled);

    type_str(&mut s, "kisha");
    press(&mut s, &[Key::Space, Key::Space]);
    let resp = s.select_candidate(2);
    assert_eq!(resp.commit, Some("帰社".to_string()));
}

#[test]
fn shift_left_shrinks_focused_segment() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kishaninoru");
    let resp = press(&mut s, &[Key::Space, Key::ShiftLeft]);
    assert_eq!(
        resp.preedit.parts,
        vec![
            PreeditPart {
                text: "記者".to_string(),
                style: SegmentStyle::Focused,
            },
            PreeditPart {
                text: "に乗る".to_string(),
                style: SegmentStyle::Converted,
            },
        ]
    );

    let resp2 = press(&mut s, &[Key::Space, Key::Space]);
    let view = resp2.candidates.expect("candidate window should be open");
    let surfaces: Vec<&str> = view.items.iter().map(|c| c.surface.as_str()).collect();
    assert_eq!(surfaces, vec!["記者", "汽車", "帰社"]);
}

#[test]
fn shift_right_extends_back() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kishaninoru");
    press(&mut s, &[Key::Space, Key::ShiftLeft]);
    let resp = s.handle(Key::ShiftRight);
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
fn shift_left_until_one_char() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kisha");
    let resp1 = press(&mut s, &[Key::Space, Key::ShiftLeft]);
    assert_eq!(
        resp1.preedit.parts,
        vec![
            PreeditPart {
                text: "岸".to_string(),
                style: SegmentStyle::Focused,
            },
            PreeditPart {
                text: "ゃ".to_string(),
                style: SegmentStyle::Converted,
            },
        ]
    );

    let resp2 = s.handle(Key::ShiftLeft);
    assert_eq!(
        resp2.preedit.parts,
        vec![
            PreeditPart {
                text: "き".to_string(),
                style: SegmentStyle::Focused,
            },
            PreeditPart {
                text: "しゃ".to_string(),
                style: SegmentStyle::Converted,
            },
        ]
    );

    let resp3 = s.handle(Key::ShiftLeft);
    assert!(resp3.handled);
    assert_eq!(resp3.preedit.parts, resp2.preedit.parts);
}

#[test]
fn shift_right_on_last_segment_is_noop() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kisha");
    let before = s.handle(Key::Space);
    let after = s.handle(Key::ShiftRight);
    assert!(after.handled);
    assert_eq!(after.preedit.parts, before.preedit.parts);
}

#[test]
fn shift_closes_window() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kishaninoru");
    let resp = press(&mut s, &[Key::Space, Key::Space, Key::ShiftLeft]);
    assert!(resp.candidates.is_none());
}

#[test]
fn resize_and_enter_learns_boundaries() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kishaninoru");
    press(&mut s, &[Key::Space, Key::ShiftLeft]);
    let resp = s.handle(Key::Enter);
    assert_eq!(resp.commit, Some("記者に乗る".to_string()));
    assert_eq!(
        *s.converter.boundary_edits.borrow(),
        vec![("きしゃにのる".to_string(), vec![4, 2], vec![3, 3])]
    );
    // The per-segment learning still happens.
    assert_eq!(*s.converter.learned.borrow(), vec!["記者", "に乗る"]);
}

#[test]
fn commit_without_resize_does_not_learn_boundaries() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kishaninoru");
    let resp = press(&mut s, &[Key::Space, Key::Enter]);
    assert_eq!(resp.commit, Some("記者に乗る".to_string()));
    assert!(s.converter.boundary_edits.borrow().is_empty());
}

#[test]
fn resize_back_to_original_does_not_learn_boundaries() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kishaninoru");
    press(
        &mut s,
        &[Key::Space, Key::ShiftLeft, Key::ShiftRight, Key::Enter],
    );
    assert!(s.converter.boundary_edits.borrow().is_empty());
}

#[test]
fn resize_cancelled_with_escape_does_not_learn_boundaries() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kishaninoru");
    press(&mut s, &[Key::Space, Key::ShiftLeft]);
    let resp = s.handle(Key::Escape);
    assert_eq!(resp.commit, None);
    assert!(s.converter.boundary_edits.borrow().is_empty());
}

#[test]
fn resize_respects_learning_disabled_and_secret_mode() {
    let mut s = Session::with_settings(
        fake(),
        Settings {
            learning_enabled: false,
            ..Settings::default()
        },
    );
    type_str(&mut s, "kishaninoru");
    press(&mut s, &[Key::Space, Key::ShiftLeft, Key::Enter]);
    assert!(s.converter.boundary_edits.borrow().is_empty());

    let mut s = Session::new(fake());
    s.set_secret_mode(true);
    type_str(&mut s, "kishaninoru");
    press(&mut s, &[Key::Space, Key::ShiftLeft, Key::Enter]);
    assert!(s.converter.boundary_edits.borrow().is_empty());
}

#[test]
fn resize_then_type_char_learns_boundaries() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kishaninoru");
    press(&mut s, &[Key::Space, Key::ShiftLeft]);
    let resp = s.handle(Key::Char('k'));
    assert_eq!(resp.commit, Some("記者に乗る".to_string()));
    assert_eq!(
        *s.converter.boundary_edits.borrow(),
        vec![("きしゃにのる".to_string(), vec![4, 2], vec![3, 3])]
    );
}

#[test]
fn eisu_commits_and_switches_to_direct() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kisha");
    let resp = s.handle(Key::Eisu);
    assert!(resp.handled);
    assert_eq!(resp.commit, Some("きしゃ".to_string()));
    assert_eq!(resp.mode_changed, Some(Mode::Direct));
    assert_eq!(s.mode(), Mode::Direct);

    let resp2 = s.handle(Key::Char('a'));
    assert!(!resp2.handled);
}

#[test]
fn kana_switches_back() {
    let mut s = Session::new(fake());
    s.mode = Mode::Direct;
    let resp = s.handle(Key::Kana);
    assert!(resp.handled);
    assert_eq!(resp.mode_changed, Some(Mode::Hiragana));
    assert_eq!(s.mode(), Mode::Hiragana);

    let resp2 = type_str(&mut s, "ka");
    assert_eq!(resp2.preedit.text(), "か");
}

#[test]
fn kana_keeps_composition() {
    let mut s = Session::new(fake());
    type_str(&mut s, "ka");
    let resp = s.handle(Key::Kana);
    assert!(resp.handled);
    assert_eq!(resp.preedit.text(), "か");
    assert_eq!(resp.mode_changed, Some(Mode::Hiragana));
}

#[test]
fn eisu_in_direct_reports_mode() {
    let mut s = Session::new(fake());
    s.mode = Mode::Direct;
    let resp = s.handle(Key::Eisu);
    assert!(resp.handled);
    assert_eq!(resp.mode_changed, Some(Mode::Direct));
    assert_eq!(resp.commit, None);
}

#[test]
fn predictions_appear_from_two_chars() {
    let mut s = Session::new(fake());
    let resp1 = type_str(&mut s, "ki");
    assert!(resp1.predictions.is_none());

    let resp2 = type_str(&mut s, "shi");
    let pred = resp2.predictions.expect("predictions should appear");
    let surfaces: Vec<&str> = pred.items.iter().map(|c| c.surface.as_str()).collect();
    // Completions first, then the conversion of the input ("きし" → 岸).
    assert_eq!(surfaces, vec!["記者会見", "岸辺", "岸"]);
    assert_eq!(pred.selected, None);
    assert_eq!(resp2.preedit.text(), "きし");
}

#[test]
fn tab_cycles_predictions() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kishi");

    let resp1 = s.handle(Key::Tab);
    assert!(resp1.handled);
    assert_eq!(resp1.predictions.as_ref().unwrap().selected, Some(0));
    assert_eq!(
        resp1.preedit.parts,
        vec![PreeditPart {
            text: "記者会見".to_string(),
            style: SegmentStyle::Focused,
        }]
    );

    let resp2 = s.handle(Key::Tab);
    assert_eq!(resp2.predictions.as_ref().unwrap().selected, Some(1));

    // Three items now (two completions and the conversion), then it wraps.
    let resp3 = s.handle(Key::Tab);
    assert_eq!(resp3.predictions.as_ref().unwrap().selected, Some(2));
    let resp4 = s.handle(Key::Tab);
    assert_eq!(resp4.predictions.as_ref().unwrap().selected, Some(0));
}

#[test]
fn up_steps_back_to_input() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kishi");
    s.handle(Key::Tab);
    let resp = s.handle(Key::Up);
    assert_eq!(resp.predictions.as_ref().unwrap().selected, None);
    assert_eq!(
        resp.preedit.parts,
        vec![PreeditPart {
            text: "きし".to_string(),
            style: SegmentStyle::Input,
        }]
    );
}

#[test]
fn enter_commits_prediction_and_learns() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kishi");
    let resp = press(&mut s, &[Key::Tab, Key::Enter]);
    assert_eq!(resp.commit, Some("記者会見".to_string()));
    assert_eq!(*s.converter.learned.borrow(), vec!["記者会見"]);
    assert!(resp.preedit.is_empty());
    assert!(resp.predictions.is_none());
}

#[test]
fn escape_unselects_then_discards() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kishi");
    let resp1 = press(&mut s, &[Key::Tab, Key::Escape]);
    assert_eq!(resp1.predictions.as_ref().unwrap().selected, None);
    assert_eq!(resp1.preedit.text(), "きし");

    let resp2 = s.handle(Key::Escape);
    assert!(resp2.preedit.is_empty());
}

#[test]
fn typing_refreshes_predictions() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kishi");
    s.handle(Key::Tab);
    let resp = type_str(&mut s, "xya");
    let pred = resp.predictions.expect("predictions should refresh");
    assert_eq!(pred.selected, None);
    let surfaces: Vec<&str> = pred.items.iter().map(|c| c.surface.as_str()).collect();
    assert_eq!(surfaces, vec!["記者会見", "記者"]);
}

#[test]
fn space_still_converts() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kisha");
    let resp = s.handle(Key::Space);
    assert!(resp.predictions.is_none());
    assert_eq!(resp.preedit.text(), "記者");
}

#[test]
fn tab_on_empty_passes_through() {
    let mut s = Session::new(fake());
    let resp = s.handle(Key::Tab);
    assert!(!resp.handled);
}

#[test]
fn enter_without_selection_commits_kana() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kishi");
    let resp = s.handle(Key::Enter);
    assert_eq!(resp.commit, Some("きし".to_string()));
}

#[test]
fn pending_romaji_keeps_predictions() {
    let mut s = Session::new(fake());
    // "kishik": the trailing "k" is still romaji, so predictions stay those of "きし".
    let resp = type_str(&mut s, "kishik");
    assert_eq!(resp.preedit.text(), "きしk");
    let view = resp
        .predictions
        .expect("predictions stay while romaji is pending");
    assert_eq!(
        view.items
            .iter()
            .map(|c| c.surface.as_str())
            .collect::<Vec<_>>(),
        ["記者会見", "岸辺", "岸"]
    );
}

#[test]
fn long_input_shows_its_conversion() {
    let mut s = Session::new(fake());
    // No completion starts with "きしゃにのる", but its conversion is offered
    // first, so the panel stays up and Tab + Enter commits it.
    let resp = type_str(&mut s, "kishaninoru");
    let view = resp.predictions.expect("the conversion keeps the panel up");
    assert_eq!(
        view.items
            .iter()
            .map(|c| c.surface.as_str())
            .collect::<Vec<_>>(),
        ["記者に乗る"]
    );
    let resp = press(&mut s, &[Key::Tab, Key::Enter]);
    assert_eq!(resp.commit, Some("記者に乗る".to_string()));
}

fn many_predictions_fake() -> Fake {
    let mut c = fake();
    c.pred.insert(
        "きし".to_string(),
        (0..12).map(|i| format!("候補{i}")).collect(),
    );
    c
}

#[test]
fn punctuation_and_slash_settings_apply() {
    let settings = Settings {
        punctuation: Punctuation::CommaPeriod,
        slash_key: SlashKey::Slash,
        ..Settings::default()
    };
    let mut s = Session::with_settings(fake(), settings);
    let resp = type_str(&mut s, ",./");
    assert!(resp.handled);
    assert_eq!(resp.preedit.text(), "，．／");
    assert_eq!(s.settings(), settings);
}

#[test]
fn punctuation_and_slash_can_change_while_composing() {
    let mut s = Session::new(fake());
    let resp = type_str(&mut s, ",");
    assert_eq!(resp.preedit.text(), "、");

    s.set_settings(Settings {
        punctuation: Punctuation::CommaPeriod,
        slash_key: SlashKey::Slash,
        ..Settings::default()
    });
    let resp = type_str(&mut s, "./");
    assert_eq!(resp.preedit.text(), "、．／");
}

#[test]
fn yen_key_in_direct_mode() {
    let mut s = Session::with_settings(
        fake(),
        Settings {
            yen_key: YenKey::Yen,
            ..Settings::default()
        },
    );
    s.mode = Mode::Direct;
    let resp = s.handle(Key::Yen);
    assert!(!resp.handled);
    assert_eq!(resp.commit, None);

    let mut s = Session::with_settings(
        fake(),
        Settings {
            yen_key: YenKey::Backslash,
            ..Settings::default()
        },
    );
    s.mode = Mode::Direct;
    let resp = s.handle(Key::Yen);
    assert!(resp.handled);
    assert_eq!(resp.commit, Some("\\".to_string()));
}

#[test]
fn yen_key_in_hiragana_mode() {
    let mut s = Session::with_settings(
        fake(),
        Settings {
            yen_key: YenKey::Yen,
            ..Settings::default()
        },
    );
    let resp = s.handle(Key::Yen);
    assert!(resp.handled);
    assert_eq!(resp.preedit.text(), "¥");

    let mut s = Session::with_settings(
        fake(),
        Settings {
            yen_key: YenKey::Backslash,
            ..Settings::default()
        },
    );
    let resp = s.handle(Key::Yen);
    assert!(resp.handled);
    assert_eq!(resp.preedit.text(), "\\");
}

#[test]
fn space_halfwidth_setting() {
    // The default passes Space to the client when nothing is being typed.
    let mut s = Session::new(fake());
    let resp = s.handle(Key::Space);
    assert!(!resp.handled);

    let settings = Settings {
        space_halfwidth: false,
        ..Settings::default()
    };
    let mut s = Session::with_settings(fake(), settings);
    let resp = s.handle(Key::Space);
    assert!(resp.handled);
    assert_eq!(resp.commit, Some("\u{3000}".to_string()));
    assert!(resp.preedit.is_empty());

    s.mode = Mode::Direct;
    let resp = s.handle(Key::Space);
    assert!(!resp.handled);

    // While composing, Space still starts the conversion.
    let mut s = Session::with_settings(fake(), settings);
    type_str(&mut s, "kisha");
    let resp = s.handle(Key::Space);
    assert!(resp.handled);
    assert_eq!(resp.preedit.text(), "記者");
    assert!(resp.candidates.is_some());
}

#[test]
fn prediction_disabled_suppresses_predictions() {
    let mut s = Session::with_settings(
        fake(),
        Settings {
            prediction_enabled: false,
            ..Settings::default()
        },
    );
    let resp = type_str(&mut s, "kishi");
    assert!(resp.predictions.is_none());
    assert_eq!(resp.preedit.text(), "きし");

    // Turning it off while composing clears the visible predictions.
    let mut s = Session::new(fake());
    let resp = type_str(&mut s, "kishi");
    assert!(resp.predictions.is_some());
    s.set_settings(Settings {
        prediction_enabled: false,
        ..Settings::default()
    });
    let resp = s.handle(Key::Tab);
    assert!(resp.handled);
    assert!(resp.predictions.is_none());
}

#[test]
fn prediction_min_chars_setting() {
    let mut s = Session::with_settings(
        fake(),
        Settings {
            prediction_min_chars: 2,
            ..Settings::default()
        },
    );
    let resp = type_str(&mut s, "ki");
    assert!(resp.predictions.is_none());
    let resp = type_str(&mut s, "shi");
    assert!(resp.predictions.is_some());

    let mut s = Session::with_settings(
        fake(),
        Settings {
            prediction_min_chars: 3,
            ..Settings::default()
        },
    );
    let resp = type_str(&mut s, "kishi");
    assert!(resp.predictions.is_none());
    let resp = type_str(&mut s, "xya");
    let pred = resp
        .predictions
        .expect("predictions should appear at 3 chars");
    assert_eq!(resp.preedit.text(), "きしゃ");
    let surfaces: Vec<&str> = pred.items.iter().map(|c| c.surface.as_str()).collect();
    assert_eq!(surfaces, vec!["記者会見", "記者"]);
}

#[test]
fn prediction_count_setting_limits_items() {
    let mut s = Session::with_settings(
        many_predictions_fake(),
        Settings {
            prediction_count: 3,
            ..Settings::default()
        },
    );
    let resp = type_str(&mut s, "kishi");
    let pred = resp.predictions.expect("predictions should appear");
    let surfaces: Vec<&str> = pred.items.iter().map(|c| c.surface.as_str()).collect();
    assert_eq!(surfaces, vec!["候補0", "候補1", "候補2"]);

    s.set_settings(Settings {
        prediction_count: 9,
        ..Settings::default()
    });
    let resp = s.handle(Key::Tab);
    let pred = resp.predictions.expect("predictions should be recomputed");
    assert_eq!(pred.items.len(), 9);
    let surfaces: Vec<&str> = pred.items.iter().map(|c| c.surface.as_str()).collect();
    assert_eq!(
        surfaces,
        vec![
            "候補0", "候補1", "候補2", "候補3", "候補4", "候補5", "候補6", "候補7", "候補8"
        ]
    );
}

#[test]
fn unchanged_reading_reuses_prediction_cache() {
    let mut s = Session::new(fake());
    let before = type_str(&mut s, "kishi")
        .predictions
        .expect("predictions should appear");
    s.converter.convert_calls.set(0);
    s.converter.predict_calls.set(0);

    // The trailing "k" is still romaji, so the reading stays "きし".
    let resp = s.handle(Key::Char('k'));
    assert_eq!(resp.preedit.text(), "きしk");
    let after = resp
        .predictions
        .expect("predictions stay while the reading is unchanged");
    assert_eq!(after, before);
    assert_eq!(s.converter.convert_calls.get(), 0);
    assert_eq!(s.converter.predict_calls.get(), 0);
}

#[test]
fn changed_reading_refreshes_prediction_cache() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kishik");
    s.converter.convert_calls.set(0);
    s.converter.predict_calls.set(0);

    // "k" + "a" completes "か", so the reading changes from "きし" to "きしか".
    let resp = s.handle(Key::Char('a'));
    assert_eq!(resp.preedit.text(), "きしか");
    assert_eq!(s.converter.convert_calls.get(), 1);
    assert_eq!(s.converter.predict_calls.get(), 1);
}

#[test]
fn set_settings_invalidates_prediction_cache() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kishi");
    // Change what the converter answers without touching the composition.
    s.converter
        .pred
        .insert("きし".to_string(), vec!["新しい候補".to_string()]);

    s.set_settings(Settings {
        punctuation: Punctuation::CommaPeriod,
        ..Settings::default()
    });
    let resp = s.handle(Key::Tab);
    let pred = resp
        .predictions
        .expect("predictions should be recomputed after set_settings");
    assert_eq!(
        pred.items
            .iter()
            .map(|c| c.surface.as_str())
            .collect::<Vec<_>>(),
        vec!["新しい候補", "岸"]
    );
}

#[test]
fn leaving_composing_invalidates_prediction_cache() {
    // Backspace down to the empty state.
    let mut s = Session::with_settings(
        fake(),
        Settings {
            prediction_min_chars: 1,
            ..Settings::default()
        },
    );
    type_str(&mut s, "kishi");
    assert!(s.pred_cache.is_some());
    for _ in 0..5 {
        s.handle(Key::Backspace);
    }
    assert!(matches!(s.state, State::Empty));
    assert!(s.pred_cache.is_none());

    // Escape discards the composition.
    let mut s = Session::new(fake());
    type_str(&mut s, "kishi");
    assert!(s.pred_cache.is_some());
    s.handle(Key::Escape);
    assert!(matches!(s.state, State::Empty));
    assert!(s.pred_cache.is_none());

    // Enter commits the kana.
    let mut s = Session::new(fake());
    type_str(&mut s, "kishi");
    assert!(s.pred_cache.is_some());
    s.handle(Key::Enter);
    assert!(matches!(s.state, State::Empty));
    assert!(s.pred_cache.is_none());

    // Space starts the conversion.
    let mut s = Session::new(fake());
    type_str(&mut s, "kishi");
    assert!(s.pred_cache.is_some());
    s.handle(Key::Space);
    assert!(matches!(s.state, State::Converting(_)));
    assert!(s.pred_cache.is_none());
}

#[test]
fn arc_forwards_convert_best() {
    let inner: std::sync::Arc<Fake> = std::sync::Arc::from(Box::new(fake()));
    let best = Converter::convert_best(&inner, "きし");
    assert_eq!(best.map(|c| c.surface), Some("岸".to_string()));
    assert_eq!(inner.convert_calls.get(), 1);
}

#[test]
fn learning_disabled_does_not_learn_conversions() {
    let settings = Settings {
        learning_enabled: false,
        ..Settings::default()
    };

    // Enter in conversion.
    let mut s = Session::with_settings(fake(), settings);
    type_str(&mut s, "kishaninoru");
    s.handle(Key::Space);
    let resp = s.handle(Key::Enter);
    assert_eq!(resp.commit, Some("記者に乗る".to_string()));
    assert!(s.converter.learned.borrow().is_empty());

    // Selecting a candidate with a digit.
    let mut s = Session::with_settings(fake(), settings);
    type_str(&mut s, "kisha");
    let resp = press(&mut s, &[Key::Space]);
    let view = resp.candidates.expect("the candidate window still opens");
    assert_eq!(view.items[0].surface, "記者");
    let resp = press(&mut s, &[Key::Space, Key::Char('3')]);
    assert_eq!(resp.commit, Some("帰社".to_string()));
    assert!(s.converter.learned.borrow().is_empty());

    // commit_all.
    let mut s = Session::with_settings(fake(), settings);
    type_str(&mut s, "kisha");
    s.handle(Key::Space);
    assert_eq!(s.commit_all(), Some("記者".to_string()));
    assert!(s.converter.learned.borrow().is_empty());
}

#[test]
fn learning_disabled_does_not_learn_predictions() {
    let mut s = Session::with_settings(
        fake(),
        Settings {
            learning_enabled: false,
            ..Settings::default()
        },
    );
    let resp = type_str(&mut s, "kishi");
    assert!(resp.predictions.is_some());
    let resp = press(&mut s, &[Key::Tab, Key::Enter]);
    assert_eq!(resp.commit, Some("記者会見".to_string()));
    assert!(s.converter.learned.borrow().is_empty());
}

fn grid_settings() -> Settings {
    Settings {
        candidate_layout: ime_core::CandidateLayout::Grid,
        ..Settings::default()
    }
}

/// A fake whose conversion of "きしゃ" has `count` candidates.
fn fake_with_count(count: usize) -> Fake {
    let reading = "きしゃ";
    let surfaces: Vec<String> = (0..count).map(|i| format!("候補{i}")).collect();
    let refs: Vec<&str> = surfaces.iter().map(|s| s.as_str()).collect();
    let mut table = HashMap::new();
    table.insert(
        reading.to_string(),
        conv(reading, &[(reading, refs.as_slice())]),
    );
    Fake {
        table,
        pred: HashMap::new(),
        next_pred: HashMap::new(),
        typos: HashMap::new(),
        typo_calls: Cell::new(0),
        convert_calls: Cell::new(0),
        predict_calls: Cell::new(0),
        learned: RefCell::new(Vec::new()),
        learned_bigrams: RefCell::new(Vec::new()),
        boundary_edits: RefCell::new(Vec::new()),
    }
}

#[test]
fn grid_down_and_up_move_within_column_and_wrap() {
    let mut s = Session::with_settings(fake_with_count(10), grid_settings());
    type_str(&mut s, "kisha");
    s.handle(Key::Space);

    // Column 0: 0 -> 4 -> 8, then the last (partial) row wraps to the top.
    assert_eq!(s.handle(Key::Down).candidates.unwrap().selected, 4);
    assert_eq!(s.handle(Key::Down).candidates.unwrap().selected, 8);
    assert_eq!(s.handle(Key::Down).candidates.unwrap().selected, 0);
    // Up the same column: 0 -> 8 -> 4 -> 0.
    assert_eq!(s.handle(Key::Up).candidates.unwrap().selected, 8);
    assert_eq!(s.handle(Key::Up).candidates.unwrap().selected, 4);
    assert_eq!(s.handle(Key::Up).candidates.unwrap().selected, 0);

    // Column 2: 2 -> 6 -> 2 (there is no row below 6).
    assert_eq!(s.handle(Key::Right).candidates.unwrap().selected, 1);
    assert_eq!(s.handle(Key::Right).candidates.unwrap().selected, 2);
    assert_eq!(s.handle(Key::Up).candidates.unwrap().selected, 6);
    assert_eq!(s.handle(Key::Down).candidates.unwrap().selected, 2);
}

#[test]
fn grid_right_and_left_move_within_page() {
    let mut s = Session::with_settings(fake_with_count(10), grid_settings());
    type_str(&mut s, "kisha");
    s.handle(Key::Space);

    assert_eq!(s.handle(Key::Right).candidates.unwrap().selected, 1);
    assert_eq!(s.handle(Key::Right).candidates.unwrap().selected, 2);
    assert_eq!(s.handle(Key::Left).candidates.unwrap().selected, 1);
    assert_eq!(s.handle(Key::Left).candidates.unwrap().selected, 0);
    // The window stays open and wraps to the last candidate.
    assert_eq!(s.handle(Key::Left).candidates.unwrap().selected, 9);
}

#[test]
fn grid_page_down_and_up_step_by_page() {
    let mut s = Session::with_settings(fake_with_count(80), grid_settings());
    type_str(&mut s, "kisha");
    s.handle(Key::Space);

    // 36 candidates per page, 80 items = 3 pages: 0 -> 36 -> 72 -> 0.
    assert_eq!(s.handle(Key::PageDown).candidates.unwrap().selected, 36);
    assert_eq!(s.handle(Key::PageDown).candidates.unwrap().selected, 72);
    assert_eq!(s.handle(Key::PageDown).candidates.unwrap().selected, 0);
    assert_eq!(s.handle(Key::PageUp).candidates.unwrap().selected, 72);
    assert_eq!(s.handle(Key::PageUp).candidates.unwrap().selected, 36);
    assert_eq!(s.handle(Key::PageUp).candidates.unwrap().selected, 0);
}

#[test]
fn list_page_down_and_up_step_by_page() {
    let mut s = Session::new(fake_with_count(20));
    type_str(&mut s, "kisha");
    s.handle(Key::Space);

    // 9 candidates per page, 20 items = 3 pages: 0 -> 9 -> 18 -> 0.
    assert_eq!(s.handle(Key::PageDown).candidates.unwrap().selected, 9);
    assert_eq!(s.handle(Key::PageDown).candidates.unwrap().selected, 18);
    assert_eq!(s.handle(Key::PageDown).candidates.unwrap().selected, 0);
    assert_eq!(s.handle(Key::PageUp).candidates.unwrap().selected, 18);
    assert_eq!(s.handle(Key::PageUp).candidates.unwrap().selected, 9);
    assert_eq!(s.handle(Key::PageUp).candidates.unwrap().selected, 0);
}

#[test]
fn page_keys_do_nothing_with_closed_window() {
    let mut s = Session::new(fake_with_count(20));
    type_str(&mut s, "kisha");
    s.handle(Key::Space);
    s.handle(Key::Escape);

    let resp = s.handle(Key::PageDown);
    assert!(resp.handled);
    assert!(resp.candidates.is_none());
    let resp = s.handle(Key::PageUp);
    assert!(resp.handled);
    assert!(resp.candidates.is_none());
}

#[test]
fn grid_digits_commit_and_type_instead_of_selecting() {
    for digit in '1'..='9' {
        let mut s = Session::with_settings(fake_with_count(10), grid_settings());
        type_str(&mut s, "kisha");
        s.handle(Key::Space);

        let resp = s.handle(Key::Char(digit));
        assert_eq!(resp.commit, Some("候補0".to_string()), "digit {digit}");
        assert_eq!(resp.preedit.text(), digit.to_string(), "digit {digit}");
        assert!(resp.candidates.is_none(), "digit {digit}");
    }
}

#[test]
fn grid_escape_closes_window_then_arrows_move_focus() {
    let mut s = Session::with_settings(fake(), grid_settings());
    type_str(&mut s, "kishaninoru");
    let resp = s.handle(Key::Space);
    assert!(resp.candidates.is_some());

    // Esc closes the window but keeps converting; Right/Left then move focus.
    let resp = s.handle(Key::Escape);
    assert!(resp.candidates.is_none());
    assert_eq!(resp.preedit.parts[0].style, SegmentStyle::Focused);

    let resp = s.handle(Key::Right);
    assert!(resp.candidates.is_none());
    assert_eq!(resp.preedit.parts[1].style, SegmentStyle::Focused);

    let resp = s.handle(Key::Left);
    assert_eq!(resp.preedit.parts[0].style, SegmentStyle::Focused);
}

#[test]
fn grid_shift_left_and_right_resize_segment() {
    let mut s = Session::with_settings(fake(), grid_settings());
    type_str(&mut s, "kishaninoru");
    s.handle(Key::Space);

    let resp = s.handle(Key::ShiftLeft);
    assert_eq!(
        resp.preedit.parts,
        vec![
            PreeditPart {
                text: "記者".to_string(),
                style: SegmentStyle::Focused,
            },
            PreeditPart {
                text: "に乗る".to_string(),
                style: SegmentStyle::Converted,
            },
        ]
    );

    let resp = s.handle(Key::ShiftRight);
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
fn page_keys_pass_through_when_not_converting() {
    let mut s = Session::new(fake());
    for key in [Key::PageUp, Key::PageDown] {
        let resp = s.handle(key);
        assert!(!resp.handled, "{key:?} should pass through on empty");
    }

    type_str(&mut s, "ka");
    for key in [Key::PageUp, Key::PageDown] {
        let resp = s.handle(key);
        assert!(!resp.handled, "{key:?} should pass through while composing");
    }
    assert_eq!(s.handle(Key::Enter).commit, Some("か".to_string()));
}

#[test]
fn katakana_mode_composes_and_commits() {
    let mut s = Session::new(fake());
    let resp = s.set_mode(Mode::Katakana);
    assert!(resp.handled);
    assert_eq!(resp.mode_changed, Some(Mode::Katakana));

    // Finished kana are shown in katakana, pending romaji stays as typed.
    let resp = type_str(&mut s, "ka");
    assert_eq!(resp.preedit.text(), "カ");
    let resp = type_str(&mut s, "k");
    assert_eq!(resp.preedit.text(), "カk");
    let resp = type_str(&mut s, "a");
    assert_eq!(resp.preedit.text(), "カカ");
    assert!(resp.predictions.is_none());

    let resp = s.handle(Key::Enter);
    assert!(resp.handled);
    assert_eq!(resp.commit, Some("カカ".to_string()));
    assert!(resp.preedit.is_empty());
}

#[test]
fn katakana_mode_converts_and_escape_returns_to_katakana_preedit() {
    let mut s = Session::new(fake());
    s.set_mode(Mode::Katakana);
    type_str(&mut s, "kisha");
    let resp = s.handle(Key::Space);
    assert!(resp.handled);
    assert_eq!(resp.preedit.text(), "記者");
    assert!(resp.candidates.is_some());
    assert!(resp.predictions.is_none());

    // First Escape closes the window; the second returns to the preedit.
    let resp = s.handle(Key::Escape);
    assert!(resp.candidates.is_none());
    let resp = s.handle(Key::Escape);
    assert_eq!(
        resp.preedit.parts,
        vec![PreeditPart {
            text: "キシャ".to_string(),
            style: SegmentStyle::Input,
        }]
    );
}

#[test]
fn halfwidth_katakana_mode_composes_commits_and_converts() {
    let mut s = Session::new(fake());
    s.set_mode(Mode::HalfWidthKatakana);
    let resp = type_str(&mut s, "gakkou");
    assert_eq!(resp.preedit.text(), "ｶﾞｯｺｳ");
    assert!(resp.predictions.is_none());
    let resp = s.handle(Key::Enter);
    assert_eq!(resp.commit, Some("ｶﾞｯｺｳ".to_string()));

    let mut s = Session::new(fake());
    s.set_mode(Mode::HalfWidthKatakana);
    type_str(&mut s, "kisha");
    let resp = s.handle(Key::Space);
    assert!(resp.handled);
    assert_eq!(resp.preedit.text(), "記者");
    assert!(resp.predictions.is_none());
}

#[test]
fn fullwidth_roman_commits_fullwidth_ascii_immediately() {
    let mut s = Session::new(fake());
    s.set_mode(Mode::FullWidthRoman);
    let mut committed = String::new();
    for c in "abc123!".chars() {
        let resp = s.handle(Key::Char(c));
        assert!(resp.handled, "{c} should be handled");
        assert!(resp.preedit.is_empty(), "{c} should not start a preedit");
        committed.push_str(resp.commit.as_deref().unwrap_or_default());
    }
    assert_eq!(committed, "ａｂｃ１２３！");
}

#[test]
fn fullwidth_roman_space_depends_on_space_halfwidth() {
    let mut s = Session::with_settings(
        fake(),
        Settings {
            space_halfwidth: true,
            ..Settings::default()
        },
    );
    s.set_mode(Mode::FullWidthRoman);
    let resp = s.handle(Key::Space);
    assert!(!resp.handled);
    assert_eq!(resp.commit, None);

    let mut s = Session::with_settings(
        fake(),
        Settings {
            space_halfwidth: false,
            ..Settings::default()
        },
    );
    s.set_mode(Mode::FullWidthRoman);
    let resp = s.handle(Key::Space);
    assert!(resp.handled);
    assert_eq!(resp.commit, Some("\u{3000}".to_string()));
    assert!(resp.preedit.is_empty());
}

#[test]
fn fullwidth_roman_yen_key_is_fullwidth() {
    for (yen_key, expected) in [(YenKey::Yen, "￥"), (YenKey::Backslash, "＼")] {
        let mut s = Session::with_settings(
            fake(),
            Settings {
                yen_key,
                ..Settings::default()
            },
        );
        s.set_mode(Mode::FullWidthRoman);
        let resp = s.handle(Key::Yen);
        assert!(resp.handled);
        assert_eq!(resp.commit, Some(expected.to_string()));
        assert!(resp.preedit.is_empty());
    }
}

#[test]
fn fullwidth_roman_passes_through_other_keys() {
    let mut s = Session::new(fake());
    s.set_mode(Mode::FullWidthRoman);
    for key in [
        Key::Enter,
        Key::Backspace,
        Key::Left,
        Key::Right,
        Key::Up,
        Key::Down,
        Key::Tab,
    ] {
        let resp = s.handle(key);
        assert!(!resp.handled, "{key:?} should pass through");
        assert_eq!(resp.commit, None, "{key:?} should not commit");
    }
    let resp = s.handle(Key::Char('あ'));
    assert!(!resp.handled);
}

#[test]
fn mode_switch_commits_composition_in_the_previous_mode() {
    let mut s = Session::new(fake());
    s.set_mode(Mode::Katakana);
    type_str(&mut s, "ka");
    let resp = s.handle(Key::ModeHiragana);
    assert!(resp.handled);
    assert_eq!(resp.commit, Some("カ".to_string()));
    assert_eq!(resp.mode_changed, Some(Mode::Hiragana));
    assert!(resp.preedit.is_empty());
    assert_eq!(s.mode(), Mode::Hiragana);
}

#[test]
fn disabled_mode_shortcuts_pass_through() {
    let settings = Settings {
        input_modes: ime_core::InputModes {
            katakana: false,
            fullwidth_roman: false,
            halfwidth_katakana: false,
        },
        ..Settings::default()
    };
    let mut s = Session::with_settings(fake(), settings);
    for key in [
        Key::ModeKatakana,
        Key::ModeFullWidthRoman,
        Key::ModeHalfWidthKatakana,
    ] {
        let resp = s.handle(key);
        assert!(!resp.handled, "{key:?} should pass through");
        assert_eq!(resp.mode_changed, None, "{key:?}");
        assert_eq!(s.mode(), Mode::Hiragana);
    }

    // Hiragana and Direct are always selectable.
    assert!(s.handle(Key::Eisu).handled);
    assert!(s.handle(Key::Kana).handled);
}

#[test]
fn disabling_the_current_mode_returns_to_hiragana_when_empty() {
    let mut s = Session::new(fake());
    s.set_mode(Mode::FullWidthRoman);
    s.set_settings(Settings {
        input_modes: ime_core::InputModes {
            fullwidth_roman: false,
            ..ime_core::InputModes::default()
        },
        ..Settings::default()
    });
    assert_eq!(s.mode(), Mode::Hiragana);
}

#[test]
fn set_mode_same_mode_does_nothing() {
    let mut s = Session::new(fake());
    type_str(&mut s, "ka");
    let resp = s.set_mode(Mode::Hiragana);
    assert!(!resp.handled);
    assert_eq!(resp.mode_changed, None);
    assert_eq!(resp.commit, None);
    assert_eq!(resp.preedit.text(), "か");
    assert_eq!(s.mode(), Mode::Hiragana);
}

#[test]
fn set_mode_different_mode_commits_and_reports() {
    let mut s = Session::new(fake());
    type_str(&mut s, "kisha");
    let resp = s.set_mode(Mode::Katakana);
    assert!(resp.handled);
    // The pending composition is committed in the mode it was typed in.
    assert_eq!(resp.commit, Some("きしゃ".to_string()));
    assert_eq!(resp.mode_changed, Some(Mode::Katakana));
    assert!(resp.preedit.is_empty());
    assert_eq!(s.mode(), Mode::Katakana);
}

fn typo_candidate(surface: &str, reading: &str) -> Candidate {
    Candidate::new(surface, reading, 0, CandidateSource::TypoCorrection)
}

/// A fake with typo corrections for the raw key sequence "kpnnichiha"
/// (composed reading: "kpんいちは").
fn typo_fake() -> Fake {
    let mut c = fake();
    c.typos.insert(
        "kpnnichiha".to_string(),
        vec![
            typo_candidate("こんにちは", "こんにちは"),
            typo_candidate("こんばんは", "こんばんは"),
        ],
    );
    c
}

#[test]
fn typo_corrections_follow_normal_predictions() {
    let mut c = typo_fake();
    c.table.insert(
        "kpんいちは".to_string(),
        conv("kpんいちは", &[("kpんいちは", &["今日は"])]),
    );
    let mut s = Session::new(c);
    let resp = type_str(&mut s, "kpnnichiha");
    let pred = resp.predictions.expect("predictions should appear");
    let surfaces: Vec<&str> = pred.items.iter().map(|c| c.surface.as_str()).collect();
    assert_eq!(surfaces, vec!["今日は", "こんにちは", "こんばんは"]);
    assert_eq!(pred.items[0].source, CandidateSource::Conversion);
    assert_eq!(pred.items[1].source, CandidateSource::TypoCorrection);
    assert_eq!(pred.items[2].source, CandidateSource::TypoCorrection);
}

#[test]
fn typo_correction_disabled_never_calls_the_converter() {
    let mut s = Session::with_settings(
        typo_fake(),
        Settings {
            typo_correction_enabled: false,
            ..Settings::default()
        },
    );
    let resp = type_str(&mut s, "kpnnichiha");
    assert_eq!(s.converter.typo_calls.get(), 0);
    assert!(resp.predictions.is_none());
}

#[test]
fn typo_correction_is_skipped_when_completions_exist() {
    let mut s = Session::new(typo_fake());
    // Reach the state where "きし" has completions; only the final update matters.
    type_str(&mut s, "kish");
    s.converter.typo_calls.set(0);
    let resp = type_str(&mut s, "i");
    assert_eq!(s.converter.typo_calls.get(), 0);
    let pred = resp.predictions.expect("completions should appear");
    assert!(
        pred.items
            .iter()
            .all(|c| c.source != CandidateSource::TypoCorrection)
    );
}

#[test]
fn typo_correction_uses_raw_keys_and_learns_the_picked_candidate() {
    let mut s = Session::new(typo_fake());
    type_str(&mut s, "kpnnichiha");
    // The lookup by the exact raw key sequence is what produces these.
    let resp = s.handle(Key::Tab);
    let pred = resp.predictions.expect("typo corrections should appear");
    assert_eq!(
        pred.items
            .iter()
            .map(|c| (c.surface.as_str(), c.source))
            .collect::<Vec<_>>(),
        vec![
            ("こんにちは", CandidateSource::TypoCorrection),
            ("こんばんは", CandidateSource::TypoCorrection),
        ]
    );
    let resp = s.handle(Key::Enter);
    assert_eq!(resp.commit, Some("こんにちは".to_string()));
    // The picked correction carries both the corrected surface and its reading,
    // and learning records that same candidate.
    assert_eq!(pred.items[0].surface, "こんにちは");
    assert_eq!(pred.items[0].reading, "こんにちは");
    assert_eq!(*s.converter.learned.borrow(), vec!["こんにちは"]);
}

#[test]
fn space_and_unselected_enter_keep_the_input_unrewritten() {
    let mut s = Session::new(typo_fake());
    type_str(&mut s, "kpnnichiha");
    let resp = s.handle(Key::Space);
    assert!(resp.predictions.is_none());
    assert_eq!(resp.preedit.text(), "kpんいちは");
    let resp = s.handle(Key::Enter);
    assert_eq!(resp.commit, Some("kpんいちは".to_string()));

    let mut s = Session::new(typo_fake());
    type_str(&mut s, "kpnnichiha");
    let resp = s.handle(Key::Enter);
    assert_eq!(resp.commit, Some("kpんいちは".to_string()));
    assert!(s.converter.learned.borrow().is_empty());
}

#[test]
fn toggling_typo_correction_while_composing_recomputes_immediately() {
    let mut s = Session::with_settings(
        typo_fake(),
        Settings {
            typo_correction_enabled: false,
            ..Settings::default()
        },
    );
    let resp = type_str(&mut s, "kpnnichiha");
    assert_eq!(s.converter.typo_calls.get(), 0);
    assert!(resp.predictions.is_none());

    s.set_settings(Settings::default());
    let resp = s.handle(Key::Tab);
    assert!(s.converter.typo_calls.get() > 0);
    let pred = resp
        .predictions
        .expect("turning it on should show corrections");
    assert!(
        pred.items
            .iter()
            .any(|c| c.source == CandidateSource::TypoCorrection)
    );

    s.set_settings(Settings {
        typo_correction_enabled: false,
        ..Settings::default()
    });
    let calls = s.converter.typo_calls.get();
    let resp = s.handle(Key::Tab);
    assert!(resp.predictions.is_none());
    assert_eq!(s.converter.typo_calls.get(), calls);
}

#[test]
fn arc_forwards_typo_corrections() {
    let inner: std::sync::Arc<Fake> = std::sync::Arc::from(Box::new(typo_fake()));
    let corrected =
        Converter::correct_typos(&inner, "kpnnichiha", ime_core::RomajiConfig::default(), 3);
    assert_eq!(corrected.len(), 2);
    assert_eq!(corrected[0].surface, "こんにちは");

    let mut s = Session::new(std::sync::Arc::clone(&inner));
    let mut resp = Response::default();
    for c in "kpnnichiha".chars() {
        resp = s.handle(Key::Char(c));
    }
    assert!(inner.typo_calls.get() > 0);
    let pred = resp
        .predictions
        .expect("corrections through Arc should appear");
    assert!(
        pred.items
            .iter()
            .any(|c| c.source == CandidateSource::TypoCorrection)
    );
}

#[test]
fn secret_mode_defaults_to_false_and_suppresses_learning() {
    let mut s = Session::new(fake());
    assert!(!s.secret_mode());

    s.set_secret_mode(true);
    assert!(s.secret_mode());

    // Enter in conversion.
    type_str(&mut s, "kishaninoru");
    s.handle(Key::Space);
    let resp = s.handle(Key::Enter);
    assert_eq!(resp.commit, Some("記者に乗る".to_string()));
    assert!(s.converter.learned.borrow().is_empty());

    // Prediction selection + Enter.
    type_str(&mut s, "kishi");
    let resp = press(&mut s, &[Key::Tab, Key::Enter]);
    assert_eq!(resp.commit, Some("記者会見".to_string()));
    assert!(s.converter.learned.borrow().is_empty());

    // Typing the next char while converting commits without learning.
    type_str(&mut s, "kisha");
    s.handle(Key::Space);
    let resp = s.handle(Key::Char('a'));
    assert_eq!(resp.commit, Some("記者".to_string()));
    assert!(s.converter.learned.borrow().is_empty());
    // Clear the "あ" that the key started composing.
    s.handle(Key::Escape);

    // commit_all.
    type_str(&mut s, "kisha");
    s.handle(Key::Space);
    assert_eq!(s.commit_all(), Some("記者".to_string()));
    assert!(s.converter.learned.borrow().is_empty());

    // Turning it off learns again.
    s.set_secret_mode(false);
    assert!(!s.secret_mode());
    type_str(&mut s, "kisha");
    s.handle(Key::Space);
    let resp = s.handle(Key::Enter);
    assert_eq!(resp.commit, Some("記者".to_string()));
    assert_eq!(*s.converter.learned.borrow(), vec!["記者"]);
}

#[test]
fn set_settings_preserves_secret_mode() {
    let mut s = Session::new(fake());
    s.set_secret_mode(true);

    s.set_settings(Settings {
        learning_enabled: true,
        ..Settings::default()
    });
    assert!(s.secret_mode());

    type_str(&mut s, "kishaninoru");
    s.handle(Key::Space);
    let resp = s.handle(Key::Enter);
    assert_eq!(resp.commit, Some("記者に乗る".to_string()));
    assert!(s.converter.learned.borrow().is_empty());
    assert!(s.secret_mode());
}

fn next_word_fake(nexts: &[&str]) -> Fake {
    let mut c = fake();
    c.next_pred.insert(
        "よろしく".to_string(),
        nexts.iter().map(|s| s.to_string()).collect(),
    );
    c
}

/// Commits "よろしく" so the zero-query panel for `nexts` is open and unselected.
fn committed_word_session(nexts: &[&str]) -> Session<Fake> {
    let mut s = Session::new(next_word_fake(nexts));
    type_str(&mut s, "yoroshiku");
    let resp = s.handle(Key::Enter);
    assert_eq!(resp.commit.as_deref(), Some("よろしく"));
    assert!(resp.predictions.is_some());
    s
}

#[test]
fn next_word_appears_after_commit_and_tab_enter_commits() {
    let mut c = fake();
    c.next_pred
        .insert("よろしく".to_string(), vec!["お願いします".to_string()]);
    c.next_pred
        .insert("お願いします".to_string(), vec!["ございます".to_string()]);
    let mut s = Session::new(c);
    type_str(&mut s, "yoroshiku");

    let resp = s.handle(Key::Enter);
    assert_eq!(resp.commit, Some("よろしく".to_string()));
    let pred = resp.predictions.as_ref().expect("zero-query panel appears");
    assert_eq!(pred.selected, None);
    assert_eq!(pred.items[0].surface, "お願いします");
    assert!(resp.preedit.is_empty());

    let resp = s.handle(Key::Tab);
    assert!(resp.handled);
    let pred = resp.predictions.as_ref().expect("panel stays");
    assert_eq!(pred.selected, Some(0));
    assert_eq!(
        resp.preedit.parts,
        vec![PreeditPart {
            text: "お願いします".to_string(),
            style: SegmentStyle::Focused,
        }]
    );

    let resp = s.handle(Key::Enter);
    assert_eq!(resp.commit, Some("お願いします".to_string()));
    assert_eq!(
        *s.converter.learned_bigrams.borrow(),
        vec![("よろしく".to_string(), "お願いします".to_string())]
    );
    let pred = resp.predictions.as_ref().expect("chained prediction");
    assert_eq!(pred.selected, None);
    assert_eq!(pred.items[0].surface, "ございます");
    assert!(resp.preedit.is_empty());
}

#[test]
fn unselected_next_word_passes_through_editor_keys() {
    for key in [
        Key::Enter,
        Key::Down,
        Key::Up,
        Key::Left,
        Key::Right,
        Key::Backspace,
        Key::Space,
    ] {
        let mut s = committed_word_session(&["お願いします"]);
        let resp = s.handle(key);
        assert!(!resp.handled, "{key:?} should pass through");
        assert!(resp.predictions.is_none(), "{key:?} should drop the panel");
    }
}

#[test]
fn unselected_next_word_escape_and_typing() {
    let mut s = committed_word_session(&["お願いします"]);
    let resp = s.handle(Key::Escape);
    assert!(resp.handled);
    assert!(resp.predictions.is_none());
    assert!(resp.preedit.is_empty());

    let mut s = committed_word_session(&["お願いします"]);
    let resp = s.handle(Key::Char('a'));
    assert!(resp.handled);
    assert!(resp.predictions.is_none());
    assert_eq!(resp.preedit.text(), "あ");
}

#[test]
fn selected_next_word_navigation_backspace_escape_char_and_commit_all() {
    let mut s = committed_word_session(&["お願いします", "どうぞ"]);
    let resp = s.handle(Key::Tab);
    assert_eq!(resp.predictions.as_ref().unwrap().selected, Some(0));
    let resp = s.handle(Key::Down);
    assert_eq!(resp.predictions.as_ref().unwrap().selected, Some(1));
    let resp = s.handle(Key::Space);
    assert_eq!(resp.predictions.as_ref().unwrap().selected, Some(0));

    // Up at the first item returns to the unselected panel.
    let resp = s.handle(Key::Up);
    assert_eq!(resp.predictions.as_ref().unwrap().selected, None);
    assert!(resp.preedit.is_empty());

    // Escape from a selection also returns to the unselected panel.
    let resp = s.handle(Key::Tab);
    assert_eq!(resp.predictions.as_ref().unwrap().selected, Some(0));
    let resp = s.handle(Key::Escape);
    assert!(resp.handled);
    assert_eq!(resp.predictions.as_ref().unwrap().selected, None);

    // Backspace dismisses the selection but commits nothing.
    let resp = s.handle(Key::Tab);
    assert_eq!(resp.predictions.as_ref().unwrap().selected, Some(0));
    let resp = s.handle(Key::Backspace);
    assert!(resp.handled);
    assert_eq!(resp.commit, None);
    assert!(resp.predictions.is_none());
    assert!(resp.preedit.is_empty());

    // Char commits the selection and starts the next input.
    let mut s = committed_word_session(&["お願いします", "どうぞ"]);
    s.handle(Key::Tab);
    let resp = s.handle(Key::Char('a'));
    assert!(resp.handled);
    assert_eq!(resp.commit, Some("お願いします".to_string()));
    assert_eq!(resp.preedit.text(), "あ");

    // commit_all commits a selected prediction...
    let mut s = committed_word_session(&["お願いします", "どうぞ"]);
    s.handle(Key::Tab);
    assert_eq!(s.commit_all(), Some("お願いします".to_string()));

    // ...and returns None while the panel is unselected.
    let mut s = committed_word_session(&["お願いします"]);
    assert_eq!(s.commit_all(), None);
}

#[test]
fn next_word_respects_settings_and_master_switch() {
    // The next-word switch alone disables the panel.
    let mut c = fake();
    c.next_pred
        .insert("よろしく".to_string(), vec!["お願いします".to_string()]);
    let mut s = Session::with_settings(
        c,
        Settings {
            next_word_prediction_enabled: false,
            ..Settings::default()
        },
    );
    type_str(&mut s, "yoroshiku");
    let resp = s.handle(Key::Enter);
    assert_eq!(resp.commit, Some("よろしく".to_string()));
    assert!(resp.predictions.is_none());

    // The master switch wins even with next-word predictions enabled.
    let mut c = fake();
    c.next_pred
        .insert("よろしく".to_string(), vec!["お願いします".to_string()]);
    let mut s = Session::with_settings(
        c,
        Settings {
            prediction_enabled: false,
            next_word_prediction_enabled: true,
            ..Settings::default()
        },
    );
    type_str(&mut s, "yoroshiku");
    let resp = s.handle(Key::Enter);
    assert!(resp.predictions.is_none());

    // prediction_count caps the items.
    let mut c = fake();
    c.next_pred.insert(
        "よろしく".to_string(),
        (0..6).map(|i| format!("次{i}")).collect(),
    );
    let mut s = Session::with_settings(
        c,
        Settings {
            prediction_count: 3,
            ..Settings::default()
        },
    );
    type_str(&mut s, "yoroshiku");
    let resp = s.handle(Key::Enter);
    let pred = resp.predictions.expect("zero-query panel appears");
    assert_eq!(pred.items.len(), 3);

    // Turning the switch off clears an open panel immediately.
    let mut s = committed_word_session(&["お願いします"]);
    s.set_settings(Settings {
        next_word_prediction_enabled: false,
        ..Settings::default()
    });
    let resp = s.handle(Key::Tab);
    assert!(resp.predictions.is_none());
}

#[test]
fn secret_mode_does_not_leak_prev_word_into_bigram() {
    let mut s = Session::new(fake());
    s.set_secret_mode(true);
    type_str(&mut s, "himitsu");
    let resp = s.handle(Key::Enter);
    assert_eq!(resp.commit, Some("ひみつ".to_string()));

    s.set_secret_mode(false);
    type_str(&mut s, "tsugi");
    let resp = s.handle(Key::Enter);
    assert_eq!(resp.commit, Some("つぎ".to_string()));
    assert!(s.converter.learned_bigrams.borrow().is_empty());
}

#[test]
fn punctuation_commit_breaks_bigram_chain() {
    let mut s = Session::new(fake());
    type_str(&mut s, "yoroshiku");
    s.handle(Key::Enter);

    type_str(&mut s, ".");
    let resp = s.handle(Key::Enter);
    assert_eq!(resp.commit, Some("。".to_string()));

    type_str(&mut s, "tsugi");
    let resp = s.handle(Key::Enter);
    assert_eq!(resp.commit, Some("つぎ".to_string()));
    assert!(s.converter.learned_bigrams.borrow().is_empty());
}

#[test]
fn dismiss_zero_query_only_clears_unselected_empty_prediction() {
    // Nothing to dismiss on a plain empty state.
    let mut s = Session::new(fake());
    assert!(!s.dismiss_zero_query());

    // An unselected zero-query panel is dismissed.
    let mut s = committed_word_session(&["お願いします"]);
    assert!(s.dismiss_zero_query());
    assert!(!s.dismiss_zero_query());
    let resp = s.handle(Key::Tab);
    assert!(!resp.handled);
    assert!(resp.predictions.is_none());

    // A selected panel is left alone.
    let mut s = committed_word_session(&["お願いします", "どうぞ"]);
    s.handle(Key::Tab);
    assert!(!s.dismiss_zero_query());
    let resp = s.handle(Key::Tab);
    assert_eq!(resp.predictions.unwrap().selected, Some(1));

    // Composing text is not touched.
    let mut s = Session::new(fake());
    type_str(&mut s, "kishi");
    assert!(s.handle(Key::Tab).predictions.is_some());
    assert!(!s.dismiss_zero_query());
    let resp = s.handle(Key::Tab);
    assert_eq!(resp.predictions.unwrap().selected, Some(1));
}

#[test]
fn clicking_a_prediction_commits_it() {
    let mut s = Session::new(fake());
    let resp = type_str(&mut s, "kishik");
    let view = resp.predictions.expect("predictions while typing");
    let second = view.items[1].surface.clone();
    let resp = s.select_prediction(1);
    assert_eq!(resp.commit, Some(second));
    assert!(resp.preedit.is_empty());
    // Out of range or without a panel: nothing happens.
    assert!(!s.select_prediction(99).handled);
}

#[test]
fn composition_stops_growing_at_the_limit() {
    let mut s = Session::new(fake());
    for _ in 0..(crate::MAX_COMPOSING_CHARS + 20) {
        s.handle(Key::Char('a'));
    }
    let resp = s.handle(Key::Char('a'));
    assert!(resp.handled);
    assert_eq!(
        resp.preedit.text().chars().count(),
        crate::MAX_COMPOSING_CHARS
    );
}
