//! The candidate panel: one non-activating NSPanel in the input method's own
//! process, with a vibrancy background and a view that draws the candidate
//! list, the prediction list or the input-mode HUD with AppKit text drawing.
//! Colors are system colors, so light/dark mode and the accent color follow
//! the system; the view redraws when they change.
//!
//! The view draws on the CPU into one bitmap that becomes its layer's
//! contents (`updateLayer`), not in `drawRect:`: Core Animation draws a
//! `drawRect:` view on the GPU, which kept about 70 MB of graphics memory
//! while the panel was in use (docs/design.md §14).

use std::cell::{Cell, RefCell};

use block2::StackBlock;
use ime_core::{CandidateFontSize, CandidateLayout};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAppearanceCustomization as _, NSAttributedStringNSStringDrawing as _,
    NSAutoresizingMaskOptions, NSBackingStoreType, NSBezierPath, NSColor, NSEvent, NSFont,
    NSFontAttributeName, NSForegroundColorAttributeName, NSGraphicsContext, NSLineBreakMode,
    NSMutableParagraphStyle, NSPanel, NSParagraphStyleAttributeName, NSPopUpMenuWindowLevel,
    NSScreen, NSSystemColorsDidChangeNotification, NSView, NSVisualEffectBlendingMode,
    NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView, NSWindowAnimationBehavior,
    NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_core_foundation::{CFRetained, CFType, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextCreateImage, CGBitmapContextGetColorSpace, CGColorSpace,
    CGContext, CGImageAlphaInfo, CGImageByteOrderInfo, kCGColorSpaceSRGB,
};
use objc2_foundation::{
    NSAttributedString, NSAttributedStringKey, NSDictionary, NSNotification, NSNotificationCenter,
    NSObjectNSDelayedPerforming as _, NSPoint, NSRect, NSSize, NSString,
};

use super::backing::{BackingSlot, BackingSpec};
use super::layout::{self, Item, Locale, Rect};

/// The panel bitmap's pixel format: 8 bits per channel, premultiplied BGRA
/// (32-bit little-endian, alpha first), the native format for Core Animation.
const BITMAP_INFO: u32 =
    CGImageByteOrderInfo::Order32Little.0 | CGImageAlphaInfo::PremultipliedFirst.0;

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
    Prediction {
        items: Vec<Item>,
        selected: Option<usize>,
        locale: Locale,
        font_size: CandidateFontSize,
    },
    Hud {
        symbol: &'static str,
    },
}

/// A page's layout depends on these, but not on which item is selected
/// within the page.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PageLayoutKey {
    Candidates {
        page_first: usize,
        page_items: Vec<Item>,
        show_footer: bool,
        locale: Locale,
        font_size: CandidateFontSize,
        layout: CandidateLayout,
    },
    Prediction {
        items: Vec<Item>,
        locale: Locale,
        font_size: CandidateFontSize,
    },
    Hud,
}

impl PageLayoutKey {
    fn from_content(content: &Content) -> Self {
        match content {
            Content::Candidates {
                items,
                selected,
                locale,
                font_size,
                layout: candidate_layout,
            } => {
                let page = layout::page_for(*candidate_layout, items.len(), *selected);
                PageLayoutKey::Candidates {
                    page_first: page.first,
                    page_items: items[page.first..page.first + page.len].to_vec(),
                    show_footer: layout::show_footer_for(*candidate_layout, items.len()),
                    locale: *locale,
                    font_size: *font_size,
                    layout: *candidate_layout,
                }
            }
            Content::Prediction {
                items,
                locale,
                font_size,
                ..
            } => PageLayoutKey::Prediction {
                items: items.clone(),
                locale: *locale,
                font_size: *font_size,
            },
            Content::Hud { .. } => PageLayoutKey::Hud,
        }
    }
}

type TextAttributes = Retained<NSDictionary<NSAttributedStringKey, AnyObject>>;
type CachedPageLayout = (PageLayoutKey, PageLayout);

#[derive(Debug, Clone, Copy)]
struct ItemSizes {
    text: NSSize,
    annotation: Option<NSSize>,
}

#[derive(Debug, Clone)]
struct PageLayout {
    size: (f64, f64),
    grid_geom: Option<layout::GridGeometry>,
    item_sizes: Vec<ItemSizes>,
}

/// AppKit attributes for one text appearance, built once per font size.
///
/// The system colors stay dynamic (AppKit resolves them when drawing), so a
/// light/dark mode switch keeps working without rebuilding the cache.
struct StyleCache {
    font_size: CandidateFontSize,
    text_normal: TextAttributes,
    text_selected: TextAttributes,
    small_normal: TextAttributes,
    small_selected: TextAttributes,
    small_secondary: TextAttributes,
    paragraph: Retained<NSMutableParagraphStyle>,
    number_normal: [Retained<NSAttributedString>; 9],
    number_selected: [Retained<NSAttributedString>; 9],
    number_sizes: [NSSize; 9],
}

impl StyleCache {
    fn new(font_size: CandidateFontSize) -> Self {
        let metrics = layout::Metrics::for_size(font_size);
        let paragraph = NSMutableParagraphStyle::new();
        paragraph.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        let text = text_font(metrics);
        let index = index_font(metrics);
        let small = small_font(metrics);
        let index_normal = attributes(&index, &NSColor::secondaryLabelColor(), &paragraph);
        let index_selected = attributes(
            &index,
            &NSColor::alternateSelectedControlTextColor(),
            &paragraph,
        );
        let number_normal: [Retained<NSAttributedString>; 9] = std::array::from_fn(|i| {
            styled_ns(&NSString::from_str(&(i + 1).to_string()), &index_normal)
        });
        let number_selected: [Retained<NSAttributedString>; 9] = std::array::from_fn(|i| {
            styled_ns(&NSString::from_str(&(i + 1).to_string()), &index_selected)
        });
        let number_sizes: [NSSize; 9] = std::array::from_fn(|i| number_normal[i].size());
        StyleCache {
            font_size,
            text_normal: attributes(&text, &NSColor::labelColor(), &paragraph),
            text_selected: attributes(
                &text,
                &NSColor::alternateSelectedControlTextColor(),
                &paragraph,
            ),
            small_normal: attributes(&small, &NSColor::labelColor(), &paragraph),
            small_selected: attributes(
                &small,
                &NSColor::alternateSelectedControlTextColor(),
                &paragraph,
            ),
            small_secondary: attributes(&small, &NSColor::secondaryLabelColor(), &paragraph),
            paragraph,
            number_normal,
            number_selected,
            number_sizes,
        }
    }
}

pub struct ViewIvars {
    content: RefCell<Option<Content>>,
    grid_geom: Cell<Option<layout::GridGeometry>>,
    style_cache: RefCell<Option<StyleCache>>,
    item_sizes: RefCell<Vec<ItemSizes>>,
    /// The one bitmap the view draws into, reused while its pixel size holds.
    backing: RefCell<BackingSlot<CFRetained<CGContext>>>,
    /// sRGB (device RGB if that is unavailable), for when the window has no
    /// color space; `None` then draws nothing.
    fallback_color_space: Option<CFRetained<CGColorSpace>>,
}

/// Restores a CGContext's graphics state when dropped (also on a panic).
struct GStateGuard<'a>(&'a CGContext);

impl<'a> GStateGuard<'a> {
    fn save(ctx: &'a CGContext) -> Self {
        CGContext::save_g_state(Some(ctx));
        GStateGuard(ctx)
    }
}

impl Drop for GStateGuard<'_> {
    fn drop(&mut self) {
        CGContext::restore_g_state(Some(self.0));
    }
}

/// Makes `gc` AppKit's current graphics context until dropped (also on a panic).
struct GraphicsContextGuard;

impl GraphicsContextGuard {
    fn push(gc: &NSGraphicsContext) -> Self {
        NSGraphicsContext::saveGraphicsState_class();
        NSGraphicsContext::setCurrentContext(Some(gc));
        GraphicsContextGuard
    }
}

impl Drop for GraphicsContextGuard {
    fn drop(&mut self) {
        NSGraphicsContext::restoreGraphicsState_class();
    }
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "KajikiPanelView"]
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

        /// Draw through `updateLayer` (the CPU bitmap), never `drawRect:`.
        #[unsafe(method(wantsUpdateLayer))]
        fn wants_update_layer(&self) -> bool {
            true
        }

        #[unsafe(method(updateLayer))]
        fn update_layer(&self) {
            // A panic must not unwind into AppKit (it would abort the input
            // method); the hook logs where it happened and the frame stays blank.
            let _interval = crate::signpost::interval(crate::signpost::Name::Draw);
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.update_layer_inner();
            }));
        }

        /// Light/dark mode or increased contrast changed.
        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn view_did_change_effective_appearance(&self) {
            // SAFETY: an NSView callback without arguments; the superclass runs first.
            unsafe {
                let _: () = msg_send![super(self), viewDidChangeEffectiveAppearance];
            }
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.redraw_if_shown();
            }));
        }

        /// The window moved to a display with another backing scale.
        #[unsafe(method(viewDidChangeBackingProperties))]
        fn view_did_change_backing_properties(&self) {
            // SAFETY: an NSView callback without arguments; the superclass runs first.
            unsafe {
                let _: () = msg_send![super(self), viewDidChangeBackingProperties];
            }
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.redraw_if_shown();
            }));
        }

        /// The accent or another system color changed
        /// (`NSSystemColorsDidChangeNotification`, registered in `Panel::new`).
        #[unsafe(method(systemColorsDidChange:))]
        fn system_colors_did_change(&self, _notification: Option<&NSNotification>) {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.redraw_if_shown();
            }));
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
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let is_hud =
                    matches!(self.ivars().content.borrow().as_ref(), Some(Content::Hud { .. }));
                if is_hud && let Some(window) = self.window() {
                    window.orderOut(None);
                    self.ivars().grid_geom.set(None);
                    *self.ivars().content.borrow_mut() = None;
                    self.ivars().item_sizes.borrow_mut().clear();
                    self.release_backing();
                }
            }));
        }
    }
);

impl PanelView {
    fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ViewIvars {
            content: RefCell::new(None),
            grid_geom: Cell::new(None),
            style_cache: RefCell::new(None),
            item_sizes: RefCell::new(Vec::new()),
            backing: RefCell::new(BackingSlot::new()),
            fallback_color_space: CGColorSpace::with_name(Some(
                // SAFETY: a constant CoreGraphics exports for the process's life.
                unsafe { kCGColorSpaceSRGB },
            ))
            .or_else(CGColorSpace::new_device_rgb),
        });
        // SAFETY: NSView's designated initializer.
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    fn redraw_if_shown(&self) {
        if self.ivars().content.borrow().is_some() {
            self.setNeedsDisplay(true);
        }
    }

    /// Drops the bitmap and the layer's image (the panel is hidden).
    fn release_backing(&self) {
        self.ivars().backing.borrow_mut().clear();
        if let Some(layer) = self.layer() {
            // SAFETY: `contents` accepts nil, which removes the image.
            unsafe { layer.setContents(None) };
        }
    }

    /// The bitmap context for `spec` in `color_space`: the kept one if its
    /// pixel size and color space match, otherwise a new one (the old one is
    /// dropped first). The slot is not borrowed once this returns, so drawing
    /// cannot run into it.
    fn backing_context(
        &self,
        spec: BackingSpec,
        color_space: &CGColorSpace,
    ) -> Option<CFRetained<CGContext>> {
        let mut slot = self.ivars().backing.borrow_mut();
        let other_space = slot.get().is_some_and(|ctx| {
            CGBitmapContextGetColorSpace(Some(ctx)).as_deref() != Some(color_space)
        });
        if other_space {
            slot.clear();
        }
        slot.get_or_create(spec, |width, height| {
            // SAFETY: a null data pointer lets CoreGraphics allocate and own the
            // pixels; width and height are at least 1 and capped by BackingSpec;
            // 8 bits per component with bytes_per_row 0 (CoreGraphics picks an
            // aligned stride) and BITMAP_INFO is a supported RGB format.
            unsafe {
                CGBitmapContextCreate(
                    std::ptr::null_mut(),
                    width,
                    height,
                    8,
                    0,
                    Some(color_space),
                    BITMAP_INFO,
                )
            }
        })
        .cloned()
    }

    /// Draws the content on the CPU into the bitmap and hands the image to the
    /// layer. Anything that fails leaves the layer empty (a blank frame).
    fn update_layer_inner(&self) {
        let Some(layer) = self.layer() else {
            return;
        };
        if self.ivars().content.borrow().is_none() {
            self.release_backing();
            return;
        }
        let bounds = self.bounds();
        let scale = self.window().map_or(1.0, |w| w.backingScaleFactor());
        let Some(spec) = BackingSpec::for_bounds(bounds.size.width, bounds.size.height, scale)
        else {
            self.release_backing();
            return;
        };
        // Draw in the window's (the display's) color space: an image in any
        // other one is converted pixel by pixel on every commit.
        let window_space = self
            .window()
            .and_then(|w| w.colorSpace())
            .and_then(|space| space.CGColorSpace());
        let Some(color_space) = window_space
            .as_deref()
            .or(self.ivars().fallback_color_space.as_deref())
        else {
            return;
        };
        // Let go of the previous frame's image first: while the layer holds
        // it, drawing into the shared bitmap would copy it.
        // SAFETY: `contents` accepts nil.
        unsafe { layer.setContents(None) };
        let Some(ctx) = self.backing_context(spec, color_space) else {
            return;
        };
        let drew = Cell::new(false);
        let block = StackBlock::new(|| {
            // Called through an Objective-C block: a panic must stop here.
            let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _gstate = GStateGuard::save(&ctx);
                CGContext::clear_rect(
                    Some(&ctx),
                    CGRect::new(
                        CGPoint::new(0.0, 0.0),
                        CGSize::new(spec.pixel_width as f64, spec.pixel_height as f64),
                    ),
                );
                // Points, top-left origin (the view is flipped), as drawRect: had.
                CGContext::translate_ctm(Some(&ctx), 0.0, spec.pixel_height as f64);
                CGContext::scale_ctm(Some(&ctx), spec.scale_x, -spec.scale_y);
                if bounds.origin.x != 0.0 || bounds.origin.y != 0.0 {
                    CGContext::translate_ctm(Some(&ctx), -bounds.origin.x, -bounds.origin.y);
                }
                let gc = NSGraphicsContext::graphicsContextWithCGContext_flipped(&ctx, true);
                let _current = GraphicsContextGuard::push(&gc);
                self.draw();
            }));
            drew.set(ok.is_ok());
        });
        // Dynamic system colors resolve against the view's appearance.
        self.effectiveAppearance()
            .performAsCurrentDrawingAppearance(&block);
        if !drew.get() {
            return;
        }
        if let Some(image) = CGBitmapContextCreateImage(Some(&ctx)) {
            let image: &CFType = &image;
            // SAFETY: `contents` takes a CGImage, passed as an object.
            unsafe { layer.setContents(Some(image.as_ref())) };
            layer.setContentsScale(spec.contents_scale);
        }
    }

    /// Runs `f` with the style cache for `font_size`, rebuilding it only when
    /// the size changed.
    fn with_style_cache<R>(
        &self,
        font_size: CandidateFontSize,
        f: impl FnOnce(&StyleCache) -> R,
    ) -> R {
        let mut cache = self.ivars().style_cache.borrow_mut();
        if cache.as_ref().is_none_or(|c| c.font_size != font_size) {
            *cache = Some(StyleCache::new(font_size));
        }
        f(cache.as_ref().expect("the style cache was just filled"))
    }

    fn draw(&self) {
        let bounds = self.bounds();
        let content = self.ivars().content.borrow();
        let Some(content) = content.as_ref() else {
            return;
        };
        let item_sizes = self.ivars().item_sizes.borrow();
        match content {
            Content::Candidates {
                items,
                selected,
                locale,
                font_size,
                layout: candidate_layout,
            } => {
                let metrics = layout::Metrics::for_size(*font_size);
                self.with_style_cache(*font_size, |styles| {
                    let env = DrawEnv {
                        bounds,
                        locale: *locale,
                        metrics,
                        styles,
                        item_sizes: &item_sizes,
                    };
                    match candidate_layout {
                        CandidateLayout::List => {
                            draw_candidates(&env, items, *selected);
                        }
                        CandidateLayout::Grid => {
                            if let Some(geom) = self.ivars().grid_geom.get() {
                                draw_candidates_grid(&env, items, *selected, geom);
                            }
                        }
                    }
                });
            }
            Content::Prediction {
                items,
                selected,
                locale,
                font_size,
            } => {
                let metrics = layout::Metrics::for_size(*font_size);
                self.with_style_cache(*font_size, |styles| {
                    let env = DrawEnv {
                        bounds,
                        locale: *locale,
                        metrics,
                        styles,
                        item_sizes: &item_sizes,
                    };
                    draw_prediction(&env, items, *selected);
                });
            }
            Content::Hud { symbol } => {
                // The HUD font is fixed; any cache supplies the paragraph style.
                self.with_style_cache(CandidateFontSize::Medium, |styles| {
                    draw_hud(bounds, symbol, styles);
                });
            }
        }
        // Hairline border inside the rounded panel edge.
        let edge = inset(bounds, 0.5);
        let outline = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
            edge,
            layout::PANEL_RADIUS,
            layout::PANEL_RADIUS,
        );
        outline.setLineWidth(1.0);
        NSColor::separatorColor().setStroke();
        outline.stroke();
    }
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w.max(0.0), h.max(0.0)))
}

fn inset(r: NSRect, d: f64) -> NSRect {
    rect(
        r.origin.x + d,
        r.origin.y + d,
        r.size.width - 2.0 * d,
        r.size.height - 2.0 * d,
    )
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

/// Attributes for `font` and `color`, truncated with "…" in a narrower rect.
fn attributes(
    font: &NSFont,
    color: &NSColor,
    paragraph: &NSMutableParagraphStyle,
) -> TextAttributes {
    // SAFETY: these are AppKit's attribute-key constants.
    let keys: [&NSAttributedStringKey; 3] = unsafe {
        [
            NSFontAttributeName,
            NSForegroundColorAttributeName,
            NSParagraphStyleAttributeName,
        ]
    };
    let values: [&AnyObject; 3] = [font, color, paragraph];
    NSDictionary::from_slices(&keys, &values)
}

/// `text` with `attrs`; cut with "…" when drawn into a narrower rect.
fn styled_with_attrs(
    text: &str,
    attrs: &NSDictionary<NSAttributedStringKey, AnyObject>,
) -> Retained<NSAttributedString> {
    styled_ns(&NSString::from_str(text), attrs)
}

/// `text` with `attrs`, without converting an already built `NSString`.
fn styled_ns(
    text: &NSString,
    attrs: &NSDictionary<NSAttributedStringKey, AnyObject>,
) -> Retained<NSAttributedString> {
    // SAFETY: the attribute values have the types AppKit expects for these keys.
    unsafe { NSAttributedString::new_with_attributes(text, attrs) }
}

/// Draws `s` vertically centered in the row band starting at `top`, from `x`,
/// at most `width` wide.
fn draw_in_row(s: &NSAttributedString, x: f64, top: f64, band: f64, width: f64) {
    draw_in_row_sized(s, s.size(), x, top, band, width);
}

/// Draws `s` right-aligned to `right`, at most `max_width` wide; returns the
/// width used.
fn draw_right(s: &NSAttributedString, right: f64, top: f64, band: f64, max_width: f64) -> f64 {
    draw_right_sized(s, s.size(), right, top, band, max_width)
}

/// Draws `s` with an already measured `size`, right-aligned to `right`, at
/// most `max_width` wide; returns the width used.
fn draw_right_sized(
    s: &NSAttributedString,
    size: NSSize,
    right: f64,
    top: f64,
    band: f64,
    max_width: f64,
) -> f64 {
    let width = size.width.min(max_width);
    draw_in_row_sized(s, size, right - width, top, band, width);
    width
}

/// Draws `s` with an already measured `size`, vertically centered in the row
/// band starting at `top`, from `x`, at most `width` wide.
fn draw_in_row_sized(
    s: &NSAttributedString,
    size: NSSize,
    x: f64,
    top: f64,
    band: f64,
    width: f64,
) {
    s.drawInRect(rect(
        x,
        top + (band - size.height) / 2.0,
        width,
        size.height,
    ));
}

fn fill_row(r: NSRect) {
    NSColor::selectedContentBackgroundColor().setFill();
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
        r,
        layout::ROW_RADIUS,
        layout::ROW_RADIUS,
    )
    .fill();
}

fn divider(y: f64, width: f64) {
    NSColor::separatorColor().setFill();
    let x = layout::PADDING + layout::ROW_PADDING_X;
    NSBezierPath::fillRect(rect(x, y, width - 2.0 * x, 1.0));
}

struct DrawEnv<'a> {
    bounds: NSRect,
    locale: Locale,
    metrics: layout::Metrics,
    styles: &'a StyleCache,
    item_sizes: &'a [ItemSizes],
}

fn draw_candidates(env: &DrawEnv<'_>, items: &[Item], selected: usize) {
    use layout::{ANNOTATION_GAP, INDEX_GAP, PADDING, ROW_PADDING_X};
    let width = env.bounds.size.width;
    let locale = env.locale;
    let metrics = env.metrics;
    let styles = env.styles;
    let item_sizes = env.item_sizes;
    let page = layout::page(items.len(), selected);
    for row in 0..page.len {
        let item = &items[page.first + row];
        let top = PADDING + row as f64 * metrics.row_height;
        let is_selected = row == page.selected_row;
        let (text_attrs, small_attrs) = if is_selected {
            fill_row(rect(
                PADDING,
                top,
                width - 2.0 * PADDING,
                metrics.row_height,
            ));
            (&styles.text_selected, &styles.small_selected)
        } else {
            (&styles.text_normal, &styles.small_secondary)
        };
        let index_right = PADDING + ROW_PADDING_X + metrics.index_width;
        let num = if is_selected {
            &styles.number_selected[row]
        } else {
            &styles.number_normal[row]
        };
        draw_right_sized(
            num,
            styles.number_sizes[row],
            index_right,
            top,
            metrics.row_height,
            metrics.index_width,
        );
        let mut text_right = width - PADDING - ROW_PADDING_X;
        if let Some(annotation) = item.annotation {
            let label = styled_with_attrs(annotation.label(locale), small_attrs);
            let annotation_width = match item_sizes.get(row).and_then(|s| s.annotation) {
                Some(size) => draw_right_sized(
                    &label,
                    size,
                    text_right,
                    top,
                    metrics.row_height,
                    metrics.annotation_max_width,
                ),
                None => draw_right(
                    &label,
                    text_right,
                    top,
                    metrics.row_height,
                    metrics.annotation_max_width,
                ),
            };
            text_right -= annotation_width + ANNOTATION_GAP;
        }
        let x = index_right + INDEX_GAP;
        let text = styled_with_attrs(&item.text, text_attrs);
        match item_sizes.get(row) {
            Some(size) => {
                draw_in_row_sized(&text, size.text, x, top, metrics.row_height, text_right - x)
            }
            None => draw_in_row(&text, x, top, metrics.row_height, text_right - x),
        }
    }
    if layout::show_footer(items.len()) {
        let top = PADDING + page.len as f64 * metrics.row_height + PADDING / 2.0;
        divider(top, width);
        let x = PADDING + ROW_PADDING_X;
        draw_in_row(
            &styled_with_attrs(layout::footer_hint(locale), &styles.small_secondary),
            x,
            top,
            metrics.footer_height,
            width / 2.0,
        );
        let position = styled_with_attrs(
            &layout::position_label(items.len(), selected),
            &styles.small_secondary,
        );
        draw_right(
            &position,
            width - x,
            top,
            metrics.footer_height,
            width / 2.0,
        );
    }
}

fn draw_candidates_grid(
    env: &DrawEnv<'_>,
    items: &[Item],
    selected: usize,
    geom: layout::GridGeometry,
) {
    use layout::{
        ANNOTATION_GAP, GRID_CELL_PADDING_X, GRID_COL_GAP, GRID_COLS, PADDING, ROW_PADDING_X,
    };
    let width = env.bounds.size.width;
    let locale = env.locale;
    let metrics = env.metrics;
    let styles = env.styles;
    let item_sizes = env.item_sizes;
    let page = layout::page_for(CandidateLayout::Grid, items.len(), selected);
    for idx in 0..page.len {
        let item = &items[page.first + idx];
        let row = idx / GRID_COLS;
        let col = idx % GRID_COLS;
        let cell_x = PADDING + col as f64 * (geom.cell_width + GRID_COL_GAP);
        let cell_y = PADDING + row as f64 * metrics.row_height;
        let (text_attrs, small_attrs) = if idx == page.selected_row {
            fill_row(rect(cell_x, cell_y, geom.cell_width, metrics.row_height));
            (&styles.text_selected, &styles.small_selected)
        } else {
            (&styles.text_normal, &styles.small_secondary)
        };
        let text_x = cell_x + GRID_CELL_PADDING_X;
        let mut text_right = cell_x + geom.cell_width - GRID_CELL_PADDING_X;
        if let Some(annotation) = item.annotation {
            let label = styled_with_attrs(annotation.label(locale), small_attrs);
            let annotation_width = match item_sizes.get(idx).and_then(|s| s.annotation) {
                Some(size) => draw_right_sized(
                    &label,
                    size,
                    text_right,
                    cell_y,
                    metrics.row_height,
                    metrics.grid_annotation_max_width,
                ),
                None => draw_right(
                    &label,
                    text_right,
                    cell_y,
                    metrics.row_height,
                    metrics.grid_annotation_max_width,
                ),
            };
            text_right -= annotation_width + ANNOTATION_GAP / 2.0;
        }
        let text = styled_with_attrs(&item.text, text_attrs);
        match item_sizes.get(idx) {
            Some(size) => draw_in_row_sized(
                &text,
                size.text,
                text_x,
                cell_y,
                metrics.row_height,
                text_right - text_x,
            ),
            None => draw_in_row(
                &text,
                text_x,
                cell_y,
                metrics.row_height,
                text_right - text_x,
            ),
        }
    }
    if layout::show_footer_for(CandidateLayout::Grid, items.len()) {
        let top = PADDING + geom.rows as f64 * metrics.row_height + PADDING / 2.0;
        divider(top, width);
        let x = PADDING + ROW_PADDING_X;
        draw_in_row(
            &styled_with_attrs(
                layout::footer_hint_for(CandidateLayout::Grid, locale),
                &styles.small_secondary,
            ),
            x,
            top,
            metrics.footer_height,
            width / 2.0,
        );
        let position = styled_with_attrs(
            &layout::position_label(items.len(), selected),
            &styles.small_secondary,
        );
        draw_right(
            &position,
            width - x,
            top,
            metrics.footer_height,
            width / 2.0,
        );
    }
}

fn draw_prediction(env: &DrawEnv<'_>, items: &[Item], selected: Option<usize>) {
    use layout::{ANNOTATION_GAP, HEADER_GAP, PADDING, ROW_PADDING_X};
    let width = env.bounds.size.width;
    let locale = env.locale;
    let metrics = env.metrics;
    let styles = env.styles;
    let item_sizes = env.item_sizes;
    let x = PADDING + ROW_PADDING_X;
    draw_in_row(
        &styled_with_attrs(layout::prediction_title(locale), &styles.small_secondary),
        x,
        PADDING,
        metrics.header_height,
        width / 2.0,
    );
    let hint = styled_with_attrs(
        layout::prediction_hint(locale, selected.is_some()),
        &styles.small_secondary,
    );
    draw_right(
        &hint,
        width - x,
        PADDING,
        metrics.header_height,
        width / 2.0,
    );
    divider(PADDING + metrics.header_height + 1.0, width);
    for (row, item) in items.iter().enumerate() {
        let top = PADDING + metrics.header_height + HEADER_GAP + row as f64 * metrics.row_height;
        let (text_attrs, small_attrs) = if selected == Some(row) {
            fill_row(rect(
                PADDING,
                top,
                width - 2.0 * PADDING,
                metrics.row_height,
            ));
            (&styles.text_selected, &styles.small_selected)
        } else {
            (&styles.text_normal, &styles.small_secondary)
        };
        let mut text_right = width - x;
        if let Some(annotation) = item.annotation {
            let label = styled_with_attrs(annotation.label(locale), small_attrs);
            let annotation_width = match item_sizes.get(row).and_then(|s| s.annotation) {
                Some(size) => draw_right_sized(
                    &label,
                    size,
                    text_right,
                    top,
                    metrics.row_height,
                    metrics.annotation_max_width,
                ),
                None => draw_right(
                    &label,
                    text_right,
                    top,
                    metrics.row_height,
                    metrics.annotation_max_width,
                ),
            };
            text_right -= annotation_width + ANNOTATION_GAP;
        }
        let text = styled_with_attrs(&item.text, text_attrs);
        match item_sizes.get(row) {
            Some(size) => {
                draw_in_row_sized(&text, size.text, x, top, metrics.row_height, text_right - x)
            }
            None => draw_in_row(&text, x, top, metrics.row_height, text_right - x),
        }
    }
}

fn draw_hud(bounds: NSRect, symbol: &str, styles: &StyleCache) {
    // NSFontWeightSemibold.
    let font = NSFont::systemFontOfSize_weight(layout::FONT_HUD, 0.3);
    let attrs = attributes(&font, &NSColor::labelColor(), &styles.paragraph);
    let s = styled_with_attrs(symbol, &attrs);
    let size = s.size();
    s.drawAtPoint(NSPoint::new(
        (bounds.size.width - size.width) / 2.0,
        (bounds.size.height - size.height) / 2.0,
    ));
}

/// Measured text and annotation sizes for each item (reused when drawing).
fn measure_items(items: &[Item], locale: Locale, styles: &StyleCache) -> Vec<ItemSizes> {
    items
        .iter()
        .map(|item| {
            let text = styled_with_attrs(&item.text, &styles.text_normal).size();
            let annotation = item
                .annotation
                .map(|a| styled_with_attrs(a.label(locale), &styles.small_normal).size());
            ItemSizes { text, annotation }
        })
        .collect()
}

fn content_layout(content: &Content, styles: &StyleCache) -> PageLayout {
    match content {
        Content::Candidates {
            items,
            selected,
            locale,
            font_size,
            layout: candidate_layout,
        } => {
            let metrics = layout::Metrics::for_size(*font_size);
            match candidate_layout {
                CandidateLayout::List => {
                    let page = layout::page(items.len(), *selected);
                    let item_sizes =
                        measure_items(&items[page.first..page.first + page.len], *locale, styles);
                    let widths: Vec<f64> = item_sizes
                        .iter()
                        .map(|s| metrics.row_width(s.text.width, s.annotation.map(|a| a.width)))
                        .collect();
                    PageLayout {
                        size: metrics.candidate_size(&widths, layout::show_footer(items.len())),
                        grid_geom: None,
                        item_sizes,
                    }
                }
                CandidateLayout::Grid => {
                    let page = layout::page_for(CandidateLayout::Grid, items.len(), *selected);
                    let item_sizes =
                        measure_items(&items[page.first..page.first + page.len], *locale, styles);
                    let widths: Vec<f64> = item_sizes
                        .iter()
                        .map(|s| {
                            metrics.grid_cell_width(s.text.width, s.annotation.map(|a| a.width))
                        })
                        .collect();
                    let geom = metrics.grid_layout(
                        &widths,
                        layout::show_footer_for(CandidateLayout::Grid, items.len()),
                    );
                    PageLayout {
                        size: (geom.width, geom.height),
                        grid_geom: Some(geom),
                        item_sizes,
                    }
                }
            }
        }
        Content::Prediction {
            items,
            locale,
            font_size,
            ..
        } => {
            let metrics = layout::Metrics::for_size(*font_size);
            let item_sizes = measure_items(items, *locale, styles);
            let widths: Vec<f64> = item_sizes
                .iter()
                .map(|s| metrics.row_width(s.text.width, s.annotation.map(|a| a.width)))
                .collect();
            PageLayout {
                size: metrics.prediction_size(&widths),
                grid_geom: None,
                item_sizes,
            }
        }
        Content::Hud { .. } => PageLayout {
            size: (layout::HUD_SIZE, layout::HUD_SIZE),
            grid_geom: None,
            item_sizes: Vec::new(),
        },
    }
}

fn screens(mtm: MainThreadMarker) -> Vec<layout::Screen> {
    let to_rect = |r: NSRect| Rect::new(r.origin.x, r.origin.y, r.size.width, r.size.height);
    NSScreen::screens(mtm)
        .iter()
        .map(|s| layout::Screen {
            frame: to_rect(s.frame()),
            visible: to_rect(s.visibleFrame()),
        })
        .collect()
}

/// The panel window. One per process; it lives as long as the input method.
pub struct Panel {
    mtm: MainThreadMarker,
    window: Retained<NSPanel>,
    view: Retained<PanelView>,
    visible: Cell<bool>,
    last_anchor: Cell<Option<Rect>>,
    last_frame: Cell<Option<Rect>>,
    last_page_layout: RefCell<Option<CachedPageLayout>>,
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
        if let Some(layer) = background.layer() {
            layer.setCornerRadius(layout::PANEL_RADIUS);
            layer.setMasksToBounds(true);
        }

        let view = PanelView::new(mtm, frame);
        view.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        // Its own layer, whose contents are the CPU-drawn bitmap.
        view.setWantsLayer(true);
        background.addSubview(&view);
        window.setContentView(Some(&background));
        // SAFETY: PanelView defines `systemColorsDidChange:` taking the
        // notification; the name is an AppKit constant; `Panel`'s Drop removes
        // the observer before the view can go away.
        unsafe {
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                &view,
                sel!(systemColorsDidChange:),
                Some(NSSystemColorsDidChangeNotification),
                None,
            );
        }
        Panel {
            mtm,
            window,
            view,
            visible: Cell::new(false),
            last_anchor: Cell::new(None),
            last_frame: Cell::new(None),
            last_page_layout: RefCell::new(None),
        }
    }

    /// Shows `content` next to `anchor` (AppKit screen coordinates).
    pub fn show(&self, content: Content, anchor: Rect) {
        let is_hud = matches!(content, Content::Hud { .. });
        // The view's content is the truth for "is a panel on screen": the HUD
        // timer hides it without going through this struct.
        let showing = self.view.ivars().content.borrow().is_some();
        if !is_hud
            && self.visible.get()
            && showing
            && self.last_anchor.get() == Some(anchor)
            && self.view.ivars().content.borrow().as_ref() == Some(&content)
        {
            return;
        }
        let page_key = PageLayoutKey::from_content(&content);
        let cache_hit = {
            let cached = self.last_page_layout.borrow();
            matches!(cached.as_ref(), Some((key, _)) if key == &page_key)
        };
        if !cache_hit {
            let layout = match &content {
                Content::Hud { .. } => PageLayout {
                    size: (layout::HUD_SIZE, layout::HUD_SIZE),
                    grid_geom: None,
                    item_sizes: Vec::new(),
                },
                Content::Candidates { font_size, .. } | Content::Prediction { font_size, .. } => {
                    self.view
                        .with_style_cache(*font_size, |styles| content_layout(&content, styles))
                }
            };
            *self.last_page_layout.borrow_mut() = Some((page_key, layout));
        }
        let ((width, height), grid_geom) = {
            let cached = self.last_page_layout.borrow();
            let (_, layout) = cached.as_ref().expect("the page layout was just filled");
            self.view
                .ivars()
                .item_sizes
                .borrow_mut()
                .clone_from(&layout.item_sizes);
            (layout.size, layout.grid_geom)
        };
        let visible = layout::screen_for(&screens(self.mtm), anchor).unwrap_or(anchor);
        let (x, y) = layout::place(anchor, width, height, visible);
        let new_frame = Rect::new(x, y, width, height);
        let frame_changed = self.last_frame.get() != Some(new_frame);
        let size_changed = self
            .last_frame
            .get()
            .is_none_or(|f| f.width != width || f.height != height);
        let was_visible = showing;
        self.view.ivars().grid_geom.set(grid_geom);
        *self.view.ivars().content.borrow_mut() = Some(content);
        if frame_changed || !was_visible {
            self.window
                .setFrame_display(rect(x, y, width, height), false);
        }
        self.view.setNeedsDisplay(true);
        if size_changed || !was_visible {
            self.window.invalidateShadow();
        }
        if !was_visible || is_hud {
            self.window.orderFrontRegardless();
        }
        self.visible.set(true);
        self.last_anchor.set(Some(anchor));
        self.last_frame.set(Some(new_frame));
        // SAFETY: `hideHud:` is defined on PanelView and takes one object.
        unsafe {
            NSObject_cancel_hide(&self.view);
            if is_hud {
                self.view
                    .performSelector_withObject_afterDelay(sel!(hideHud:), None, HUD_SECONDS);
            }
        }
    }

    pub fn hide(&self) {
        // SAFETY: as in `show`.
        unsafe { NSObject_cancel_hide(&self.view) };
        self.window.orderOut(None);
        self.view.ivars().grid_geom.set(None);
        *self.view.ivars().content.borrow_mut() = None;
        self.view.ivars().item_sizes.borrow_mut().clear();
        self.view.release_backing();
        self.visible.set(false);
        self.last_anchor.set(None);
        self.last_frame.set(None);
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        // SAFETY: `self.view` was registered as an observer in `Panel::new` and
        // is a PanelView, which defines `hideHud:`.
        unsafe {
            NSNotificationCenter::defaultCenter().removeObserver(&self.view);
            NSObject_cancel_hide(&self.view);
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn item(text: &str) -> Item {
        Item {
            text: text.to_string(),
            annotation: None,
        }
    }

    fn items(count: usize) -> Vec<Item> {
        (0..count).map(|i| item(&format!("候補{i}"))).collect()
    }

    fn candidates(
        items: Vec<Item>,
        selected: usize,
        font_size: CandidateFontSize,
        layout: CandidateLayout,
    ) -> Content {
        Content::Candidates {
            items,
            selected,
            locale: Locale::Ja,
            font_size,
            layout,
        }
    }

    fn prediction(items: Vec<Item>, selected: Option<usize>) -> Content {
        Content::Prediction {
            items,
            selected,
            locale: Locale::En,
            font_size: CandidateFontSize::Medium,
        }
    }

    #[test]
    fn page_layout_key_ignores_selection_within_a_list_page() {
        let items = items(20);
        let first = PageLayoutKey::from_content(&candidates(
            items.clone(),
            0,
            CandidateFontSize::Medium,
            CandidateLayout::List,
        ));
        let last = PageLayoutKey::from_content(&candidates(
            items,
            8,
            CandidateFontSize::Medium,
            CandidateLayout::List,
        ));
        assert_eq!(first, last);
    }

    #[test]
    fn page_layout_key_ignores_selection_within_a_grid_page() {
        let items = items(40);
        let first = PageLayoutKey::from_content(&candidates(
            items.clone(),
            0,
            CandidateFontSize::Medium,
            CandidateLayout::Grid,
        ));
        let last = PageLayoutKey::from_content(&candidates(
            items,
            35,
            CandidateFontSize::Medium,
            CandidateLayout::Grid,
        ));
        assert_eq!(first, last);
    }

    #[test]
    fn page_layout_key_changes_when_the_page_changes() {
        let items = items(20);
        let first = PageLayoutKey::from_content(&candidates(
            items.clone(),
            0,
            CandidateFontSize::Medium,
            CandidateLayout::List,
        ));
        let next = PageLayoutKey::from_content(&candidates(
            items,
            9,
            CandidateFontSize::Medium,
            CandidateLayout::List,
        ));
        assert_ne!(first, next);
    }

    #[test]
    fn page_layout_key_changes_with_font_layout_and_items() {
        let items = items(20);
        let base = PageLayoutKey::from_content(&candidates(
            items.clone(),
            0,
            CandidateFontSize::Medium,
            CandidateLayout::List,
        ));
        let font = PageLayoutKey::from_content(&candidates(
            items.clone(),
            0,
            CandidateFontSize::Large,
            CandidateLayout::List,
        ));
        assert_ne!(base, font);
        let grid = PageLayoutKey::from_content(&candidates(
            items.clone(),
            0,
            CandidateFontSize::Medium,
            CandidateLayout::Grid,
        ));
        assert_ne!(base, grid);
        let mut changed = items;
        changed[0] = item("別の候補");
        let changed = PageLayoutKey::from_content(&candidates(
            changed,
            0,
            CandidateFontSize::Medium,
            CandidateLayout::List,
        ));
        assert_ne!(base, changed);
    }

    #[test]
    fn page_layout_key_ignores_prediction_selection() {
        let items = items(5);
        let unselected = PageLayoutKey::from_content(&prediction(items.clone(), None));
        let selected = PageLayoutKey::from_content(&prediction(items, Some(2)));
        assert_eq!(unselected, selected);
    }
}
