//! The rule tables a dictionary stores: what the reader hands to the engine.
//!
//! They are compiled from Mozc's `boundary.def` and `segmenter.def` by the
//! `boundary` and `segmenter` modules, which need regular expressions and are
//! only built with the `source-parsers` feature (dictionary building).

/// Prefix/suffix penalty for every POS id.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PenaltyTable {
    pub prefix: Vec<u16>, // indexed by lid
    pub suffix: Vec<u16>, // indexed by rid
}

/// Boundary bits for every (rid, lid) pair, row-major (`rid * size + lid`), LSB first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundaryTable {
    pub size: usize,
    pub bits: Vec<u8>,
}

impl BoundaryTable {
    /// Whether a segment boundary lies between a word with right id `rid` and a following
    /// word with left id `lid`. Out-of-range ids are treated as a boundary.
    pub fn get(&self, rid: u16, lid: u16) -> bool {
        let (r, l) = (rid as usize, lid as usize);
        if r >= self.size || l >= self.size {
            return true;
        }
        let bit = r * self.size + l;
        self.bits
            .get(bit / 8)
            .is_none_or(|b| b & (1 << (bit % 8)) != 0)
    }
}
