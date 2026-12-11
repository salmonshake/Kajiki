//! Prefix/suffix boundary penalties from Mozc's `boundary.def`.
//!
//! Each rule is `<PREFIX|SUFFIX> <pos pattern> <cost>`. For each POS id, the first
//! matching `PREFIX` rule sets the penalty when a node with that `lid` starts the
//! conversion, and the first matching `SUFFIX` rule sets the penalty when a node with
//! that `rid` ends it.

use rayon::prelude::*;
use regex::Regex;

use crate::error::{DictError, Result};

/// Prefix/suffix penalty for every POS id.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PenaltyTable {
    pub prefix: Vec<u16>, // indexed by lid
    pub suffix: Vec<u16>, // indexed by rid
}

fn compile_pattern(feature: &str, line: usize) -> Result<Regex> {
    let mut pattern = format!("^{}", feature.replace('*', "[^,]+"));
    if !feature.ends_with(',') {
        pattern.push_str("(?:,|$)");
    }
    Regex::new(&pattern).map_err(|e| DictError::Parse {
        line,
        msg: format!("invalid regex '{pattern}': {e}"),
    })
}

fn match_rules(pos_names: &[String], rules: &[(Regex, u16)]) -> Vec<u16> {
    pos_names
        .par_iter()
        .map(|name| {
            rules
                .iter()
                .find(|(re, _)| re.is_match(name))
                .map_or(0, |(_, cost)| *cost)
        })
        .collect()
}

/// Parses `boundary.def` and compiles a [`PenaltyTable`] for `pos_names`.
pub fn parse_boundary_def(text: &str, pos_names: &[String]) -> Result<PenaltyTable> {
    let mut prefix_rules: Vec<(Regex, u16)> = Vec::new();
    let mut suffix_rules: Vec<(Regex, u16)> = Vec::new();

    for (idx, raw) in text.split('\n').enumerate() {
        let line_num = idx + 1;
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.len() <= 1 || line.starts_with('#') {
            continue;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let (Some(label), Some(feature), Some(cost_str)) =
            (parts.next(), parts.next(), parts.next())
        else {
            return Err(DictError::Parse {
                line: line_num,
                msg: format!("expected 3 columns: {trimmed}"),
            });
        };
        let cost: u16 = cost_str.parse().map_err(|_| DictError::Parse {
            line: line_num,
            msg: format!("invalid cost '{cost_str}'"),
        })?;
        let re = compile_pattern(feature, line_num)?;
        match label {
            "PREFIX" => prefix_rules.push((re, cost)),
            "SUFFIX" => suffix_rules.push((re, cost)),
            _ => {
                return Err(DictError::Parse {
                    line: line_num,
                    msg: format!("invalid label '{label}'"),
                });
            }
        }
    }

    Ok(PenaltyTable {
        prefix: match_rules(pos_names, &prefix_rules),
        suffix: match_rules(pos_names, &suffix_rules),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_basic_and_crlf() {
        let pos_names: Vec<String> = [
            "BOS/EOS",
            "名詞,一般,*,*,*,*,*",
            "名詞,固有名詞,人名,姓,*,*,*",
            "助動詞,*,*,*,特殊・タ,基本形,た",
            "名詞,数,漢数字,*,*,*,*",
        ]
        .into_iter()
        .map(String::from)
        .collect();

        let input = "\
# comment\r\n\
\r\n\
PREFIX 名詞,固有名詞,人名            800\r\n\
PREFIX 助動詞,*,*,*,特殊・タ,基本形     3000\r\n\
PREFIX 名詞,数,漢数字,               150\r\n\
SUFFIX 名詞,数,                  1000\r\n\
SUFFIX 名詞,(固有名詞|副詞可能|代名詞|一般|サ変接続|接尾), 300\r\n";

        let table = parse_boundary_def(input, &pos_names).unwrap();
        assert_eq!(table.prefix, vec![0, 0, 800, 3000, 150]);
        assert_eq!(table.suffix, vec![0, 300, 300, 0, 1000]);
    }

    #[test]
    fn first_match_wins() {
        let pos_names = vec![
            "名詞,一般,*,*,*,*,*".to_string(),
            "名詞,数,漢数字,*,*,*,*".to_string(),
        ];
        let input = "PREFIX 名詞,一般 5\nPREFIX 名詞 7\n";
        let table = parse_boundary_def(input, &pos_names).unwrap();
        assert_eq!(table.prefix, vec![5, 7]);
        assert_eq!(table.suffix, vec![0, 0]);
    }

    #[test]
    fn boundary_anchor_prevents_partial_field_match() {
        let pos_names = vec!["名詞,一般,*,*,*,*,*".to_string()];
        let input = "PREFIX 名詞,一 100\n";
        let table = parse_boundary_def(input, &pos_names).unwrap();
        assert_eq!(table.prefix, vec![0]);
    }

    #[test]
    fn parse_errors() {
        let pos_names = vec!["名詞,一般,*,*,*,*,*".to_string()];
        assert!(matches!(
            parse_boundary_def("OTHER 名詞,一般 10\n", &pos_names),
            Err(DictError::Parse { line: 1, .. })
        ));
        for bad_cost in ["-1", "70000", "abc"] {
            let input = format!("PREFIX 名詞,一般 {bad_cost}\n");
            assert!(
                matches!(
                    parse_boundary_def(&input, &pos_names),
                    Err(DictError::Parse { line: 1, .. })
                ),
                "expected Parse error for cost {bad_cost}"
            );
        }
        assert!(matches!(
            parse_boundary_def("PREFIX [unclosed 10\n", &pos_names),
            Err(DictError::Parse { line: 1, .. })
        ));
    }
}
