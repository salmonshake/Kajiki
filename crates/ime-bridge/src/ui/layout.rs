//! What the candidate panel shows and where: pages, labels, sizes, placement
//! and hit testing. No AppKit here, so it is unit tested.
//!
//! Screen geometry is in AppKit coordinates (points, bottom-left origin of the
//! primary screen, y up), the same space the text client reports the caret in
//! and NSScreen / NSWindow use, so nothing needs converting. Inside the panel
//! the view is flipped (y down from the top edge).

use ime_core::CandidateFontSize;

/// Candidates per page.
pub const PAGE_SIZE: usize = 9;

// Metrics (points). design/candidate-window had 14 pt text and 28 pt rows;
// in use that read too small, so text is 17 pt and rows 32 pt.
pub const PADDING: f64 = 4.0;
pub const ROW_HEIGHT: f64 = 32.0;
pub const ROW_PADDING_X: f64 = 10.0;
pub const INDEX_WIDTH: f64 = 20.0;
pub const INDEX_GAP: f64 = 8.0;
pub const ANNOTATION_GAP: f64 = 12.0;
pub const ANNOTATION_MAX_WIDTH: f64 = 110.0;
pub const FOOTER_HEIGHT: f64 = 28.0;
pub const HEADER_HEIGHT: f64 = 26.0;
/// Gap between the prediction header and the first row (holds the divider).
pub const HEADER_GAP: f64 = 3.0;
pub const PANEL_RADIUS: f64 = 10.0;
pub const ROW_RADIUS: f64 = 6.0;
pub const CANDIDATE_MIN_WIDTH: f64 = 250.0;
pub const CANDIDATE_MAX_WIDTH: f64 = 480.0;
pub const PREDICTION_MIN_WIDTH: f64 = 230.0;
pub const PREDICTION_MAX_WIDTH: f64 = 420.0;
pub const HUD_SIZE: f64 = 56.0;
pub const FONT_TEXT: f64 = 17.0;
pub const FONT_INDEX: f64 = 14.0;
pub const FONT_SMALL: f64 = 13.0;
pub const FONT_HUD: f64 = 26.0;
/// Gap between the caret line and the panel.
pub const ANCHOR_GAP: f64 = 4.0;
/// Distance kept from the screen's side edges.
pub const EDGE_MARGIN: f64 = 8.0;

/// Panel metrics for one [`CandidateFontSize`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Metrics {
    pub font_text: f64,
    pub font_index: f64,
    pub font_small: f64,
    pub row_height: f64,
    pub index_width: f64,
    pub footer_height: f64,
    pub header_height: f64,
    pub candidate_min_width: f64,
    pub candidate_max_width: f64,
    pub prediction_min_width: f64,
    pub prediction_max_width: f64,
    pub annotation_max_width: f64,
}

impl Metrics {
    pub const fn for_size(size: CandidateFontSize) -> Self {
        match size {
            CandidateFontSize::Small => Metrics {
                font_text: 14.0,
                font_index: 12.0,
                font_small: 11.0,
                row_height: 28.0,
                index_width: 18.0,
                footer_height: 24.0,
                header_height: 22.0,
                candidate_min_width: 220.0,
                candidate_max_width: 440.0,
                prediction_min_width: 200.0,
                prediction_max_width: 380.0,
                annotation_max_width: 96.0,
            },
            CandidateFontSize::Medium => Metrics {
                font_text: FONT_TEXT,
                font_index: FONT_INDEX,
                font_small: FONT_SMALL,
                row_height: ROW_HEIGHT,
                index_width: INDEX_WIDTH,
                footer_height: FOOTER_HEIGHT,
                header_height: HEADER_HEIGHT,
                candidate_min_width: CANDIDATE_MIN_WIDTH,
                candidate_max_width: CANDIDATE_MAX_WIDTH,
                prediction_min_width: PREDICTION_MIN_WIDTH,
                prediction_max_width: PREDICTION_MAX_WIDTH,
                annotation_max_width: ANNOTATION_MAX_WIDTH,
            },
            CandidateFontSize::Large => Metrics {
                font_text: 21.0,
                font_index: 17.0,
                font_small: 15.0,
                row_height: 38.0,
                index_width: 24.0,
                footer_height: 32.0,
                header_height: 30.0,
                candidate_min_width: 290.0,
                candidate_max_width: 560.0,
                prediction_min_width: 270.0,
                prediction_max_width: 480.0,
                annotation_max_width: 130.0,
            },
        }
    }

    /// Width a row needs, from its measured text and annotation widths.
    pub fn row_width(self, text_width: f64, annotation_width: Option<f64>) -> f64 {
        let annotation = annotation_width.map_or(0.0, |w| ANNOTATION_GAP + w.min(self.annotation_max_width));
        PADDING * 2.0 + ROW_PADDING_X * 2.0 + self.index_width + INDEX_GAP + text_width + annotation
    }

    /// Candidate panel size for a page of `rows` (each the `row_width` of an item).
    pub fn candidate_size(self, row_widths: &[f64], footer: bool) -> (f64, f64) {
        let widest = row_widths.iter().copied().fold(0.0, f64::max);
        let width = widest.clamp(self.candidate_min_width, self.candidate_max_width).ceil();
        let footer = if footer { self.footer_height + PADDING } else { 0.0 };
        (width, PADDING * 2.0 + row_widths.len() as f64 * self.row_height + footer)
    }

    /// Prediction panel size. Rows have no index column.
    pub fn prediction_size(self, row_widths: &[f64]) -> (f64, f64) {
        let widest = row_widths.iter().copied().fold(0.0, f64::max) - self.index_width - INDEX_GAP;
        let width = widest.clamp(self.prediction_min_width, self.prediction_max_width).ceil();
        (width, PADDING * 2.0 + self.header_height + HEADER_GAP + row_widths.len() as f64 * self.row_height)
    }

    /// The candidate row under `y` (view y, from the top), if any.
    pub fn candidate_row_at(self, y: f64, rows: usize) -> Option<usize> {
        let offset = y - PADDING;
        if offset < 0.0 {
            return None;
        }
        let row = (offset / self.row_height) as usize;
        (row < rows).then_some(row)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Locale {
    Ja,
    En,
}

impl Locale {
    /// Japanese when the first preferred language is Japanese (or unknown).
    pub fn from_first_language(lang: Option<&str>) -> Self {
        match lang {
            Some(l) if !l.starts_with("ja") => Locale::En,
            _ => Locale::Ja,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Annotation {
    FullWidth,
    HalfWidth,
    Date,
    Emoji,
    Symbol,
    Emoticon,
}

impl Annotation {
    pub fn label(self, locale: Locale) -> &'static str {
        match (self, locale) {
            (Annotation::FullWidth, Locale::Ja) => "[全]",
            (Annotation::FullWidth, Locale::En) => "Full-width",
            (Annotation::HalfWidth, Locale::Ja) => "[半]",
            (Annotation::HalfWidth, Locale::En) => "Half-width",
            (Annotation::Date, Locale::Ja) => "日付",
            (Annotation::Date, Locale::En) => "Date",
            (Annotation::Emoji, Locale::Ja) => "絵文字",
            (Annotation::Emoji, Locale::En) => "Emoji",
            (Annotation::Symbol, Locale::Ja) => "記号",
            (Annotation::Symbol, Locale::En) => "Symbol",
            (Annotation::Emoticon, Locale::Ja) => "顔文字",
            (Annotation::Emoticon, Locale::En) => "Emoticon",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub text: String,
    pub annotation: Option<Annotation>,
}

pub fn footer_hint(locale: Locale) -> &'static str {
    match locale {
        Locale::Ja => "Space 次へ",
        Locale::En => "Space Next",
    }
}

pub fn prediction_title(locale: Locale) -> &'static str {
    match locale {
        Locale::Ja => "予測",
        Locale::En => "Prediction",
    }
}

pub fn prediction_hint(locale: Locale, selected: bool) -> &'static str {
    match (locale, selected) {
        (Locale::Ja, false) => "Tab で選択",
        (Locale::Ja, true) => "Enter で確定",
        (Locale::En, false) => "Tab to select",
        (Locale::En, true) => "Enter to commit",
    }
}

/// The page that holds `selected`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Page {
    /// Index of the page's first item.
    pub first: usize,
    /// Items on the page.
    pub len: usize,
    /// Row of `selected` within the page.
    pub selected_row: usize,
}

pub fn page(total: usize, selected: usize) -> Page {
    if total == 0 {
        return Page { first: 0, len: 0, selected_row: 0 };
    }
    let selected = selected.min(total - 1);
    let first = selected / PAGE_SIZE * PAGE_SIZE;
    Page { first, len: (total - first).min(PAGE_SIZE), selected_row: selected - first }
}

/// The footer appears when there is more than one page.
pub fn show_footer(total: usize) -> bool {
    total > PAGE_SIZE
}

/// "3/27": the selected candidate's number and the total.
pub fn position_label(total: usize, selected: usize) -> String {
    format!("{}/{}", selected.min(total.saturating_sub(1)) + 1, total)
}

/// A rectangle in AppKit screen coordinates (origin = bottom-left corner).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Rect { x, y, width, height }
    }

    fn max_x(&self) -> f64 {
        self.x + self.width
    }

    fn max_y(&self) -> f64 {
        self.y + self.height
    }

    fn center(&self) -> (f64, f64) {
        (self.x + self.width / 2.0, self.y + self.height / 2.0)
    }

    /// Squared distance from `p` to this rectangle (0 inside).
    fn distance2(&self, (px, py): (f64, f64)) -> f64 {
        let dx = (self.x - px).max(px - self.max_x()).max(0.0);
        let dy = (self.y - py).max(py - self.max_y()).max(0.0);
        dx * dx + dy * dy
    }
}

/// A screen's frame and usable area (without menu bar and Dock).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Screen {
    pub frame: Rect,
    pub visible: Rect,
}

/// The usable area of the screen showing `anchor` (by its center; the nearest
/// screen when it is on none).
pub fn screen_for(screens: &[Screen], anchor: Rect) -> Option<Rect> {
    let c = anchor.center();
    screens
        .iter()
        .min_by(|a, b| a.frame.distance2(c).total_cmp(&b.frame.distance2(c)))
        .map(|s| s.visible)
}

/// Bottom-left corner for a `width` × `height` panel next to `anchor` (the
/// caret line or focused segment): below it, or above when it does not fit
/// below; kept inside `visible` horizontally (and vertically if it fits nowhere).
pub fn place(anchor: Rect, width: f64, height: f64, visible: Rect) -> (f64, f64) {
    let below = anchor.y - ANCHOR_GAP - height;
    let y = if below >= visible.y {
        below
    } else {
        let above = anchor.max_y() + ANCHOR_GAP;
        if above + height <= visible.max_y() { above } else { visible.y.max(below) }
    };
    let mut x = anchor.x;
    if x + width > visible.max_x() - EDGE_MARGIN {
        x = visible.max_x() - EDGE_MARGIN - width;
    }
    if x < visible.x + EDGE_MARGIN {
        x = visible.x + EDGE_MARGIN;
    }
    (x, y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_hold_nine() {
        assert_eq!(page(27, 0), Page { first: 0, len: 9, selected_row: 0 });
        assert_eq!(page(27, 10), Page { first: 9, len: 9, selected_row: 1 });
        assert_eq!(page(12, 11), Page { first: 9, len: 3, selected_row: 2 });
        assert_eq!(page(3, 7), Page { first: 0, len: 3, selected_row: 2 });
        assert_eq!(page(0, 0), Page { first: 0, len: 0, selected_row: 0 });
        assert!(show_footer(10) && !show_footer(9));
        assert_eq!(position_label(27, 2), "3/27");
    }

    #[test]
    fn labels_in_both_languages() {
        assert_eq!(Annotation::HalfWidth.label(Locale::Ja), "[半]");
        assert_eq!(Annotation::Date.label(Locale::En), "Date");
        assert_eq!(Annotation::Emoji.label(Locale::Ja), "絵文字");
        assert_eq!(Annotation::Emoji.label(Locale::En), "Emoji");
        assert_eq!(Annotation::Symbol.label(Locale::Ja), "記号");
        assert_eq!(Annotation::Symbol.label(Locale::En), "Symbol");
        assert_eq!(Annotation::Emoticon.label(Locale::Ja), "顔文字");
        assert_eq!(Annotation::Emoticon.label(Locale::En), "Emoticon");
        assert_eq!(footer_hint(Locale::En), "Space Next");
        assert_eq!(prediction_hint(Locale::Ja, true), "Enter で確定");
        assert_eq!(Locale::from_first_language(Some("en-JP")), Locale::En);
        assert_eq!(Locale::from_first_language(Some("ja-JP")), Locale::Ja);
        assert_eq!(Locale::from_first_language(None), Locale::Ja);
    }

    #[test]
    fn sizes_clamp_and_stack() {
        let m = Metrics::for_size(CandidateFontSize::Medium);
        let narrow = m.row_width(28.0, None);
        let rows = |n: f64| PADDING * 2.0 + n * ROW_HEIGHT;
        assert_eq!(m.candidate_size(&[narrow, narrow, narrow], false), (CANDIDATE_MIN_WIDTH, rows(3.0)));
        assert_eq!(m.candidate_size(&[narrow; 9], true), (CANDIDATE_MIN_WIDTH, rows(9.0) + FOOTER_HEIGHT + PADDING));
        let wide = m.row_width(600.0, Some(200.0));
        assert_eq!(m.candidate_size(&[wide], false).0, CANDIDATE_MAX_WIDTH);
        // Annotations count at most ANNOTATION_MAX_WIDTH.
        assert_eq!(
            m.row_width(100.0, Some(500.0)) - m.row_width(100.0, None),
            ANNOTATION_GAP + ANNOTATION_MAX_WIDTH
        );
        assert_eq!(
            m.prediction_size(&[narrow; 5]),
            (PREDICTION_MIN_WIDTH, rows(5.0) + HEADER_HEIGHT + HEADER_GAP)
        );
    }

    #[test]
    fn metrics_match_current_values_at_medium() {
        let m = Metrics::for_size(CandidateFontSize::Medium);
        assert_eq!(m.font_text, 17.0);
        assert_eq!(m.font_index, 14.0);
        assert_eq!(m.font_small, 13.0);
        assert_eq!(m.row_height, 32.0);
        assert_eq!(m.index_width, 20.0);
        assert_eq!(m.footer_height, 28.0);
        assert_eq!(m.header_height, 26.0);
        assert_eq!(m.candidate_min_width, 250.0);
        assert_eq!(m.candidate_max_width, 480.0);
        assert_eq!(m.prediction_min_width, 230.0);
        assert_eq!(m.prediction_max_width, 420.0);
        assert_eq!(m.annotation_max_width, 110.0);
        assert_eq!(m, Metrics {
            font_text: FONT_TEXT,
            font_index: FONT_INDEX,
            font_small: FONT_SMALL,
            row_height: ROW_HEIGHT,
            index_width: INDEX_WIDTH,
            footer_height: FOOTER_HEIGHT,
            header_height: HEADER_HEIGHT,
            candidate_min_width: CANDIDATE_MIN_WIDTH,
            candidate_max_width: CANDIDATE_MAX_WIDTH,
            prediction_min_width: PREDICTION_MIN_WIDTH,
            prediction_max_width: PREDICTION_MAX_WIDTH,
            annotation_max_width: ANNOTATION_MAX_WIDTH,
        });
    }

    #[test]
    fn metrics_grow_with_font_size() {
        let small = Metrics::for_size(CandidateFontSize::Small);
        let medium = Metrics::for_size(CandidateFontSize::Medium);
        let large = Metrics::for_size(CandidateFontSize::Large);
        assert_eq!(small.row_height, 28.0);
        assert_eq!(large.row_height, 38.0);
        assert!(small.font_text < medium.font_text && medium.font_text < large.font_text);
        assert!(small.row_height < medium.row_height && medium.row_height < large.row_height);
        // Wide enough that the panel width is clamped at each size's maximum.
        let widths = [600.0; 3];
        let mut prev = small.candidate_size(&widths, true);
        for m in [medium, large] {
            let size = m.candidate_size(&widths, true);
            assert!(size.0 > prev.0 && size.1 > prev.1, "{size:?} is not larger than {prev:?}");
            prev = size;
        }
        let mut prev = small.prediction_size(&widths);
        for m in [medium, large] {
            let size = m.prediction_size(&widths);
            assert!(size.0 > prev.0 && size.1 > prev.1, "{size:?} is not larger than {prev:?}");
            prev = size;
        }
    }

    fn screens() -> [Screen; 2] {
        // A 1800x1169 primary screen with a 2560x1440 one above it (AppKit
        // coordinates), as on the machine this was tested on.
        [
            Screen { frame: Rect::new(0.0, 0.0, 1800.0, 1169.0), visible: Rect::new(0.0, 0.0, 1800.0, 1130.0) },
            Screen {
                frame: Rect::new(-273.0, 1169.0, 2560.0, 1440.0),
                visible: Rect::new(-273.0, 1169.0, 2560.0, 1440.0),
            },
        ]
    }

    #[test]
    fn picks_the_caret_screen() {
        let s = screens();
        assert_eq!(screen_for(&s, Rect::new(651.0, 1222.0, 1.0, 18.0)), Some(s[1].visible));
        assert_eq!(screen_for(&s, Rect::new(100.0, 500.0, 1.0, 18.0)), Some(s[0].visible));
        assert_eq!(screen_for(&s, Rect::new(1900.0, 300.0, 1.0, 18.0)), Some(s[0].visible));
        assert_eq!(screen_for(&[], Rect::new(0.0, 0.0, 1.0, 1.0)), None);
    }

    #[test]
    fn places_below_then_above_and_inside() {
        let s = screens();
        // Mid-screen: below the caret.
        let caret = Rect::new(300.0, 600.0, 1.0, 18.0);
        assert_eq!(place(caret, 220.0, 100.0, s[0].visible), (300.0, 600.0 - ANCHOR_GAP - 100.0));
        // Near the bottom of the upper screen: above, not on the lower screen.
        let low = Rect::new(651.0, 1180.0, 1.0, 18.0);
        let (_, y) = place(low, 220.0, 100.0, s[1].visible);
        assert_eq!(y, 1180.0 + 18.0 + 4.0);
        // Right edge: shifted left, 8 pt inside.
        let right = Rect::new(1750.0, 600.0, 1.0, 18.0);
        assert_eq!(place(right, 220.0, 100.0, s[0].visible).0, 1800.0 - 8.0 - 220.0);
        // Left edge: clamped 8 pt inside.
        let left = Rect::new(2.0, 600.0, 1.0, 18.0);
        assert_eq!(place(left, 220.0, 100.0, s[0].visible).0, 8.0);
    }

    #[test]
    fn hit_tests_rows() {
        let m = Metrics::for_size(CandidateFontSize::Medium);
        assert_eq!(m.candidate_row_at(PADDING - 1.0, 3), None);
        assert_eq!(m.candidate_row_at(PADDING + 1.0, 3), Some(0));
        assert_eq!(m.candidate_row_at(PADDING + ROW_HEIGHT * 2.0 + 1.0, 3), Some(2));
        assert_eq!(m.candidate_row_at(PADDING + ROW_HEIGHT * 3.0 + 1.0, 3), None);
    }

    #[test]
    fn hit_tests_rows_at_small_and_large() {
        let small = Metrics::for_size(CandidateFontSize::Small);
        assert_eq!(small.candidate_row_at(PADDING - 1.0, 3), None);
        assert_eq!(small.candidate_row_at(PADDING, 3), Some(0));
        assert_eq!(small.candidate_row_at(PADDING + 28.0 - 0.1, 3), Some(0));
        assert_eq!(small.candidate_row_at(PADDING + 28.0, 3), Some(1));
        assert_eq!(small.candidate_row_at(PADDING + 28.0 * 2.0 + 1.0, 3), Some(2));
        assert_eq!(small.candidate_row_at(PADDING + 28.0 * 3.0, 3), None);

        let large = Metrics::for_size(CandidateFontSize::Large);
        assert_eq!(large.candidate_row_at(PADDING - 1.0, 3), None);
        assert_eq!(large.candidate_row_at(PADDING, 3), Some(0));
        assert_eq!(large.candidate_row_at(PADDING + 38.0 - 0.1, 3), Some(0));
        assert_eq!(large.candidate_row_at(PADDING + 38.0, 3), Some(1));
        assert_eq!(large.candidate_row_at(PADDING + 38.0 * 2.0 + 1.0, 3), Some(2));
        assert_eq!(large.candidate_row_at(PADDING + 38.0 * 3.0, 3), None);
    }
}
