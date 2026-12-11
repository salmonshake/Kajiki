//! Screen placement and panel width calculations (S2).

use gpui::{Bounds, Pixels, Point, Size, point, px};

use crate::theme::{
    PANEL_MAX_WIDTH, PANEL_MIN_WIDTH, PREDICTION_MAX_WIDTH, PREDICTION_MIN_WIDTH,
};

const SEGMENT_GAP: f32 = 4.0;
const EDGE_MARGIN: f32 = 8.0;

/// Computes the top-left screen coordinate of a candidate/prediction panel in GPUI
/// screen coordinates (top-left origin, +y downwards).
///
/// Rules (S2):
/// - Default: aligned with `segment.origin.x`, `4px` below `segment` bottom.
/// - Bottom overflow: flips `4px` above `segment.origin.y`.
/// - Right overflow: shifts left so right edge stays `8px` inside `visible` right.
/// - Left overflow: clamps so left edge stays at least `8px` inside `visible` left.
pub fn place_panel(
    segment: Bounds<Pixels>,
    panel: Size<Pixels>,
    visible: Bounds<Pixels>,
) -> Point<Pixels> {
    let gap = px(SEGMENT_GAP);
    let margin = px(EDGE_MARGIN);

    let below_y = segment.origin.y + segment.size.height + gap;
    let visible_bottom = visible.origin.y + visible.size.height;
    let y = if below_y + panel.height > visible_bottom {
        (segment.origin.y - gap - panel.height).max(visible.origin.y)
    } else {
        below_y
    };

    let visible_right = visible.origin.x + visible.size.width;
    let visible_left = visible.origin.x;
    let mut x = segment.origin.x;
    if x + panel.width > visible_right - margin {
        x = visible_right - margin - panel.width;
    }
    if x < visible_left + margin {
        x = visible_left + margin;
    }

    point(x, y)
}

fn clamp_width(row_widths: impl IntoIterator<Item = Pixels>, min_w: f32, max_w: f32) -> Pixels {
    let max_row = row_widths
        .into_iter()
        .fold(px(0.0), |acc, w| if w > acc { w } else { acc });
    px(max_row.as_f32().clamp(min_w, max_w))
}

/// Clamps the conversion panel width between `220px` and `420px`.
pub fn panel_width(row_widths: impl IntoIterator<Item = Pixels>) -> Pixels {
    clamp_width(row_widths, PANEL_MIN_WIDTH, PANEL_MAX_WIDTH)
}

/// Clamps the prediction panel width between `200px` and `360px`.
pub fn prediction_panel_width(row_widths: impl IntoIterator<Item = Pixels>) -> Pixels {
    clamp_width(row_widths, PREDICTION_MIN_WIDTH, PREDICTION_MAX_WIDTH)
}

#[cfg(test)]
mod tests {
    use gpui::size;

    use super::*;

    fn visible_screen() -> Bounds<Pixels> {
        Bounds::new(point(px(0.0), px(25.0)), size(px(1280.0), px(775.0)))
    }

    #[test]
    fn places_below_segment_by_default() {
        let seg = Bounds::new(point(px(100.0), px(100.0)), size(px(60.0), px(20.0)));
        let panel = size(px(240.0), px(200.0));
        assert_eq!(place_panel(seg, panel, visible_screen()), point(px(100.0), px(124.0)));
    }

    #[test]
    fn flips_above_at_bottom_edge() {
        let seg = Bounds::new(point(px(100.0), px(700.0)), size(px(60.0), px(20.0)));
        let panel = size(px(240.0), px(200.0));
        assert_eq!(place_panel(seg, panel, visible_screen()), point(px(100.0), px(496.0)));
    }

    #[test]
    fn shifts_left_at_right_edge_and_clamps_left() {
        let seg = Bounds::new(point(px(1150.0), px(100.0)), size(px(60.0), px(20.0)));
        let panel = size(px(240.0), px(200.0));
        assert_eq!(place_panel(seg, panel, visible_screen()), point(px(1032.0), px(124.0)));

        let seg_left = Bounds::new(point(px(2.0), px(100.0)), size(px(40.0), px(20.0)));
        assert_eq!(place_panel(seg_left, panel, visible_screen()), point(px(8.0), px(124.0)));
    }

    #[test]
    fn flips_and_shifts_simultaneously_at_bottom_right() {
        let seg = Bounds::new(point(px(1180.0), px(700.0)), size(px(60.0), px(20.0)));
        let panel = size(px(240.0), px(200.0));
        assert_eq!(place_panel(seg, panel, visible_screen()), point(px(1032.0), px(496.0)));
    }

    #[test]
    fn panel_width_clamps_between_min_and_max() {
        assert_eq!(panel_width([]), px(220.0));
        assert_eq!(panel_width([px(120.0), px(180.0)]), px(220.0));
        assert_eq!(panel_width([px(260.0), px(310.0)]), px(310.0));
        assert_eq!(panel_width([px(520.0)]), px(420.0));
    }
}
