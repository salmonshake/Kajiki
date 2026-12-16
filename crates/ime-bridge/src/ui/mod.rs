//! The input method's own on-screen UI (candidate list, predictions, mode HUD).

mod backing;
pub mod layout;
mod panel;

pub use layout::{Annotation, Item, Locale, Rect};
pub use panel::{Content, Panel};
