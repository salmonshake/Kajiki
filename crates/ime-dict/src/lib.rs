//! Kajiki binary dictionary: Mozc source parsers, builder, and mmap reader.

pub(crate) mod bits;
pub mod boundary;
pub mod connection;
pub mod error;
pub mod format;
pub(crate) mod keys;
pub mod lex;
pub mod mozc;
pub mod mozc_extra;
pub mod pos;
pub mod segmenter;
pub(crate) mod strings;
pub mod symbols;
pub mod typing;
pub mod zero_query;

pub use boundary::PenaltyTable;

pub use error::{DictError, Result};
pub use format::{Dictionary, DictionaryBuilder, EntryMeta, PrefixMatch, Storage, Token};
pub use keys::Kana2Cache;
pub use lex::{
    LEX_TAG_ADJ, LEX_TAG_ADV, LEX_TAG_IGNORE, LEX_TAG_NOUN, LEX_TAG_VERB, LexBigramTable,
    encode_lex_bigrams, lex_pair_hash, lex_pair_hash_from_prefix, lex_pos_tag, lex_stem,
    lex_stem_prefix_hash, parse_lex_bigrams_tsv,
};
pub use mozc::{ConnectionMatrix, ParseStats, RawEntry};
pub use pos::PosClass;
pub use segmenter::BoundaryTable;
pub use symbols::{RawSymbolEntry, SymbolEntry, SymbolKind};
pub use typing::{RawTypingEntry, RawTypingModel, TypingModel, parse_typing_tsv};
pub use zero_query::{RawZeroQueryEntry, ZeroQueryKind, ZeroQueryTable, parse_zero_query_def};
