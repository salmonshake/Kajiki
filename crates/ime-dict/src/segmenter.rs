//! Bunsetsu boundary rules from Mozc's `segmenter.def`.
//!
//! Each rule is `<rid pattern> <lid pattern> <true|false>`. For a pair of adjacent words
//! (left word's rid, right word's lid) the first matching rule decides whether a segment
//! boundary lies between them. BOS/EOS (id 0) is always a boundary. A pattern is a regex
//! anchored at the start of the POS name in which `*` stands for one field (`[^,]+`);
//! a bare `*` matches every id.

use rayon::prelude::*;
use regex::Regex;

use crate::error::{DictError, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmenterRule {
    pub left: String,
    pub right: String,
    pub boundary: bool,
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

/// Parses `segmenter.def`.
pub fn parse_segmenter_def(text: &str) -> Result<Vec<SegmenterRule>> {
    let mut rules = Vec::new();
    for (idx, raw) in text.split('\n').enumerate() {
        let line_num = idx + 1;
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let (Some(left), Some(right), Some(val), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(DictError::Parse {
                line: line_num,
                msg: format!("expected 3 columns: {trimmed}"),
            });
        };
        let boundary = match val.to_ascii_lowercase().as_str() {
            "true" => true,
            "false" => false,
            _ => {
                return Err(DictError::Parse {
                    line: line_num,
                    msg: format!("invalid boolean '{val}'"),
                });
            }
        };
        rules.push(SegmenterRule {
            left: left.to_string(),
            right: right.to_string(),
            boundary,
        });
    }
    Ok(rules)
}

fn matching_ids(pattern: &str, pos_names: &[String]) -> Result<Vec<bool>> {
    if pattern == "*" {
        return Ok(vec![true; pos_names.len()]);
    }
    let re = Regex::new(&format!("^(?:{})", pattern.replace('*', "[^,]+")))
        .map_err(|e| DictError::Format(format!("segmenter pattern {pattern}: {e}")))?;
    Ok(pos_names.iter().map(|name| re.is_match(name)).collect())
}

/// Evaluates the rules for every (rid, lid) pair. Rows are computed in parallel.
pub fn compile_boundaries(rules: &[SegmenterRule], pos_names: &[String]) -> Result<BoundaryTable> {
    let size = pos_names.len();
    let mut compiled = Vec::with_capacity(rules.len());
    for rule in rules {
        compiled.push((
            matching_ids(&rule.left, pos_names)?,
            matching_ids(&rule.right, pos_names)?,
            rule.boundary,
        ));
    }
    let mut rows = vec![true; size * size];
    if size > 0 {
        rows.par_chunks_mut(size)
            .enumerate()
            .for_each(|(rid, row)| {
                let applicable: Vec<&(Vec<bool>, Vec<bool>, bool)> =
                    compiled.iter().filter(|(l, _, _)| l[rid]).collect();
                for (lid, cell) in row.iter_mut().enumerate() {
                    *cell = if rid == 0 || lid == 0 {
                        true
                    } else {
                        applicable
                            .iter()
                            .find(|(_, r, _)| r[lid])
                            .is_none_or(|(_, _, boundary)| *boundary)
                    };
                }
            });
    }
    let mut bits = vec![0u8; (size * size).div_ceil(8)];
    for (i, _) in rows.iter().enumerate().filter(|(_, b)| **b) {
        bits[i / 8] |= 1 << (i % 8);
    }
    Ok(BoundaryTable { size, bits })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_basic() {
        let input = "# comment\n\n接頭詞 * false\n* ^(助詞|助動詞)  FALSE\r\n* * true\n";
        let rules = parse_segmenter_def(input).unwrap();
        assert_eq!(rules.len(), 3);
        assert_eq!(
            rules[0],
            SegmenterRule {
                left: "接頭詞".into(),
                right: "*".into(),
                boundary: false,
            }
        );
        assert_eq!(rules[1].right, "^(助詞|助動詞)");
        assert!(!rules[1].boundary);
        assert!(rules[2].boundary);
    }

    #[test]
    fn parse_errors() {
        assert!(matches!(
            parse_segmenter_def("a b\n"),
            Err(DictError::Parse { line: 1, .. })
        ));
        assert!(matches!(
            parse_segmenter_def("a b maybe\n"),
            Err(DictError::Parse { .. })
        ));
    }

    #[test]
    fn compile_first_match_wins() {
        let pos_names: Vec<String> = [
            "BOS/EOS,*,*",
            "名詞,一般,*",
            "助詞,格助詞,一般",
            "接頭詞,名詞接続,*",
            "名詞,接尾,助数詞",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let rules = parse_segmenter_def(include_str!("../../../data/test/segmenter.def")).unwrap();
        let t = compile_boundaries(&rules, &pos_names).unwrap();
        assert!(!t.get(1, 2));
        assert!(t.get(2, 1));
        assert!(!t.get(3, 1));
        assert!(!t.get(1, 4));
        assert!(t.get(1, 1));
        assert!(t.get(0, 2));
        assert!(t.get(1, 0));
        assert!(t.get(9, 1));
    }

    #[test]
    fn star_matches_one_field() {
        let rules = vec![SegmenterRule {
            left: "名詞,*,助数詞".into(),
            right: "*".into(),
            boundary: false,
        }];
        let pos_names: Vec<String> = ["BOS/EOS", "名詞,接尾,助数詞", "名詞,一般,*"]
            .into_iter()
            .map(String::from)
            .collect();
        let t = compile_boundaries(&rules, &pos_names).unwrap();
        assert!(!t.get(1, 2));
        assert!(t.get(2, 1));
    }

    #[test]
    fn bad_pattern_is_error() {
        let rules = vec![SegmenterRule {
            left: "(".into(),
            right: "*".into(),
            boundary: false,
        }];
        let pos_names = vec!["BOS/EOS".to_string(), "名詞".to_string()];
        assert!(matches!(
            compile_boundaries(&rules, &pos_names),
            Err(DictError::Format(_))
        ));
    }
}
