//! Kajiki conversion engine.
//!
//! Pipeline: romaji → kana ([`romaji`]) → lattice ([`lattice`], built in parallel) →
//! Viterbi / A* N-best ([`viterbi`]) → bunsetsu segments and rewriters ([`rewriter`]),
//! with user learning ([`history`]). [`Engine`] ties them together.

pub mod candidate;
pub mod collocation;
pub mod connector;
pub mod date;
pub mod engine;
pub mod history;
pub mod kana;
pub mod lattice;
mod learning;
pub mod lex_search;
mod private_file;
pub mod reading;
pub mod rewriter;
pub mod romaji;
pub mod settings;
#[cfg(test)]
mod testutil;
pub mod typo;
pub mod user_dict;
pub mod viterbi;

pub use candidate::{Candidate, CandidateSource};
pub use engine::{Conversion, Engine, EngineConfig, EngineError, Segment};
pub use ime_dict::Dictionary;
pub use learning::AttachedHistory;
pub use romaji::{Composer, romaji_to_hiragana};
pub use settings::{
    CandidateFontSize, CandidateLayout, InputModes, Punctuation, RomajiConfig, Settings, SlashKey,
    YenKey,
};
pub use user_dict::{UserDictEntry, UserDictionary, UserPos};
