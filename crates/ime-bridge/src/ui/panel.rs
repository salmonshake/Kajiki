//! The candidate panel: one non-activating NSPanel in the input method's own
//! process, with a vibrancy background and a view that draws the candidate
//! list, the prediction list or the input-mode HUD with AppKit text drawing.
//! Colors are system colors, so light/dark mode and the accent color follow
//! the system by themselves.

use std::cell::RefCell;

use ime_core::{CandidateFontSize, CandidateLayout};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSBackingStoreType, NSBezierPath, NSColor, NSEvent, NSFont,
    NSFontAttributeName, NSForegroundColorAttributeName, NSLineBreakMode, NSMutableParagraphStyle,
    NSPanel, NSParagraphStyleAttributeName, NSPopUpMenuWindowLevel, NSScreen,
    NSAttributedStringNSStringDrawing as _, NSView, NSVisualEffectBlendingMode, NSVisualEffectMaterial,
    NSVisualEffectState, NSVisualEffectView, NSWindowAnimationBehavior,
    NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{
    NSAttributedString, NSAttributedStringKey, NSDictionary, NSObjectNSDelayedPerforming as _,
    NSPoint, NSRect, NSSize, NSString,
};

use super::layout::{self, Item, Locale, Rect};

/// How long the input-mode HUD stays up (seconds).
const HUD_SECONDS: f64 = 1.0;

/// What the panel shows.
#[derive(Debug, Clone, PartialEq)]
pub enum Content {
    Candidates {
        items: Vec<Item>,
        selected: usize,
        locale: Locale,
        font_size: CandidateFontSize,
        layout: CandidateLayout,
    },
    Prediction { items: Vec<Item>, selected: Option<usize>, locale: Locale, font_size: CandidateFontSize },
    Hud { symbol: &'static str },
}

pub struct ViewIvars {
    content: RefCell<Option<Content>>,
    grid_geom: std::cell::Cell<Option<layout::GridGeometry>>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "ReMozcPanelView"]
    #[ivars = ViewIvars]
    pub struct PanelView;

    impl PanelView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            self.draw();
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let point = self.convertPoint_fromView(event.locationInWindow(), None);
            // Work out the index first: the click handler redraws this view.
            let index = match self.ivars().content.borrow().as_ref() {
                Some(Content::Candidates {
                    items,
                    selected,
                    font_size,
                    layout: candidate_layout,
                    ..
                }) => {
                    let metrics = layout::Metrics::for_size(*font_size);
                    match candidate_layout {
                        CandidateLayout::List => {
                            let page = layout::page(items.len(), *selected);
                            metrics.candidate_row_at(point.y, page.len).map(|row| page.first + row)
                        }
                        CandidateLayout::Grid => {
                            let page = layout::page_for(CandidateLayout::Grid, items.len(), *selected);
                            self.ivars().grid_geom.get().and_then(|geom| {
                                metrics
                                    .grid_cell_at(point.x, point.y, geom, page.len)
                                    .map(|idx| page.first + idx)
                            })
                        }
                    }
                }
                _ => None,
            };
            // Predictions: rows below the header (no paging).
            let prediction = match self.ivars().content.borrow().as_ref() {
                Some(Content::Prediction { items, font_size, .. }) => {
                    layout::Metrics::for_size(*font_size).prediction_row_at(point.y, items.len())
                }
                _ => None,
            };
            if let Some(index) = index {
                crate::controller::candidate_clicked(index);
            } else if let Some(index) = prediction {
                crate::controller::prediction_clicked(index);
            }
        }

        /// Hides the HUD (scheduled when it is shown).
        #[unsafe(method(hideHud:))]
        fn hide_hud(&self, _sender: Option<&AnyObject>) {
            let is_hud = matches!(self.ivars().content.borrow().as_ref(), Some(Content::Hud { .. }));
            if is_hud && let Some(window) = self.window() {
                window.orderOut(None);
                *self.ivars().content.borrow_mut() = None;
            }
        }
    }
);

impl PanelView {
    fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ViewIvars {
            content: RefCell::new(None),
            grid_geom: std::cell::Cell::new(None),
        });
        // SAFETY: NSView's designated initializer.
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    fn draw(&self) {
        let bounds = self.bounds();
        let content = self.ivars().content.borrow();
        let Some(content) = content.as_ref() else { return };
        match content {
            Content::Candidates { items, selected, locale, font_size, layout: candidate_layout } => {
                let metrics = layout::Metrics::for_size(*font_size);
                match candidate_layout {
                    CandidateLayout::List => draw_candidates(bounds, items, *selected, *locale, metrics),
                    CandidateLayout::Grid => {
                        if let Some(geom) = self.ivars().grid_geom.get() {
                            draw_candidates_grid(bounds, items, *selected, *locale, metrics, geom);
                        }
                    }
                }
            }
            Content::Prediction { items, selected, locale, font_size } => {
                let metrics = layout::Metrics::for_size(*font_size);
                draw_prediction(bounds, items, *selected, *locale, metrics);
            }
            Content::Hud { symbol } => draw_hud(bounds, symbol),
        }
        // Hairline border inside the rounded panel edge.
        let edge = inset(bounds, 0.5);
        let outline =
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(edge, layout::PANEL_RADIUS, layout::PANEL_RADIUS);
        outline.setLineWidth(1.0);
        NSColor::separatorColor().setStroke();
        outline.stroke();
    }
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w.max(0.0), h.max(0.0)))
}

fn inset(r: NSRect, d: f64) -> NSRect {
    rect(r.origin.x + d, r.origin.y + d, r.size.width - 2.0 * d, r.size.height - 2.0 * d)
}

fn text_font(m: layout::Metrics) -> Retained<NSFont> {
    NSFont::systemFontOfSize(m.font_text)
}

fn index_font(m: layout::Metrics) -> Retained<NSFont> {
    NSFont::monospacedDigitSystemFontOfSize_weight(m.font_index, 0.0)
}

fn small_font(m: layout::Metrics) -> Retained<NSFont> {
    NSFont::systemFontOfSize(m.font_small)
}

/// `text` in `font` and `color`; cut with "…" when drawn into a narrower rect.
fn styled(text: &str, font: &NSFont, color: &NSColor) -> Retained<NSAttributedString> {
    let paragraph = NSMutableParagraphStyle::new();
    paragraph.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    // SAFETY: these are AppKit's attribute-key constants.
    let keys: [&NSAttributedStringKey; 3] =
        unsafe { [NSFontAttributeName, NSForegroundColorAttributeName, NSParagraphStyleAttributeName] };
    let values: [&AnyObject; 3] = [font, color, &paragraph];
    let attributes = NSDictionary::from_slices(&keys, &values);
    // SAFETY: the attribute values have the types AppKit expects for these keys.
    unsafe { NSAttributedString::new_with_attributes(&NSString::from_str(text), &attributes) }
}

/// Draws `s` vertically centered in the row band starting at `top`, from `x`,
/// at most `width` wide.
fn draw_in_row(s: &NSAttributedString, x: f64, top: f64, band: f64, width: f64) {
    let size = s.size();
    s.drawInRect(rect(x, top + (band - size.height) / 2.0, width, size.height));
}

/// Draws `s` right-aligned to `right`, at most `max_width` wide; returns the
/// width used.
fn draw_right(s: &NSAttributedString, right: f64, top: f64, band: f64, max_width: f64) -> f64 {
    let width = s.size().width.min(max_width);
    draw_in_row(s, right - width, top, band, width);
    width
}

fn fill_row(r: NSRect) {
    NSColor::selectedContentBackgroundColor().setFill();
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(r, layout::ROW_RADIUS, layout::ROW_RADIUS).fill();
}

fn divider(y: f64, width: f64) {
    NSColor::separatorColor().setFill();
    let x = layout::PADDING + layout::ROW_PADDING_X;
    NSBezierPath::fillRect(rect(x, y, width - 2.0 * x, 1.0));
}

fn draw_candidates(
    bounds: NSRect,
    items: &[Item],
    selected: usize,
    locale: Locale,
    metrics: layout::Metrics,
) {
    use layout::{ANNOTATION_GAP, INDEX_GAP, PADDING, ROW_PADDING_X};
    let width = bounds.size.width;
    let page = layout::page(items.len(), selected);
    let (text_font, index_font, small_font) = (text_font(metrics), index_font(metrics), small_font(metrics));
    for row in 0..page.len {
        let item = &items[page.first + row];
        let top = PADDING + row as f64 * metrics.row_height;
        let is_selected = row == page.selected_row;
        let (fg, dim) = if is_selected {
            fill_row(rect(PADDING, top, width - 2.0 * PADDING, metrics.row_height));
            (NSColor::alternateSelectedControlTextColor(), NSColor::alternateSelectedControlTextColor())
        } else {
            (NSColor::labelColor(), NSColor::secondaryLabelColor())
        };
        let index_right = PADDING + ROW_PADDING_X + metrics.index_width;
        draw_right(
            &styled(&(row + 1).to_string(), &index_font, &dim),
            index_right,
            top,
            metrics.row_height,
            metrics.index_width,
        );
        let mut text_right = width - PADDING - ROW_PADDING_X;
        if let Some(annotation) = item.annotation {
            let label = styled(annotation.label(locale), &small_font, &dim);
            text_right -=
                draw_right(&label, text_right, top, metrics.row_height, metrics.annotation_max_width) + ANNOTATION_GAP;
        }
        let x = index_right + INDEX_GAP;
        draw_in_row(&styled(&item.text, &text_font, &fg), x, top, metrics.row_height, text_right - x);
    }
    if layout::show_footer(items.len()) {
        let top = PADDING + page.len as f64 * metrics.row_height + PADDING / 2.0;
        divider(top, width);
        let tertiary = NSColor::secondaryLabelColor();
        let x = PADDING + ROW_PADDING_X;
        draw_in_row(
            &styled(layout::footer_hint(locale), &small_font, &tertiary),
            x,
            top,
            metrics.footer_height,
            width / 2.0,
        );
        let position = styled(&layout::position_label(items.len(), selected), &small_font, &tertiary);
        draw_right(&position, width - x, top, metrics.footer_height, width / 2.0);
    }
}

fn draw_candidates_grid(
    bounds: NSRect,
    items: &[Item],
    selected: usize,
    locale: Locale,
    metrics: layout::Metrics,
    geom: layout::GridGeometry,
) {
    use layout::{ANNOTATION_GAP, GRID_CELL_PADDING_X, GRID_COLS, GRID_COL_GAP, PADDING, ROW_PADDING_X};
    let width = bounds.size.width;
    let page = layout::page_for(CandidateLayout::Grid, items.len(), selected);
    let (text_font, small_font) = (text_font(metrics), small_font(metrics));
    for idx in 0..page.len {
        let item = &items[page.first + idx];
        let row = idx / GRID_COLS;
        let col = idx % GRID_COLS;
        let cell_x = PADDING + col as f64 * (geom.cell_width + GRID_COL_GAP);
        let cell_y = PADDING + row as f64 * metrics.row_height;
        let (fg, dim) = if idx == page.selected_row {
            fill_row(rect(cell_x, cell_y, geom.cell_width, metrics.row_height));
            (NSColor::alternateSelectedControlTextColor(), NSColor::alternateSelectedControlTextColor())
        } else {
            (NSColor::labelColor(), NSColor::secondaryLabelColor())
        };
        let text_x = cell_x + GRID_CELL_PADDING_X;
        let mut text_right = cell_x + geom.cell_width - GRID_CELL_PADDING_X;
        if let Some(annotation) = item.annotation {
            let label = styled(annotation.label(locale), &small_font, &dim);
            text_right -= draw_right(
                &label,
                text_right,
                cell_y,
                metrics.row_height,
                metrics.grid_annotation_max_width,
            ) + ANNOTATION_GAP / 2.0;
        }
        draw_in_row(&styled(&item.text, &text_font, &fg), text_x, cell_y, metrics.row_height, text_right - text_x);
    }
    if layout::show_footer_for(CandidateLayout::Grid, items.len()) {
        let top = PADDING + geom.rows as f64 * metrics.row_height + PADDING / 2.0;
        divider(top, width);
        let tertiary = NSColor::secondaryLabelColor();
        let x = PADDING + ROW_PADDING_X;
        draw_in_row(
            &styled(layout::footer_hint_for(CandidateLayout::Grid, locale), &small_font, &tertiary),
            x,
            top,
            metrics.footer_height,
            width / 2.0,
        );
        let position = styled(&layout::position_label(items.len(), selected), &small_font, &tertiary);
        draw_right(&position, width - x, top, metrics.footer_height, width / 2.0);
    }
}

fn draw_prediction(
    bounds: NSRect,
    items: &[Item],
    selected: Option<usize>,
    locale: Locale,
    metrics: layout::Metrics,
) {
    use layout::{ANNOTATION_GAP, HEADER_GAP, PADDING, ROW_PADDING_X};
    let width = bounds.size.width;
    let (text_font, small_font) = (text_font(metrics), small_font(metrics));
    let x = PADDING + ROW_PADDING_X;
    let secondary = NSColor::secondaryLabelColor();
    draw_in_row(
        &styled(layout::prediction_title(locale), &small_font, &secondary),
        x,
        PADDING,
        metrics.header_height,
        width / 2.0,
    );
    let hint = styled(layout::prediction_hint(locale, selected.is_some()), &small_font, &NSColor::secondaryLabelColor());
    draw_right(&hint, width - x, PADDING, metrics.header_height, width / 2.0);
    divider(PADDING + metrics.header_height + 1.0, width);
    for (row, item) in items.iter().enumerate() {
        let top = PADDING + metrics.header_height + HEADER_GAP + row as f64 * metrics.row_height;
        let (fg, dim) = if selected == Some(row) {
            fill_row(rect(PADDING, top, width - 2.0 * PADDING, metrics.row_height));
            (NSColor::alternateSelectedControlTextColor(), NSColor::alternateSelectedControlTextColor())
        } else {
            (NSColor::labelColor(), NSColor::secondaryLabelColor())
        };
        let mut text_right = width - x;
        if let Some(annotation) = item.annotation {
            let label = styled(annotation.label(locale), &small_font, &dim);
            text_right -=
                draw_right(&label, text_right, top, metrics.row_height, metrics.annotation_max_width) + ANNOTATION_GAP;
        }
        draw_in_row(&styled(&item.text, &text_font, &fg), x, top, metrics.row_height, text_right - x);
    }
}

fn draw_hud(bounds: NSRect, symbol: &str) {
    // NSFontWeightSemibold.
    let font = NSFont::systemFontOfSize_weight(layout::FONT_HUD, 0.3);
    let s = styled(symbol, &font, &NSColor::labelColor());
    let size = s.size();
    s.drawAtPoint(NSPoint::new(
        (bounds.size.width - size.width) / 2.0,
        (bounds.size.height - size.height) / 2.0,
    ));
}

/// Width each row of `items` needs (for sizing the panel).
fn row_widths(items: &[Item], locale: Locale, metrics: layout::Metrics) -> Vec<f64> {
    let (text_font, small_font) = (text_font(metrics), small_font(metrics));
    let color = NSColor::labelColor();
    items
        .iter()
        .map(|item| {
            let text = styled(&item.text, &text_font, &color).size().width;
            let annotation = item.annotation.map(|a| styled(a.label(locale), &small_font, &color).size().width);
            metrics.row_width(text, annotation)
        })
        .collect()
}

/// Width each grid page's cells need (for sizing the panel).
fn grid_widths(items: &[Item], locale: Locale, metrics: layout::Metrics) -> Vec<f64> {
    let (text_font, small_font) = (text_font(metrics), small_font(metrics));
    let color = NSColor::labelColor();
    items
        .iter()
        .map(|item| {
            let text = styled(&item.text, &text_font, &color).size().width;
            let annotation = item.annotation.map(|a| styled(a.label(locale), &small_font, &color).size().width);
            metrics.grid_cell_width(text, annotation)
        })
        .collect()
}

fn content_layout(content: &Content) -> ((f64, f64), Option<layout::GridGeometry>) {
    match content {
        Content::Candidates { items, selected, locale, font_size, layout: candidate_layout } => {
            let metrics = layout::Metrics::for_size(*font_size);
            match candidate_layout {
                CandidateLayout::List => {
                    let page = layout::page(items.len(), *selected);
                    let widths = row_widths(&items[page.first..page.first + page.len], *locale, metrics);
                    (metrics.candidate_size(&widths, layout::show_footer(items.len())), None)
                }
                CandidateLayout::Grid => {
                    let page = layout::page_for(CandidateLayout::Grid, items.len(), *selected);
                    let widths = grid_widths(&items[page.first..page.first + page.len], *locale, metrics);
                    let geom =
                        metrics.grid_layout(&widths, layout::show_footer_for(CandidateLayout::Grid, items.len()));
                    ((geom.width, geom.height), Some(geom))
                }
            }
        }
        Content::Prediction { items, locale, font_size, .. } => {
            let metrics = layout::Metrics::for_size(*font_size);
            (metrics.prediction_size(&row_widths(items, *locale, metrics)), None)
        }
        Content::Hud { .. } => ((layout::HUD_SIZE, layout::HUD_SIZE), None),
    }
}

fn screens(mtm: MainThreadMarker) -> Vec<layout::Screen> {
    let to_rect = |r: NSRect| Rect::new(r.origin.x, r.origin.y, r.size.width, r.size.height);
    NSScreen::screens(mtm)
        .iter()
        .map(|s| layout::Screen { frame: to_rect(s.frame()), visible: to_rect(s.visibleFrame()) })
        .collect()
}

/// The panel window. One per process; it lives as long as the input method.
pub struct Panel {
    mtm: MainThreadMarker,
    window: Retained<NSPanel>,
    view: Retained<PanelView>,
}

impl Panel {
    pub fn new(mtm: MainThreadMarker) -> Self {
        let frame = rect(0.0, 0.0, layout::HUD_SIZE, layout::HUD_SIZE);
        let window = NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(mtm),
            frame,
            NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
            NSBackingStoreType::Buffered,
            false,
        );
        // SAFETY: plain AppKit setters on a fresh panel; the panel is kept
        // (not released on close) because `Panel` owns it.
        unsafe {
            window.setLevel(NSPopUpMenuWindowLevel);
            window.setReleasedWhenClosed(false);
        }
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
        window.setHasShadow(true);
        window.setHidesOnDeactivate(false);
        window.setFloatingPanel(true);
        window.setBecomesKeyOnlyIfNeeded(true);
        window.setAnimationBehavior(NSWindowAnimationBehavior::None);
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Transient
                | NSWindowCollectionBehavior::IgnoresCycle,
        );

        let background = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), frame);
        background.setMaterial(NSVisualEffectMaterial::Popover);
        background.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
        background.setState(NSVisualEffectState::Active);
        background.setWantsLayer(true);
        // SAFETY: a layer-backed view has a CALayer; these are CALayer setters.
        unsafe {
            let layer: *mut AnyObject = msg_send![&*background, layer];
            if !layer.is_null() {
                let _: () = msg_send![layer, setCornerRadius: layout::PANEL_RADIUS];
                let _: () = msg_send![layer, setMasksToBounds: true];
            }
        }

        let view = PanelView::new(mtm, frame);
        view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
        background.addSubview(&view);
        window.setContentView(Some(&background));
        Panel { mtm, window, view }
    }

    /// Shows `content` next to `anchor` (AppKit screen coordinates).
    pub fn show(&self, content: Content, anchor: Rect) {
        let ((width, height), grid_geom) = content_layout(&content);
        let visible = layout::screen_for(&screens(self.mtm), anchor).unwrap_or(anchor);
        let (x, y) = layout::place(anchor, width, height, visible);
        let is_hud = matches!(content, Content::Hud { .. });
        self.view.ivars().grid_geom.set(grid_geom);
        *self.view.ivars().content.borrow_mut() = Some(content);
        self.window.setFrame_display(rect(x, y, width, height), false);
        self.view.setNeedsDisplay(true);
        self.window.invalidateShadow();
        self.window.orderFrontRegardless();
        // SAFETY: `hideHud:` is defined on PanelView and takes one object.
        unsafe {
            NSObject_cancel_hide(&self.view);
            if is_hud {
                self.view.performSelector_withObject_afterDelay(sel!(hideHud:), None, HUD_SECONDS);
            }
        }
    }

    pub fn hide(&self) {
        // SAFETY: as in `show`.
        unsafe { NSObject_cancel_hide(&self.view) };
        self.window.orderOut(None);
        self.view.ivars().grid_geom.set(None);
        *self.view.ivars().content.borrow_mut() = None;
    }
}

/// Cancels a pending `hideHud:` on `view`.
///
/// # Safety
/// `view` must be a PanelView (which defines `hideHud:`).
#[allow(non_snake_case)]
unsafe fn NSObject_cancel_hide(view: &PanelView) {
    // SAFETY: `+[NSObject cancelPreviousPerformRequestsWithTarget:selector:object:]`.
    unsafe {
        let class = objc2::runtime::AnyClass::get(c"NSObject").expect("NSObject");
        let _: () = msg_send![
            class,
            cancelPreviousPerformRequestsWithTarget: view,
            selector: sel!(hideHud:),
            object: std::ptr::null::<AnyObject>()
        ];
    }
}
