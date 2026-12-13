//! Connection costs as Mozc's converter sees them.
//!
//! Mozc lowers the transition from a content noun or pronoun to a conjugating content
//! word (五段/一段 verbs, adjectives) by `particle_omission_transition_cost_bonus`
//! (1000 by default), so colloquial phrases that drop a particle, such as 漫画読んだり
//! or 金払って, can win (converter/caching_connector.h). The bonus is used by both the
//! Viterbi search and the N-best generator, never below zero.

use std::sync::atomic::{AtomicI32, Ordering};

use ime_dict::Dictionary;
use ime_dict::connection::ConnectionView;

/// Mozc's default `particle_omission_transition_cost_bonus`.
pub const PARTICLE_OMISSION_BONUS: i32 = 1000;

#[derive(Debug, Default)]
pub struct Connector {
    /// By rid: 名詞,(一般|固有名詞|副詞可能|サ変接続) or 名詞,代名詞.
    noun: Vec<bool>,
    /// By lid: 動詞,自立,*,*,(五段|一段) or 形容詞,自立.
    conjugating: Vec<bool>,
    bonus: i32,
    /// By rid: lazily computed exact lower bound of the connection cost
    /// (`i32::MIN` = not computed yet).
    row_min: Vec<AtomicI32>,
}

impl Clone for Connector {
    fn clone(&self) -> Self {
        Connector {
            noun: self.noun.clone(),
            conjugating: self.conjugating.clone(),
            bonus: self.bonus,
            row_min: self
                .row_min
                .iter()
                .map(|v| AtomicI32::new(v.load(Ordering::Relaxed)))
                .collect(),
        }
    }
}

impl Connector {
    pub fn new(dict: &Dictionary, bonus: i32) -> Self {
        let n = dict.pos_count();
        let mut noun = vec![false; n];
        let mut conjugating = vec![false; n];
        dict.for_each_pos_name(|id, name| {
            let idx = id as usize;
            if idx < n {
                noun[idx] = is_content_noun_or_pronoun(name);
                conjugating[idx] = is_content_word_with_conjugation(name);
            }
        });
        Connector {
            noun,
            conjugating,
            bonus,
            row_min: std::iter::repeat_with(|| AtomicI32::new(i32::MIN))
                .take(n)
                .collect(),
        }
    }

    /// Builds a connector from precomputed per-POS flags. `noun` is indexed by
    /// right id and `conjugating` by left id.
    pub(crate) fn from_flags(noun: Vec<bool>, conjugating: Vec<bool>, bonus: i32) -> Self {
        let n = noun.len();
        Connector {
            noun,
            conjugating,
            bonus,
            row_min: std::iter::repeat_with(|| AtomicI32::new(i32::MIN))
                .take(n)
                .collect(),
        }
    }

    /// Cost of connecting a word with right id `rid` to a following word with left id `lid`.
    #[inline]
    pub fn cost(&self, dict: &Dictionary, rid: u16, lid: u16) -> i32 {
        let cost = dict.connection_cost(rid, lid);
        if self.bonus > 0
            && self.conjugating.get(lid as usize).copied().unwrap_or(false)
            && self.noun.get(rid as usize).copied().unwrap_or(false)
        {
            (cost - self.bonus).max(0)
        } else {
            cost
        }
    }

    #[inline]
    pub(crate) fn bonus(&self) -> i32 {
        self.bonus
    }

    #[inline]
    pub(crate) fn is_noun(&self, rid: u16) -> bool {
        self.noun.get(rid as usize).copied().unwrap_or(false)
    }

    #[inline]
    pub(crate) fn is_conjugating(&self, lid: u16) -> bool {
        self.conjugating.get(lid as usize).copied().unwrap_or(false)
    }

    /// Exact lower bound of `self.cost(rid, lid)` over every `lid` for this row.
    /// Cached per `rid` because the connection matrix is immutable.
    #[inline]
    pub(crate) fn row_min_with(&self, cv: &ConnectionView, bytes: &[u8], rid: u16) -> i32 {
        if cv.is_non_negative() {
            return 0;
        }
        let idx = rid as usize;
        if idx >= self.row_min.len() {
            return i16::MAX as i32;
        }
        let cached = self.row_min[idx].load(Ordering::Relaxed);
        if cached != i32::MIN {
            return cached;
        }
        let raw = cv.row_min_cost(bytes, rid);
        let eff = if self.bonus > 0 && self.is_noun(rid) && raw > 0 {
            (raw - self.bonus).max(0)
        } else {
            raw
        };
        self.row_min[idx].store(eff, Ordering::Relaxed);
        eff
    }
}

/// Mozc pos_matcher `ContentNoun` (`^名詞,(一般|固有名詞|副詞可能|サ変接続),`) or
/// `Pronoun` (`^名詞,代名詞,`).
pub(crate) fn is_content_noun_or_pronoun(name: &str) -> bool {
    let mut f = name.split(',');
    f.next() == Some("名詞")
        && matches!(
            f.next(),
            Some("一般" | "固有名詞" | "副詞可能" | "サ変接続" | "代名詞")
        )
        && f.next().is_some()
}

/// Mozc pos_matcher `ContentWordWithConjugation`
/// (`^(動詞,自立,*,*,五段|動詞,自立,*,*,一段|形容詞,自立)`, `*` = one field).
pub(crate) fn is_content_word_with_conjugation(name: &str) -> bool {
    let mut f = name.split(',');
    match (f.next(), f.next()) {
        (Some("動詞"), Some("自立")) => {
            let (Some(a), Some(b), Some(kind)) = (f.next(), f.next(), f.next()) else {
                return false;
            };
            !a.is_empty() && !b.is_empty() && (kind.starts_with("五段") || kind.starts_with("一段"))
        }
        (Some("形容詞"), Some("自立")) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::subset_dictionary;

    #[test]
    fn pos_rules_follow_mozc() {
        assert!(is_content_noun_or_pronoun("名詞,一般,*,*,*,*,*"));
        assert!(is_content_noun_or_pronoun("名詞,代名詞,一般,*,*,*,*"));
        assert!(is_content_noun_or_pronoun("名詞,サ変接続,*,*,*,*,*"));
        assert!(!is_content_noun_or_pronoun("名詞,数,*,*,*,*,*"));
        assert!(!is_content_noun_or_pronoun("名詞,接尾,助数詞,*,*,*,*"));
        assert!(is_content_word_with_conjugation(
            "動詞,自立,*,*,五段・カ行促音便,基本形,*"
        ));
        assert!(is_content_word_with_conjugation(
            "動詞,自立,*,*,一段,連用形,*"
        ));
        assert!(is_content_word_with_conjugation(
            "形容詞,自立,*,*,形容詞・イイ,基本形,*"
        ));
        assert!(!is_content_word_with_conjugation(
            "動詞,自立,*,*,サ変・スル,基本形,*"
        ));
        assert!(!is_content_word_with_conjugation(
            "動詞,非自立,*,*,五段・ラ行,基本形,*"
        ));
    }

    #[test]
    fn bonus_applies_only_from_noun_to_conjugating_word() {
        let dict = subset_dictionary();
        let id = |p: &str| dict.find_pos(p).expect(p);
        let noun = id("名詞,一般");
        let verb = id("動詞,自立,*,*,五段");
        let particle = id("助詞,格助詞");
        let on = Connector::new(&dict, PARTICLE_OMISSION_BONUS);
        let off = Connector::new(&dict, 0);
        let raw = dict.connection_cost(noun, verb);
        assert_eq!(off.cost(&dict, noun, verb), raw);
        assert_eq!(
            on.cost(&dict, noun, verb),
            (raw - PARTICLE_OMISSION_BONUS).max(0)
        );
        assert_eq!(
            on.cost(&dict, particle, verb),
            dict.connection_cost(particle, verb)
        );
        assert_eq!(
            on.cost(&dict, noun, particle),
            dict.connection_cost(noun, particle)
        );
    }
}
