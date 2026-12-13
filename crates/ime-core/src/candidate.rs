//! Conversion candidates.

use rustc_hash::FxHashSet;
use serde::{Deserialize, Serialize};

/// Which part of the pipeline produced a candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CandidateSource {
    /// Viterbi / N-best conversion.
    Conversion,
    Hiragana,
    Katakana,
    HalfWidthKatakana,
    FullWidth,
    HalfWidth,
    Number,
    SingleKanji,
    Date,
    /// Promoted by the user history.
    History,
    /// Emoji from the dictionary's `SYMB` section.
    Emoji,
    /// Symbol from the dictionary's `SYMB` section.
    Symbol,
    /// Emoticon from the dictionary's `SYMB` section.
    Emoticon,
    /// Typo-corrected suggestion produced from the raw romaji key sequence.
    TypoCorrection,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    pub surface: String,
    pub reading: String,
    /// Lower is better. Rewriter candidates carry the cost they are ranked with.
    pub cost: i32,
    pub source: CandidateSource,
    /// Words (reading, surface) the candidate is made of; empty for rewriter output.
    #[serde(default)]
    pub words: Vec<(String, String)>,
    /// Leading content words without trailing function words (Mozc's content_value):
    /// "機械" for "機械が". Equals `surface` when the structure is unknown.
    #[serde(default)]
    pub content: String,
    /// POS ids of the first and last word (0 when unknown).
    #[serde(default)]
    pub lid: u16,
    #[serde(default)]
    pub rid: u16,
}

impl Candidate {
    pub fn new(
        surface: impl Into<String>,
        reading: impl Into<String>,
        cost: i32,
        source: CandidateSource,
    ) -> Self {
        let surface = surface.into();
        Candidate {
            content: surface.clone(),
            surface,
            reading: reading.into(),
            cost,
            source,
            words: Vec::new(),
            lid: 0,
            rid: 0,
        }
    }
}

/// Removes candidates whose surface already appeared earlier, keeping order.
pub fn dedup_candidates(candidates: &mut Vec<Candidate>) {
    if candidates.len() <= 1 {
        return;
    }
    let mut seen: FxHashSet<String> =
        FxHashSet::with_capacity_and_hasher(candidates.len(), Default::default());
    candidates.retain(|c| seen.insert(c.surface.clone()));
}
