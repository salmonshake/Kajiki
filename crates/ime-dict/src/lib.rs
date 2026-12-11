//! ReMozc binary dictionary: Mozc source parsers, builder, and mmap reader.

pub mod boundary;
pub mod connection;
pub mod error;
pub mod format;
pub mod mozc;
pub mod mozc_extra;
pub mod pos;
pub mod segmenter;

pub use boundary::PenaltyTable;

pub use error::{DictError, Result};
pub use format::{Dictionary, DictionaryBuilder, EntryMeta, Kana2Cache, PrefixMatch, Storage, Token};
pub use mozc::{ConnectionMatrix, ParseStats, RawEntry};
pub use pos::PosClass;
pub use segmenter::BoundaryTable;
