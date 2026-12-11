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
