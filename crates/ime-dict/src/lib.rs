//! ReMozc binary dictionary: Mozc source parsers, builder, and mmap reader.

pub mod error;
pub mod mozc;
pub mod pos;

pub use error::{DictError, Result};
pub use mozc::{ConnectionMatrix, ParseStats, RawEntry};
pub use pos::PosClass;
