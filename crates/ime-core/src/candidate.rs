//! Conversion candidates.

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
}

impl Candidate {
    pub fn new(
        surface: impl Into<String>,
        reading: impl Into<String>,
        cost: i32,
        source: CandidateSource,
    ) -> Self {
        Candidate {
            surface: surface.into(),
            reading: reading.into(),
            cost,
            source,
            words: Vec::new(),
        }
    }
}

/// Removes candidates whose surface already appeared earlier, keeping order.
pub fn dedup_candidates(candidates: &mut Vec<Candidate>) {
    let mut seen = std::collections::HashSet::new();
    candidates.retain(|c| seen.insert(c.surface.clone()));
}
