//! ReMozc's on-screen UI: the candidate window, the input-mode HUD and the
//! prediction list, drawn with GPUI in non-activating pop-up panels.
//!
//! The design lives in `design/candidate-window/` (design.md, tokens.json and
//! HTML mockups).

pub mod candidate_window;
pub mod mode_hud;
pub mod model;
pub mod panel;
pub mod placement;
pub mod prediction;
pub mod strings;
pub mod theme;

pub use gpui;
/// Creates the GPUI application for the current platform.
pub use gpui_platform::application;
