//! Candidate rewriters for script conversion, numbers, single kanji, and dates.

use chrono::{Datelike, Days, NaiveDate};
use ime_dict::Dictionary;
use rustc_hash::FxHashSet;

use crate::candidate::{Candidate, CandidateSource};
use crate::kana::{
    digits_to_kanji, hiragana_to_katakana, is_kanji, number_to_kanji, to_fullwidth_ascii,
    to_halfwidth_ascii, to_halfwidth_katakana, with_commas,
};

pub const SCRIPT_COST: i32 = 30_000;
pub const NUMBER_COST: i32 = 25_000;
pub const SINGLE_KANJI_COST: i32 = 40_000;
pub const DATE_COST: i32 = 20_000;

/// 文字種の候補。
pub fn script_candidates(reading: &str) -> Vec<Candidate> {
    if reading.is_empty() {
        return Vec::new();
    }

    let mut candidates: Vec<Candidate> = Vec::with_capacity(5);
    let mut push = |surface: String, source: CandidateSource| {
        if !candidates.iter().any(|c| c.surface == surface) {
            let cost = SCRIPT_COST + candidates.len() as i32;
            candidates.push(Candidate::new(surface, reading, cost, source));
        }
    };

    push(reading.to_string(), CandidateSource::Hiragana);
    push(hiragana_to_katakana(reading), CandidateSource::Katakana);
    push(
        to_halfwidth_katakana(reading),
        CandidateSource::HalfWidthKatakana,
    );

    if reading.bytes().any(|b| b.is_ascii_alphanumeric()) {
        push(to_fullwidth_ascii(reading), CandidateSource::FullWidth);
        push(to_halfwidth_ascii(reading), CandidateSource::HalfWidth);
    }

    candidates
}

fn find_digit_runs(s: &str) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    let mut start: Option<usize> = None;
    for (idx, b) in s.bytes().enumerate() {
        if b.is_ascii_digit() {
            if start.is_none() {
                start = Some(idx);
            }
        } else if let Some(st) = start.take() {
            runs.push((st, idx));
        }
    }
    if let Some(st) = start {
        runs.push((st, s.len()));
    }
    runs
}

fn replace_digit_runs(
    surface: &str,
    runs: &[(usize, usize)],
    mut f: impl FnMut(&str) -> Option<String>,
) -> Option<String> {
    let mut out = String::with_capacity(surface.len());
    let mut pos = 0;
    for &(start, end) in runs {
        out.push_str(&surface[pos..start]);
        let replacement = f(&surface[start..end])?;
        out.push_str(&replacement);
        pos = end;
    }
    out.push_str(&surface[pos..]);
    Some(out)
}

/// surface 中の ASCII 数字の連続を置き換えた候補。
pub fn number_candidates(surface: &str, reading: &str) -> Vec<Candidate> {
    if !surface.bytes().any(|b| b.is_ascii_digit()) {
        return Vec::new();
    }
    let runs = find_digit_runs(surface);
    if runs.is_empty() {
        return Vec::new();
    }

    let mut candidates: Vec<Candidate> = Vec::with_capacity(4);

    let mut push = |converted: Option<String>| {
        if let Some(s) = converted
            && s != surface
            && !candidates.iter().any(|c| c.surface == s)
        {
            let cost = NUMBER_COST + candidates.len() as i32;
            candidates.push(Candidate::new(s, reading, cost, CandidateSource::Number));
        }
    };

    // 1. 全角数字
    push(replace_digit_runs(surface, &runs, |run| {
        Some(to_fullwidth_ascii(run))
    }));

    // 2. 漢数字（位取り）
    push(replace_digit_runs(surface, &runs, |run| {
        if run.len() >= 2 && run.starts_with('0') {
            return None;
        }
        let n = run.parse::<u64>().ok()?;
        Some(number_to_kanji(n))
    }));

    // 3. 漢数字（1 桁ずつ）
    push(replace_digit_runs(surface, &runs, |run| {
        Some(digits_to_kanji(run))
    }));

    // 4. カンマ区切り
    if runs.iter().any(|&(start, end)| end - start >= 4) {
        push(replace_digit_runs(surface, &runs, |run| {
            with_commas(run).or_else(|| Some(run.to_string()))
        }));
    }

    candidates
}

/// 読みに完全一致する 1 文字の漢字。
pub fn single_kanji_candidates(dict: &Dictionary, reading: &str) -> Vec<Candidate> {
    let mut candidates = Vec::new();
    let mut seen = FxHashSet::default();

    for token in dict.lookup(reading) {
        let mut chars = token.surface.chars();
        if matches!((chars.next(), chars.next()), (Some(c), None) if is_kanji(c))
            && seen.insert(token.surface.clone())
        {
            let cost = SINGLE_KANJI_COST + token.cost as i32;
            candidates.push(Candidate::new(
                token.surface,
                reading,
                cost,
                CandidateSource::SingleKanji,
            ));
        }
    }

    candidates
}

#[inline]
pub(crate) fn is_date_reading(reading: &str) -> bool {
    matches!(
        reading,
        "きょう" | "ほんじつ" | "あした" | "あす" | "みょうにち" | "あさって" | "きのう" | "さくじつ" | "おととい"
    )
}

/// 「きょう」などの日付表現。
pub fn date_candidates(reading: &str, today: NaiveDate) -> Vec<Candidate> {
    let offset: i64 = match reading {
        "きょう" | "ほんじつ" => 0,
        "あした" | "あす" | "みょうにち" => 1,
        "あさって" => 2,
        "きのう" | "さくじつ" => -1,
        "おととい" => -2,
        _ => return Vec::new(),
    };

    let target = if offset >= 0 {
        today.checked_add_days(Days::new(offset as u64))
    } else {
        today.checked_sub_days(Days::new((-offset) as u64))
    };
    let Some(d) = target else {
        return Vec::new();
    };

    let y = d.year();
    let m = d.month();
    let day = d.day();

    let mut surfaces = vec![
        format!("{y}/{m:02}/{day:02}"),
        format!("{y}-{m:02}-{day:02}"),
        format!("{y}年{m}月{day}日"),
    ];

    if let Some(reiwa_start) = NaiveDate::from_ymd_opt(2019, 5, 1)
        && d >= reiwa_start
    {
        let reiwa_year = y - 2018;
        let era_str = if reiwa_year == 1 {
            "元".to_string()
        } else {
            reiwa_year.to_string()
        };
        surfaces.push(format!("令和{era_str}年{m}月{day}日"));
    }

    const WEEKDAYS: [&str; 7] = ["日", "月", "火", "水", "木", "金", "土"];
    if let Some(&weekday) = WEEKDAYS.get(d.weekday().num_days_from_sunday() as usize) {
        surfaces.push(format!("{m}月{day}日({weekday})"));
    }

    surfaces
        .into_iter()
        .enumerate()
        .map(|(i, surface)| {
            Candidate::new(
                surface,
                reading,
                DATE_COST + i as i32,
                CandidateSource::Date,
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::subset_dictionary;

    #[test]
    fn script_basic() {
        let cands = script_candidates("てんき");
        let surfaces: Vec<_> = cands.iter().map(|c| c.surface.as_str()).collect();
        let sources: Vec<_> = cands.iter().map(|c| c.source).collect();
        let costs: Vec<_> = cands.iter().map(|c| c.cost).collect();
        assert_eq!(surfaces, vec!["てんき", "テンキ", "ﾃﾝｷ"]);
        assert_eq!(
            sources,
            vec![
                CandidateSource::Hiragana,
                CandidateSource::Katakana,
                CandidateSource::HalfWidthKatakana,
            ]
        );
        assert_eq!(costs, vec![30_000, 30_001, 30_002]);
    }

    #[test]
    fn script_ascii() {
        let cands = script_candidates("abc");
        let surfaces: Vec<_> = cands.iter().map(|c| c.surface.as_str()).collect();
        let sources: Vec<_> = cands.iter().map(|c| c.source).collect();
        let costs: Vec<_> = cands.iter().map(|c| c.cost).collect();
        assert_eq!(surfaces, vec!["abc", "ａｂｃ"]);
        assert_eq!(
            sources,
            vec![CandidateSource::Hiragana, CandidateSource::FullWidth]
        );
        assert_eq!(costs, vec![30_000, 30_001]);
    }

    #[test]
    fn script_empty() {
        assert!(script_candidates("").is_empty());
    }

    #[test]
    fn number_basic() {
        let cands = number_candidates("123円", "123えん");
        let surfaces: Vec<_> = cands.iter().map(|c| c.surface.as_str()).collect();
        assert_eq!(surfaces, vec!["１２３円", "百二十三円", "一二三円"]);
    }

    #[test]
    fn number_commas_and_leading_zero() {
        let cands = number_candidates("01234", "01234");
        let surfaces: Vec<_> = cands.iter().map(|c| c.surface.as_str()).collect();
        assert_eq!(surfaces, vec!["０１２３４", "〇一二三四", "01,234"]);
    }

    #[test]
    fn number_none() {
        assert!(number_candidates("天気", "てんき").is_empty());
    }

    #[test]
    fn single_kanji_basic() {
        let dict = subset_dictionary();
        let cands = single_kanji_candidates(&dict, "き");
        let surfaces: Vec<_> = cands.iter().map(|c| c.surface.as_str()).collect();
        assert_eq!(surfaces, vec!["木", "気", "機", "器"]);
        assert_eq!(cands[0].cost, 40_000 + 4500);
    }

    #[test]
    fn single_kanji_skips_multi_char() {
        let dict = subset_dictionary();
        let cands = single_kanji_candidates(&dict, "きょう");
        let surfaces: Vec<_> = cands.iter().map(|c| c.surface.as_str()).collect();
        assert_eq!(surfaces, vec!["京", "強", "教"]);
    }

    #[test]
    fn date_today() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
        let cands = date_candidates("きょう", today);
        let surfaces: Vec<_> = cands.iter().map(|c| c.surface.as_str()).collect();
        assert_eq!(
            surfaces,
            vec![
                "2026/12/11",
                "2026-12-11",
                "2026年12月11日",
                "令和8年12月11日",
                "12月11日(金)",
            ]
        );
    }

    #[test]
    fn date_offsets() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 31).unwrap();
        assert_eq!(date_candidates("あした", today)[0].surface, "2027/01/01");
        assert_eq!(date_candidates("おととい", today)[0].surface, "2026/12/29");
    }

    #[test]
    fn date_reiwa_gannen_and_heisei() {
        let reiwa_start = NaiveDate::from_ymd_opt(2019, 5, 1).unwrap();
        let cands = date_candidates("きょう", reiwa_start);
        assert_eq!(cands[3].surface, "令和元年5月1日");

        let heisei_end = NaiveDate::from_ymd_opt(2019, 4, 30).unwrap();
        let cands = date_candidates("きょう", heisei_end);
        assert_eq!(cands.len(), 4);
        assert_eq!(cands[3].surface, "4月30日(火)");
        assert_eq!(cands[3].cost, DATE_COST + 3);
    }

    #[test]
    fn date_unknown_reading() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
        assert!(date_candidates("てんき", today).is_empty());
    }
}
