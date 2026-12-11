use crate::candidate::Candidate;
use crate::engine::Segment;

/// 各文節で調べる候補の数。
pub const MAX_CANDIDATES: usize = 12;
/// 先頭候補とのコスト差がこれを超える候補は調べない。
pub const MAX_COST_DIFF: i32 = 3453;

pub struct Collocations<'a> {
    /// left と right を連結した文字列がコロケーションか。
    pub exists: &'a dyn Fn(&str, &str) -> bool,
    /// 人名の候補か（人名は対象外）。
    pub is_name: &'a dyn Fn(&Candidate) -> bool,
    /// 副詞の文節か（その文節を飛び越えて前後をつなぐ）。
    pub is_adverb: &'a dyn Fn(&Candidate) -> bool,
}

/// 文節の候補をコロケーションに合わせて並べ替える。1 つでも変えたら true。
pub fn rewrite(segments: &mut [Segment], ctx: &Collocations<'_>) -> bool {
    let n = segments.len();
    let mut changed = vec![false; n];
    let mut any = false;

    for i in 0..n {
        if segments[i].candidates.is_empty() {
            continue;
        }
        if segments[i]
            .reading
            .chars()
            .all(|c| script(c) == Script::Unknown)
        {
            continue;
        }
        let mut rewrote_next = false;
        if i + 1 < n && using_next(segments, i, i + 1, ctx) {
            any = true;
            rewrote_next = true;
            changed[i] = true;
            changed[i + 1] = true;
        }
        if !changed[i] && !rewrote_next && i > 0 && from_prev(segments, i - 1, i, ctx) {
            any = true;
            changed[i - 1] = true;
            changed[i] = true;
        }
        if i >= 2
            && !segments[i - 1].candidates.is_empty()
            && (ctx.is_adverb)(&segments[i - 1].candidates[0])
            && !segments[i].candidates.is_empty()
        {
            let cand0 = &segments[i].candidates[0];
            if (cand0.content != cand0.surface || cand0.surface != "・")
                && ((!changed[i - 2] && !changed[i] && using_next(segments, i - 2, i, ctx))
                    || (!changed[i] && from_prev(segments, i - 2, i, ctx)))
            {
                any = true;
                changed[i] = true;
                changed[i - 2] = true;
            }
        }
    }

    any
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Script {
    Hiragana,
    Katakana,
    Kanji,
    Number,
    Alphabet,
    Unknown,
}

fn script(c: char) -> Script {
    match c {
        '\u{3041}'..='\u{309F}' => Script::Hiragana,
        '\u{30A0}'..='\u{30FF}' | '\u{31F0}'..='\u{31FF}' | '\u{FF66}'..='\u{FF9F}' => {
            Script::Katakana
        }
        _ if crate::kana::is_kanji(c) => Script::Kanji,
        '0'..='9' | '\u{FF10}'..='\u{FF19}' => Script::Number,
        'a'..='z' | 'A'..='Z' | '\u{FF21}'..='\u{FF3A}' | '\u{FF41}'..='\u{FF5A}' => {
            Script::Alphabet
        }
        _ => Script::Unknown,
    }
}

fn script_of(s: &str) -> Script {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return Script::Unknown;
    };
    let first_script = script(first);
    if chars.all(|c| script(c) == first_script) {
        first_script
    } else {
        Script::Unknown
    }
}

fn is_number(c: char) -> bool {
    script(c) == Script::Number || "〇一二三四五六七八九十百千万億兆".contains(c)
}

fn contains_number(s: &str) -> bool {
    s.chars().any(is_number)
}

fn normalize(s: &str, remove_number: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let keep = (script(c) != Script::Unknown && (!remove_number || !is_number(c)))
            || matches!(c, '々' | '%' | '％' | '〆' | '〜' | '～');
        if keep {
            out.push(c);
        }
    }
    out.replace('％', "%").replace('～', "〜")
}

fn char_len(s: &str) -> usize {
    s.chars().count()
}

fn take_chars(s: &str, n: usize) -> &str {
    match s.char_indices().nth(n) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

fn skip_chars(s: &str, n: usize) -> &str {
    match s.char_indices().nth(n) {
        Some((idx, _)) => &s[idx..],
        None => "",
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Left,
    Right,
}

fn parse_compound(v: &str, p: &str) -> Option<(String, String)> {
    let first_char = p.chars().next()?;
    let pos = v.find(first_char)?;
    let first = &v[..pos];
    if first.is_empty() || !first.chars().all(|c| script(c) == Script::Kanji) {
        return None;
    }
    let second = v[pos..].strip_prefix(p)?;
    if second.is_empty() || !second.chars().any(|c| script(c) == Script::Kanji) {
        return None;
    }
    Some((first.to_string(), second.to_string()))
}

/// cand の照合用文字列。None なら照合しない。top はその文節の先頭候補。
fn lookup_tokens(cand: &Candidate, top: &Candidate, side: Side) -> Option<Vec<String>> {
    let value = cand.surface.as_str();
    let content = cand.content.as_str();
    let top_value = top.surface.as_str();
    let top_content = top.content.as_str();

    let value_len = char_len(value);
    let content_len = char_len(content);
    let top_content_len = char_len(top_content);
    let remove_number = side == Side::Left;

    let mut out = Vec::new();

    // 1
    if side == Side::Right && value != top_value && top_content_len >= 2 && content_len == 1 {
        return None;
    }

    // 2
    if side == Side::Left {
        out.push(normalize(value, true));
    } else {
        out.push(content.to_string());
        if content.starts_with('て') {
            out.push(normalize(
                take_chars(content, content_len.saturating_sub(1)),
                false,
            ));
        }
    }

    // 3
    if contains_number(value) != contains_number(top_value) {
        return None;
    }

    // 4
    let top_aux = skip_chars(top_value, top_content_len);
    let top_aux_len = char_len(top_aux);
    if side == Side::Left
        && top_aux_len == 0
        && top_value != value
        && script_of(top_value) == Script::Katakana
    {
        return None;
    }

    // 5
    if top_content_len == 1 && matches!(top_content, "お" | "御" | "ご") {
        return Some(out);
    }

    // 6
    let aux = skip_chars(value, content_len);
    let aux_len = char_len(aux);
    let aux_n = normalize(aux, remove_number);
    let top_aux_n = normalize(top_aux, remove_number);
    if !aux_n.is_empty()
        && script_of(&aux_n) != Script::Hiragana
        && (side == Side::Right || aux_n != top_aux_n)
    {
        return None;
    }

    // 7
    const PARTICLES: [&str; 8] = ["が", "を", "に", "へ", "と", "から", "より", "で"];
    for p in PARTICLES {
        if parse_compound(top_value, p).is_some()
            && let Some((first, second)) = parse_compound(value, p)
        {
            if side == Side::Left {
                out.push(second);
                out.push(format!("{first}{p}"));
            } else {
                out.push(first);
            }
            break;
        }
    }

    // 8
    if top_aux_len == 0 && aux_len == 2 && top_value.ends_with("いる") && aux.ends_with("いる")
    {
        if side == Side::Right {
            out.push(normalize(value, false));
        }
        return Some(out);
    }
    if aux_len == 0 && top_aux_len == 2 && value.ends_with("いる") && top_aux.ends_with("いる")
    {
        if side == Side::Right {
            out.push(normalize(
                take_chars(value, value_len.saturating_sub(2)),
                false,
            ));
        }
        return Some(out);
    }
    if top_aux_len == 0 && aux_len == 2 && top_value.ends_with("せる") && aux.ends_with("せる")
    {
        if side == Side::Right {
            out.push(normalize(value, false));
        }
        return Some(out);
    }
    if aux_len == 0 && top_aux_len == 2 && value.ends_with("せる") && top_aux.ends_with("せる")
    {
        if side == Side::Right {
            out.push(normalize(
                take_chars(value, value_len.saturating_sub(2)),
                false,
            ));
        }
        return Some(out);
    }
    if aux_len == 2 && aux.ends_with("する") {
        if !matches!(
            script_of(content),
            Script::Katakana | Script::Hiragana | Script::Kanji | Script::Alphabet
        ) {
            return None;
        }
        if side == Side::Right {
            out.push(normalize(
                take_chars(value, value_len.saturating_sub(1)),
                false,
            ));
        }
        return Some(out);
    }
    if aux_len == 0 && value.ends_with('る') {
        if side == Side::Right {
            out.push(normalize(
                take_chars(value, value_len.saturating_sub(1)),
                false,
            ));
        }
        return Some(out);
    }
    if value.ends_with('す') {
        let stem = take_chars(value, value_len.saturating_sub(1));
        if !stem.is_empty() && stem.chars().all(|c| script(c) == Script::Kanji) {
            if side == Side::Right {
                out.push(normalize(&format!("{value}る"), false));
            }
            return Some(out);
        }
    }
    if content.ends_with('し') && top_content.ends_with('し') && aux == "た" && top_aux == "た" {
        if side == Side::Right {
            let stem = take_chars(content, content_len.saturating_sub(1));
            if !stem.is_empty() && stem.chars().all(|c| script(c) == Script::Kanji) {
                out.push(normalize(stem, false));
            }
        }
        return Some(out);
    }

    // 9
    if value_len.checked_sub(content_len) != Some(top_aux_len) {
        return None;
    }

    // 10
    if script_of(top_content) == Script::Hiragana && script_of(content) == Script::Katakana {
        return None;
    }

    // 11
    if side == Side::Right && script_of(top_content) == Script::Katakana && value != top_value {
        return None;
    }

    // 12
    if top_content_len == 1 && script_of(top_content) == Script::Hiragana {
        return None;
    }

    // 13
    if top_content_len == 1
        && content_len == 1
        && top_aux_len >= 2
        && aux_len >= 2
        && script_of(top_content) == Script::Kanji
        && script_of(content) == Script::Kanji
        && top_content != content
    {
        return None;
    }

    // 14
    Some(out)
}

fn promote(seg: &mut Segment, i: usize) {
    if i > 0 && i < seg.candidates.len() {
        let c = seg.candidates.remove(i);
        seg.candidates.insert(0, c);
    }
}

fn eligible(seg: &Segment, i: usize, ctx: &Collocations<'_>) -> bool {
    seg.candidates[i].cost <= seg.candidates[0].cost.saturating_add(MAX_COST_DIFF)
        && !(ctx.is_name)(&seg.candidates[i])
}

fn using_next(
    segments: &mut [Segment],
    left_index: usize,
    right_index: usize,
    ctx: &Collocations<'_>,
) -> bool {
    if left_index == right_index || left_index >= segments.len() || right_index >= segments.len() {
        return false;
    }
    let (left, right) = if left_index < right_index {
        let (head, tail) = segments.split_at_mut(right_index);
        (&mut head[left_index], &mut tail[0])
    } else {
        let (head, tail) = segments.split_at_mut(left_index);
        (&mut tail[0], &mut head[right_index])
    };
    if left.candidates.is_empty() || right.candidates.is_empty() {
        return false;
    }

    let right_limit = right.candidates.len().min(MAX_CANDIDATES);
    let mut nexts: Vec<(usize, Vec<String>)> = Vec::new();
    for j in 0..right_limit {
        if eligible(right, j, ctx)
            && let Some(ts) = lookup_tokens(&right.candidates[j], &right.candidates[0], Side::Right)
        {
            nexts.push((j, ts));
        }
    }

    let left_limit = left.candidates.len().min(MAX_CANDIDATES);
    for i in 0..left_limit {
        if !eligible(left, i, ctx) {
            continue;
        }
        let Some(curs) = lookup_tokens(&left.candidates[i], &left.candidates[0], Side::Left) else {
            continue;
        };
        for cur in &curs {
            for (j, ts) in &nexts {
                for next in ts {
                    if (ctx.exists)(cur, next) {
                        promote(left, i);
                        promote(right, *j);
                        return true;
                    }
                }
            }
        }
    }

    false
}

fn from_prev(
    segments: &mut [Segment],
    prev_index: usize,
    index: usize,
    ctx: &Collocations<'_>,
) -> bool {
    if prev_index >= segments.len()
        || index >= segments.len()
        || segments[prev_index].candidates.is_empty()
        || segments[index].candidates.is_empty()
    {
        return false;
    }
    let prev = normalize(&segments[prev_index].candidates[0].surface, true);
    let seg = &mut segments[index];
    let limit = seg.candidates.len().min(MAX_CANDIDATES);
    for i in 0..limit {
        if !eligible(seg, i, ctx) {
            continue;
        }
        let Some(curs) = lookup_tokens(&seg.candidates[i], &seg.candidates[0], Side::Right) else {
            continue;
        };
        if curs.iter().any(|cur| (ctx.exists)(&prev, cur)) {
            promote(seg, i);
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(surface: &str, content: &str, cost: i32) -> Candidate {
        let mut c = Candidate::new(
            surface,
            "",
            cost,
            crate::candidate::CandidateSource::Conversion,
        );
        c.content = content.to_string();
        c
    }

    fn seg(reading: &str, cands: Vec<Candidate>) -> Segment {
        Segment {
            begin: 0,
            end: 0,
            reading: reading.to_string(),
            candidates: cands,
        }
    }

    fn default_exists(l: &str, r: &str) -> bool {
        [
            "機械が止まる",
            "風邪をひく",
            "銀行口座の開設",
            "公訴権の濫用",
            "こっちに来い",
        ]
        .contains(&format!("{l}{r}").as_str())
    }

    fn default_ctx<'a>() -> Collocations<'a> {
        Collocations {
            exists: &default_exists,
            is_name: &|_| false,
            is_adverb: &|_| false,
        }
    }

    #[test]
    fn promotes_both_segments() {
        let mut segments = [
            seg(
                "きかいが",
                vec![cand("機会が", "機会", 1000), cand("機械が", "機械", 1500)],
            ),
            seg("とまる", vec![cand("止まる", "止まる", 500)]),
        ];
        assert!(rewrite(&mut segments, &default_ctx()));
        assert_eq!(segments[0].candidates[0].surface, "機械が");
        assert_eq!(segments[1].candidates[0].surface, "止まる");
    }

    #[test]
    fn right_content_is_used() {
        let mut segments = [
            seg(
                "かぜを",
                vec![cand("風を", "風", 900), cand("風邪を", "風邪", 1200)],
            ),
            seg(
                "ひく",
                vec![cand("引く", "引く", 500), cand("ひく", "ひく", 800)],
            ),
        ];
        assert!(rewrite(&mut segments, &default_ctx()));
        assert_eq!(segments[0].candidates[0].surface, "風邪を");
        assert_eq!(segments[1].candidates[0].surface, "ひく");
    }

    #[test]
    fn cost_gap_blocks() {
        let mut segments = [
            seg(
                "きかいが",
                vec![
                    cand("機会が", "機会", 1000),
                    cand("機械が", "機械", 1000 + 3454),
                ],
            ),
            seg("とまる", vec![cand("止まる", "止まる", 500)]),
        ];
        assert!(!rewrite(&mut segments, &default_ctx()));
        assert_eq!(segments[0].candidates[0].surface, "機会が");
        assert_eq!(segments[1].candidates[0].surface, "止まる");
    }

    #[test]
    fn name_is_skipped() {
        let mut segments = [
            seg(
                "きかいが",
                vec![cand("機会が", "機会", 1000), cand("機械が", "機械", 1500)],
            ),
            seg("とまる", vec![cand("止まる", "止まる", 500)]),
        ];
        let ctx = Collocations {
            exists: &default_exists,
            is_name: &|c: &Candidate| c.surface == "機械が",
            is_adverb: &|_| false,
        };
        assert!(!rewrite(&mut segments, &ctx));
    }

    #[test]
    fn from_previous_segment() {
        let mut segments = [
            seg("こっちに", vec![cand("こっちに", "こっち", 100)]),
            seg(
                "こい",
                vec![cand("濃い", "濃い", 500), cand("来い", "来い", 900)],
            ),
        ];
        assert!(rewrite(&mut segments, &default_ctx()));
        assert_eq!(segments[1].candidates[0].surface, "来い");
    }

    #[test]
    fn no_match_keeps_order() {
        let mut segments = [
            seg(
                "いぬが",
                vec![cand("犬が", "犬", 100), cand("戌が", "戌", 200)],
            ),
            seg("はしる", vec![cand("走る", "走る", 100)]),
        ];
        assert!(!rewrite(&mut segments, &default_ctx()));
        assert_eq!(segments[0].candidates[0].surface, "犬が");
        assert_eq!(segments[0].candidates[1].surface, "戌が");
        assert_eq!(segments[1].candidates[0].surface, "走る");
    }

    #[test]
    fn normalize_rules() {
        assert_eq!(normalize("１２３円です。", true), "円です");
        assert_eq!(normalize("50％", false), "50%");
        assert_eq!(normalize("今日、晴れ", false), "今日晴れ");
    }

    #[test]
    fn lookup_rejects_number_mismatch() {
        assert!(lookup_tokens(&cand("1個", "1", 0), &cand("一個", "一", 0), Side::Left).is_some());
        assert!(lookup_tokens(&cand("個", "個", 0), &cand("一個", "一", 0), Side::Left).is_none());
    }
}
