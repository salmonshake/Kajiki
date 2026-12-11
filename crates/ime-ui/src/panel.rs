//! Moving, resizing, showing and hiding a GPUI pop-up window through its
//! NSWindow. gpui 0.3 has no API for these on an open window.
//!
//! Coordinates are GPUI screen coordinates: points, origin at the top-left of
//! the primary screen, y growing downward (negative above the primary screen).

use gpui::{Pixels, Point, Window};
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{msg_send, sel};
use objc2_foundation::{NSPoint, NSRect};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

/// GPUI's NSView for the window and its NSWindow, or None when the handle is
/// not an AppKit one.
fn ns_view_and_window(window: &Window) -> Option<(*mut AnyObject, *mut AnyObject)> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(h) = handle.as_raw() else {
        return None;
    };
    let view = h.ns_view.as_ptr().cast::<AnyObject>();
    // SAFETY: `view` is the live NSView GPUI created for this window; `-window`
    // returns its NSWindow (or nil).
    let ns_window: *mut AnyObject = unsafe { msg_send![view, window] };
    (!ns_window.is_null()).then_some((view, ns_window))
}

/// Height of the primary screen (the one with the menu bar), which anchors
/// both AppKit's bottom-left and GPUI's top-left coordinate systems.
pub fn primary_screen_height() -> f64 {
    let Some(class) = AnyClass::get(c"NSScreen") else {
        return 0.0;
    };
    // SAFETY: `+[NSScreen screens]` returns an NSArray of NSScreen; `firstObject`
    // is nil when there is none, and `-frame` returns an NSRect by value.
    unsafe {
        let screens: *mut AnyObject = msg_send![class, screens];
        if screens.is_null() {
            return 0.0;
        }
        let first: *mut AnyObject = msg_send![screens, firstObject];
        if first.is_null() {
            return 0.0;
        }
        let frame: NSRect = msg_send![first, frame];
        frame.size.height
    }
}

/// Moves the window so its top-left corner is at `origin` and brings it to the
/// front without activating the app. The size is left alone: resize through
/// GPUI (`Window::resize`) first, so GPUI lays out and draws at the new size.
pub fn show_top_left(window: &Window, origin: Point<Pixels>) {
    let Some((_, ns_window)) = ns_view_and_window(window) else {
        return;
    };
    let x = f64::from(origin.x.as_f32());
    let y_top = f64::from(origin.y.as_f32());
    let top_left = NSPoint::new(x, primary_screen_height() - y_top);
    // SAFETY: `ns_window` is a live NSWindow and this runs on the main thread
    // (GPUI's foreground executor); these are plain AppKit setters.
    unsafe {
        let _: () = msg_send![ns_window, setFrameTopLeftPoint: top_left];
        let _: () = msg_send![ns_window, orderFrontRegardless];
    }
}

/// The Metal layer's drawable size in device pixels, for tracing.
pub fn drawable_size(window: &Window) -> Option<(f64, f64)> {
    let (view, _) = ns_view_and_window(window)?;
    // SAFETY: `-layer` returns the view's CALayer (GPUI's CAMetalLayer) or nil;
    // `-drawableSize` is a CGSize getter on CAMetalLayer.
    unsafe {
        let layer: *mut AnyObject = msg_send![view, layer];
        if layer.is_null() {
            return None;
        }
        let responds: Bool = msg_send![layer, respondsToSelector: sel!(drawableSize)];
        if !responds.as_bool() {
            return None;
        }
        let size: objc2_foundation::NSSize = msg_send![layer, drawableSize];
        Some((size.width, size.height))
    }
}

/// Hides the window (`orderOut:`). It keeps its contents and can be shown again.
pub fn hide(window: &Window) {
    let Some((_, ns_window)) = ns_view_and_window(window) else {
        return;
    };
    // SAFETY: as in `show_top_left`.
    unsafe {
        let responds: Bool = msg_send![ns_window, respondsToSelector: sel!(orderOut:)];
        if responds.as_bool() {
            let _: () = msg_send![ns_window, orderOut: std::ptr::null::<AnyObject>()];
        }
    }
}

/// A screen's frame and usable area (minus menu bar and Dock), in GPUI screen
/// coordinates. GPUI's own `PlatformDisplay::bounds` is display-local (origin
/// 0,0), so it cannot tell which screen a caret is on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenArea {
    pub frame: gpui::Bounds<Pixels>,
    pub visible: gpui::Bounds<Pixels>,
}

/// Every screen, the primary one first.
pub fn screen_areas() -> Vec<ScreenArea> {
    let Some(class) = AnyClass::get(c"NSScreen") else {
        return Vec::new();
    };
    let primary_height = primary_screen_height();
    let to_gpui = |r: NSRect| {
        gpui::Bounds::new(
            gpui::point(
                gpui::px(r.origin.x as f32),
                gpui::px((primary_height - (r.origin.y + r.size.height)) as f32),
            ),
            gpui::size(gpui::px(r.size.width as f32), gpui::px(r.size.height as f32)),
        )
    };
    let mut areas = Vec::new();
    // SAFETY: `+[NSScreen screens]` returns an NSArray of NSScreen; `-count`,
    // `-objectAtIndex:` (in range), `-frame` and `-visibleFrame` are plain getters.
    unsafe {
        let screens: *mut AnyObject = msg_send![class, screens];
        if screens.is_null() {
            return areas;
        }
        let count: usize = msg_send![screens, count];
        for i in 0..count {
            let screen: *mut AnyObject = msg_send![screens, objectAtIndex: i];
            if screen.is_null() {
                continue;
            }
            let frame: NSRect = msg_send![screen, frame];
            let visible: NSRect = msg_send![screen, visibleFrame];
            areas.push(ScreenArea { frame: to_gpui(frame), visible: to_gpui(visible) });
        }
    }
    areas
}

/// The usable area of the screen showing `anchor` (by its center; the nearest
/// screen when it is on none), or None when there are no screens.
pub fn visible_area_for(areas: &[ScreenArea], anchor: gpui::Bounds<Pixels>) -> Option<gpui::Bounds<Pixels>> {
    let center = anchor.center();
    let distance = |b: &gpui::Bounds<Pixels>| {
        let dx = (b.left() - center.x).max(center.x - b.right()).max(gpui::px(0.0)).as_f32();
        let dy = (b.top() - center.y).max(center.y - b.bottom()).max(gpui::px(0.0)).as_f32();
        dx * dx + dy * dy
    };
    areas
        .iter()
        .min_by(|a, b| distance(&a.frame).total_cmp(&distance(&b.frame)))
        .map(|a| a.visible)
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, point, px, size};

    use super::*;

    fn area(x: f32, y: f32, w: f32, h: f32, menu: f32) -> ScreenArea {
        ScreenArea {
            frame: Bounds::new(point(px(x), px(y)), size(px(w), px(h))),
            visible: Bounds::new(point(px(x), px(y + menu)), size(px(w), px(h - menu))),
        }
    }

    #[test]
    fn picks_the_screen_under_the_caret() {
        // Primary 1800x1169 with a 2560x1440 screen above it (like the user's setup).
        let areas = [area(0.0, 0.0, 1800.0, 1169.0, 39.0), area(-273.0, -1440.0, 2560.0, 1440.0, 0.0)];
        let caret_low_on_upper = Bounds::new(point(px(651.0), px(-30.0)), size(px(1.0), px(18.0)));
        assert_eq!(visible_area_for(&areas, caret_low_on_upper), Some(areas[1].visible));
        let caret_on_primary = Bounds::new(point(px(100.0), px(500.0)), size(px(1.0), px(18.0)));
        assert_eq!(visible_area_for(&areas, caret_on_primary), Some(areas[0].visible));
        // Off every screen: the nearest one.
        let off = Bounds::new(point(px(1900.0), px(900.0)), size(px(1.0), px(18.0)));
        assert_eq!(visible_area_for(&areas, off), Some(areas[0].visible));
        assert_eq!(visible_area_for(&[], off), None);
    }
}
