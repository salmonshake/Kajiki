//! ReMozc's on-screen UI: the candidate window, the input-mode HUD and the
//! prediction list, drawn with GPUI in non-activating pop-up panels.
//!
//! The design lives in `design/candidate-window/` (design.md, tokens.json and
//! HTML mockups).

pub use gpui;
/// Creates the GPUI application for the current platform.
pub use gpui_platform::application;
