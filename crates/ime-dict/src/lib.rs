//! ReMozc binary dictionary: Mozc source parsers, builder, and mmap reader.

pub(crate) mod bits;
pub mod boundary;
pub mod connection;
pub mod error;
pub mod format;
pub(crate) mod keys;
pub mod mozc;
pub mod mozc_extra;
pub mod pos;
pub mod segmenter;
pub(crate) mod strings;

pub use boundary::PenaltyTable;

pub use error::{DictError, Result};
pub use format::{Dictionary, DictionaryBuilder, EntryMeta, PrefixMatch, Storage, Token};
pub use keys::Kana2Cache;
pub use mozc::{ConnectionMatrix, ParseStats, RawEntry};
pub use pos::PosClass;
pub use segmenter::BoundaryTable;
