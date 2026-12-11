//! Extra Mozc data merged into the system dictionary, following Mozc's build
//! (dictionary/gen_filtered_dictionary.py and gen_aux_dictionary.py), and the
//! collocation list used by the collocation rewriter.

use std::collections::{HashMap, HashSet};

use regex::Regex;

use crate::error::{DictError, Result};
use crate::mozc::RawEntry;

const POS_ALIASES: &[(&str, &str)] = &[
    ("名詞", "名詞,一般,*,*,*,*,*"),
    ("固有名詞", "名詞,固有名詞,一般,*,*,*,*"),
    ("人名", "名詞,固有名詞,人名,一般,*,*,*"),
    ("姓", "名詞,固有名詞,人名,姓,*,*,*"),
    ("名", "名詞,固有名詞,人名,名,*,*,*"),
    ("組織", "名詞,固有名詞,組織,*,*,*,*"),
    ("地名", "名詞,固有名詞,地域,一般,*,*,*"),
    ("名詞サ変", "名詞,サ変接続,*,*,*,*,*"),
    ("名詞形動", "名詞,形容動詞語幹,*,*,*,*,*"),
    ("副詞", "副詞,一般,*,*,*,*,*"),
    ("連体詞", "連体詞,*,*,*,*,*,*"),
    ("接続詞", "接続詞,*,*,*,*,*,*"),
    ("感動詞", "感動詞,*,*,*,*,*,*"),
    ("接頭語", "接頭詞,名詞接続,*,*,*,*,*"),
    ("助数詞", "名詞,接尾,助数詞,*,*,*,*"),
    ("接尾一般", "名詞,接尾,一般,*,*,*,*"),
    ("接尾人名", "名詞,接尾,人名,*,*,*,*"),
    ("接尾地名", "名詞,接尾,地域,*,*,*,*"),
];

fn iter_lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.split('\n').enumerate().filter_map(|(idx, raw)| {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.trim().is_empty() || line.starts_with('#') {
            None
        } else {
            Some((idx + 1, line))
        }
    })
}

/// dictionary_filter.tsv: removes entries whose reading and surface fully match the
/// regex pair of any line. Returns how many entries were removed.
pub fn filter_entries(entries: &mut Vec<RawEntry>, filter_tsv: &str) -> Result<usize> {
    let mut filters = Vec::new();
    for (line_no, line) in iter_lines(filter_tsv) {
        let mut fields = line.split('\t');
        let (Some(key), Some(value), None) = (fields.next(), fields.next(), fields.next()) else {
            return Err(DictError::Parse {
                line: line_no,
                msg: format!("expected 2 fields in filter line: '{line}'"),
            });
        };
        let key_re = Regex::new(&format!("^(?:{key})$"))
            .map_err(|e| DictError::Format(format!("filter {key}: {e}")))?;
        let value_re = Regex::new(&format!("^(?:{value})$"))
            .map_err(|e| DictError::Format(format!("filter {value}: {e}")))?;
        filters.push((key_re, value_re));
    }

    let before = entries.len();
    entries.retain(|e| {
        !filters
            .iter()
            .any(|(kr, vr)| kr.is_match(&e.reading) && vr.is_match(&e.surface))
    });
    Ok(before - entries.len())
}

/// aux_dictionary.tsv: new entries that copy POS and cost from a base entry.
pub fn aux_entries(base: &[RawEntry], aux_tsv: &str) -> Result<Vec<RawEntry>> {
    let mut base_by_pair: HashMap<(&str, &str), Vec<&RawEntry>> = HashMap::new();
    let mut existing: HashSet<(&str, &str, u16, u16)> = HashSet::with_capacity(base.len());
    for e in base {
        base_by_pair
            .entry((e.reading.as_str(), e.surface.as_str()))
            .or_default()
            .push(e);
        existing.insert((e.reading.as_str(), e.surface.as_str(), e.lid, e.rid));
    }

    let mut out = Vec::new();
    let mut added: HashSet<(String, String, u16, u16)> = HashSet::new();

    for (line_no, line) in iter_lines(aux_tsv) {
        let mut fields = line.split('\t');
        let (
            Some(key),
            Some(value),
            Some(base_key),
            Some(base_value),
            Some(cost_offset_str),
            None,
        ) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        )
        else {
            return Err(DictError::Parse {
                line: line_no,
                msg: format!("expected 5 fields in aux line: '{line}'"),
            });
        };

        let cost_offset: i32 = cost_offset_str.parse().map_err(|e| DictError::Parse {
            line: line_no,
            msg: format!("invalid cost_offset '{cost_offset_str}': {e}"),
        })?;

        let Some(base_matches) = base_by_pair.get(&(base_key, base_value)) else {
            return Err(DictError::Format(format!(
                "{base_key}/{base_value} is not in the dictionary"
            )));
        };

        for e in base_matches {
            if existing.contains(&(key, value, e.lid, e.rid)) {
                continue;
            }
            let dedup_key = (key.to_string(), value.to_string(), e.lid, e.rid);
            if !added.insert(dedup_key) {
                continue;
            }
            let cost = (e.cost as i32)
                .saturating_add(cost_offset)
                .clamp(i16::MIN as i32, i16::MAX as i32) as i16;
            out.push(RawEntry {
                reading: key.to_string(),
                lid: e.lid,
                rid: e.rid,
                cost,
                surface: value.to_string(),
            });
        }
    }

    Ok(out)
}

fn resolve_pos_id(pos: &str, pos_map: &HashMap<&str, u16>) -> Result<u16> {
    if let Some(&id) = pos_map.get(pos) {
        return Ok(id);
    }
    if let Some(&(_, canonical)) = POS_ALIASES.iter().find(|&&(alias, _)| alias == pos)
        && let Some(&id) = pos_map.get(canonical)
    {
        return Ok(id);
    }
    Err(DictError::Format(format!("unknown pos {pos}")))
}

/// dictionary_manual/*.tsv: hand-added words with a POS alias and a cost taken from
/// the base entries of the same POS.
pub fn manual_entries(
    base: &[RawEntry],
    aux: &[RawEntry],
    words_tsv: &str,
    pos_names: &[String],
) -> Result<Vec<RawEntry>> {
    let mut pos_map: HashMap<&str, u16> = HashMap::with_capacity(pos_names.len());
    for (idx, name) in pos_names.iter().enumerate() {
        pos_map.entry(name.as_str()).or_insert(idx as u16);
    }

    let mut existing: HashSet<(&str, &str, u16, u16)> =
        HashSet::with_capacity(base.len() + aux.len());
    let mut costs_by_pos: HashMap<u16, Vec<i16>> = HashMap::new();
    for e in base {
        existing.insert((e.reading.as_str(), e.surface.as_str(), e.lid, e.rid));
        if e.lid == e.rid {
            costs_by_pos.entry(e.lid).or_default().push(e.cost);
        }
    }
    for e in aux {
        existing.insert((e.reading.as_str(), e.surface.as_str(), e.lid, e.rid));
    }

    let mut median_cost_cache: HashMap<u16, i16> = HashMap::new();
    let mut added: HashSet<(String, String, u16, u16)> = HashSet::new();
    let mut out = Vec::new();

    for (line_no, line) in iter_lines(words_tsv) {
        let mut fields = line.split('\t');
        let (Some(key), Some(value), Some(pos), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return Err(DictError::Parse {
                line: line_no,
                msg: format!("expected 3 fields in manual line: '{line}'"),
            });
        };

        let id = resolve_pos_id(pos, &pos_map)?;

        let cost = if let Some(&cached) = median_cost_cache.get(&id) {
            cached
        } else {
            let costs = costs_by_pos
                .get_mut(&id)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| DictError::Format(format!("no entries for pos {pos}")))?;
            costs.sort_unstable();
            let median_idx = ((costs.len() - 1) as f64 * 0.5) as usize;
            let c = costs[median_idx];
            median_cost_cache.insert(id, c);
            c
        };

        if existing.contains(&(key, value, id, id)) {
            continue;
        }
        let dedup_key = (key.to_string(), value.to_string(), id, id);
        if !added.insert(dedup_key) {
            continue;
        }

        out.push(RawEntry {
            reading: key.to_string(),
            lid: id,
            rid: id,
            cost,
            surface: value.to_string(),
        });
    }

    Ok(out)
}

/// collocation.txt: one collocation per line.
pub fn parse_collocations(text: &str) -> Vec<String> {
    iter_lines(text)
        .map(|(_, line)| line.trim().to_string())
        .collect()
}

/// Mozc's reading-correction penalty: -log(1/100) * 500.
pub const READING_CORRECTION_PENALTY: i16 = 2302;

/// reading_correction.tsv (`value\terror\tcorrect`): adds `error` as a reading of
/// `value`, copying lid/rid from the highest-cost entry with that surface and adding
/// READING_CORRECTION_PENALTY to its cost (saturating at i16::MAX).
/// `entries` are all dictionary entries (filtered base + aux/manual), in input order.
pub fn reading_correction_entries(entries: &[RawEntry], tsv: &str) -> Result<Vec<RawEntry>> {
    let mut existing: HashSet<(&str, &str)> = HashSet::with_capacity(entries.len());
    let mut by_surface: HashMap<&str, Vec<&RawEntry>> = HashMap::new();
    for entry in entries {
        existing.insert((entry.surface.as_str(), entry.reading.as_str()));
        by_surface
            .entry(entry.surface.as_str())
            .or_default()
            .push(entry);
    }
    for group in by_surface.values_mut() {
        group.sort_by(|a, b| a.reading.cmp(&b.reading));
    }

    let mut out = Vec::new();
    for (line_no, line) in iter_lines(tsv) {
        let mut fields = line.split('\t');
        let (Some(value), Some(error)) = (fields.next(), fields.next()) else {
            return Err(DictError::Parse {
                line: line_no,
                msg: format!("expected at least 2 fields in reading correction line: '{line}'"),
            });
        };

        if existing.contains(&(value, error)) {
            continue;
        }
        let Some(group) = by_surface.get(value) else {
            continue;
        };
        let Some(mut best) = group.first().copied() else {
            continue;
        };
        for &entry in &group[1..] {
            if entry.cost > best.cost {
                best = entry;
            }
        }

        out.push(RawEntry {
            reading: error.to_string(),
            lid: best.lid,
            rid: best.rid,
            cost: best.cost.saturating_add(READING_CORRECTION_PENALTY),
            surface: value.to_string(),
        });
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(reading: &str, lid: u16, rid: u16, cost: i16, surface: &str) -> RawEntry {
        RawEntry {
            reading: reading.to_string(),
            lid,
            rid,
            cost,
            surface: surface.to_string(),
        }
    }

    fn base_entries() -> Vec<RawEntry> {
        vec![
            e("みにおぼえ", 10, 11, 5000, "見に覚え"),
            e("みにおぼえ", 12, 12, 6000, "見に覚え"),
            e("たちあらい", 3, 3, 4000, "大刀洗"),
            e("いぬ", 1, 1, 3000, "犬"),
        ]
    }

    #[test]
    fn filter_removes_matching() {
        let mut entries = base_entries();
        entries.push(e("みいださない", 1, 1, 100, "見い出さない"));
        entries.push(e("みいださない", 1, 1, 100, "見出さない"));

        let removed =
            filter_entries(&mut entries, "# c\nみいだ[さ-そ].*\t見い出[さ-そ].*\n").unwrap();
        assert_eq!(removed, 1);
        assert!(!entries.iter().any(|x| x.surface == "見い出さない"));
        assert!(entries.iter().any(|x| x.surface == "見出さない"));
    }

    #[test]
    fn filter_bad_regex() {
        let mut entries = base_entries();
        let err = filter_entries(&mut entries, "(\tx\n").unwrap_err();
        assert!(matches!(err, DictError::Format(_)));
    }

    #[test]
    fn aux_copies_pos_and_cost() {
        let base = base_entries();
        let res = aux_entries(&base, "みにおぼえ\t身に覚え\tみにおぼえ\t見に覚え\t-1\n").unwrap();
        assert_eq!(
            res,
            vec![
                e("みにおぼえ", 10, 11, 4999, "身に覚え"),
                e("みにおぼえ", 12, 12, 5999, "身に覚え"),
            ]
        );
    }

    #[test]
    fn aux_missing_base_is_error() {
        let base = base_entries();
        let err = aux_entries(&base, "あ\tア\tない\tナイ\t0\n").unwrap_err();
        assert!(matches!(err, DictError::Format(_)));
    }

    #[test]
    fn aux_skips_existing() {
        let base = base_entries();
        let res = aux_entries(&base, "いぬ\t犬\tいぬ\t犬\t0\n").unwrap();
        assert!(res.is_empty());
    }

    #[test]
    fn manual_uses_median_cost() {
        let pos_names = vec![
            "BOS/EOS,*,*,*,*,*,*".to_string(),
            "名詞,一般,*,*,*,*,*".to_string(),
        ];
        let base = vec![
            e("あ", 1, 1, 100, "亜"),
            e("い", 1, 1, 300, "伊"),
            e("う", 1, 1, 200, "宇"),
        ];
        let words = "# key\tvalue\tpos\nかえる\t蛙\t名詞\nあ\t亜\t名詞\n";
        let res = manual_entries(&base, &[], words, &pos_names).unwrap();
        assert_eq!(
            res,
            vec![RawEntry {
                reading: "かえる".to_string(),
                lid: 1,
                rid: 1,
                cost: 200,
                surface: "蛙".to_string(),
            }]
        );
    }

    #[test]
    fn manual_unknown_pos() {
        let pos_names = vec![
            "BOS/EOS,*,*,*,*,*,*".to_string(),
            "名詞,一般,*,*,*,*,*".to_string(),
        ];
        let base = base_entries();
        let err = manual_entries(&base, &[], "かえる\t蛙\t動物\n", &pos_names).unwrap_err();
        assert!(matches!(err, DictError::Format(_)));
    }

    #[test]
    fn collocations_parse() {
        let res = parse_collocations("# c\n機械が止まる\n\n 風邪をひく \n");
        assert_eq!(res, vec!["機械が止まる", "風邪をひく"]);
    }

    #[test]
    fn reading_correction_basic_and_skips() {
        let entries = vec![
            e("よねづけんし", 1921, 1921, 3054, "米津玄師"),
            e("ふいんき", 1851, 1851, 4000, "雰囲気"),
            e("ふんいき", 1851, 1851, 3500, "雰囲気"),
            e("ふんいき", 1852, 1852, 3900, "雰囲気"),
        ];
        let tsv = "\
# value\terror\tcorrect
米津玄師\tよねずけんし\tよねづけんし
雰囲気\tふいんき\tふんいき
存在しない\tなし\tなし
";
        let res = reading_correction_entries(&entries, tsv).unwrap();
        assert_eq!(res, vec![e("よねずけんし", 1921, 1921, 5356, "米津玄師")]);
    }

    #[test]
    fn reading_correction_highest_cost_and_tie_order() {
        let entries = vec![
            e("う", 12, 12, 300, "X"),
            e("あ", 10, 10, 100, "X"),
            e("い", 11, 11, 300, "X"),
        ];
        let res = reading_correction_entries(&entries, "X\tえ\tあ\n").unwrap();
        assert_eq!(res, vec![e("え", 11, 11, 2602, "X")]);
    }

    #[test]
    fn reading_correction_saturates_cost() {
        let entries = vec![e("あ", 1, 1, 32000, "X")];
        let res = reading_correction_entries(&entries, "X\tい\tあ\n").unwrap();
        assert_eq!(res, vec![e("い", 1, 1, 32767, "X")]);
    }

    #[test]
    fn reading_correction_parse_error_and_two_fields() {
        let entries = vec![e("あ", 1, 1, 100, "X")];
        let err = reading_correction_entries(&entries, "# c\n\nonly_one_field\n").unwrap_err();
        assert!(matches!(err, DictError::Parse { line: 3, .. }));

        let res = reading_correction_entries(&entries, "X\tい\r\n").unwrap();
        assert_eq!(res, vec![e("い", 1, 1, 2402, "X")]);
    }
}
