use ime_dict::Dictionary;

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

trait Matcher {
    fn is_name(&self, c: &Candidate) -> bool;
    fn is_adverb(&self, c: &Candidate) -> bool;
    #[inline]
    fn may_start_with(&self, _c: char) -> bool {
        true
    }
    /// Returns `Some(token)` if `left` could match any collocation, where `token` is
    /// passed to `matches_suffix` (for FST lookup, the compiled node address).
    fn prefix_token(&self, left: &str) -> Option<u64>;
    fn matches_suffix(&self, left: &str, token: u64, right: &str) -> bool;
}

impl Matcher for Collocations<'_> {
    #[inline]
    fn is_name(&self, c: &Candidate) -> bool {
        (self.is_name)(c)
    }

    #[inline]
    fn is_adverb(&self, c: &Candidate) -> bool {
        (self.is_adverb)(c)
    }

    #[inline]
    fn prefix_token(&self, _left: &str) -> Option<u64> {
        Some(0)
    }

    #[inline]
    fn matches_suffix(&self, left: &str, _token: u64, right: &str) -> bool {
        (self.exists)(left, right)
    }
}

struct DictMatcher<'a> {
    dict: &'a Dictionary,
    name_ids: &'a [u16],
    adverb_ids: &'a [bool],
}

impl Matcher for DictMatcher<'_> {
    #[inline]
    fn is_name(&self, c: &Candidate) -> bool {
        c.lid != 0 && self.name_ids.contains(&c.lid)
    }

    #[inline]
    fn is_adverb(&self, c: &Candidate) -> bool {
        self.adverb_ids
            .get(c.lid as usize)
            .copied()
            .unwrap_or(false)
            && self
                .adverb_ids
                .get(c.rid as usize)
                .copied()
                .unwrap_or(false)
    }

    #[inline]
    fn may_start_with(&self, c: char) -> bool {
        self.dict.collocation_may_start_with(c)
    }

    #[inline]
    fn prefix_token(&self, left: &str) -> Option<u64> {
        self.dict.collocation_prefix_addr(left)
    }

    #[inline]
    fn matches_suffix(&self, _left: &str, token: u64, right: &str) -> bool {
        self.dict.has_collocation_suffix(token, right)
    }
}

#[derive(Default)]
pub(crate) struct CollocationScratch {
    changed: Vec<bool>,
    left_arena: String,
    left_ranges: Vec<(u32, u32)>,
    right_arena: String,
    right_tokens: Vec<(usize, u32, u32)>,
    tmp_ranges: Vec<(u32, u32)>,
}

/// 文節の候補をコロケーションに合わせて並べ替える。1 つでも変えたら true。
pub fn rewrite(segments: &mut [Segment], ctx: &Collocations<'_>) -> bool {
    let mut scratch = CollocationScratch::default();
    rewrite_with(segments, ctx, &mut scratch)
}

pub(crate) fn rewrite_dict(
    segments: &mut [Segment],
    dict: &Dictionary,
    name_ids: &[u16],
    adverb_ids: &[bool],
    scratch: &mut CollocationScratch,
) -> bool {
    let matcher = DictMatcher {
        dict,
        name_ids,
        adverb_ids,
    };
    rewrite_with(segments, &matcher, scratch)
}

fn rewrite_with<M: Matcher>(
    segments: &mut [Segment],
    ctx: &M,
    scratch: &mut CollocationScratch,
) -> bool {
    let n = segments.len();
    scratch.changed.clear();
    scratch.changed.resize(n, false);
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
        if i + 1 < n && using_next(segments, i, i + 1, ctx, scratch) {
            any = true;
            rewrote_next = true;
            scratch.changed[i] = true;
            scratch.changed[i + 1] = true;
        }
        if !scratch.changed[i]
            && !rewrote_next
            && i > 0
            && from_prev(segments, i - 1, i, ctx, scratch)
        {
            any = true;
            scratch.changed[i - 1] = true;
            scratch.changed[i] = true;
        }
        if i >= 2
            && !segments[i - 1].candidates.is_empty()
            && ctx.is_adverb(&segments[i - 1].candidates[0])
            && !segments[i].candidates.is_empty()
        {
            let cand0 = &segments[i].candidates[0];
            if (cand0.content != cand0.surface || cand0.surface != "・")
                && ((!scratch.changed[i - 2]
                    && !scratch.changed[i]
                    && using_next(segments, i - 2, i, ctx, scratch))
                    || (!scratch.changed[i] && from_prev(segments, i - 2, i, ctx, scratch)))
            {
                any = true;
                scratch.changed[i] = true;
                scratch.changed[i - 2] = true;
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

#[inline]
fn is_number(c: char) -> bool {
    script(c) == Script::Number
        || matches!(
            c,
            '〇' | '一'
                | '二'
                | '三'
                | '四'
                | '五'
                | '六'
                | '七'
                | '八'
                | '九'
                | '十'
                | '百'
                | '千'
                | '万'
                | '億'
                | '兆'
        )
}

#[inline]
fn contains_number(s: &str) -> bool {
    s.chars().any(is_number)
}

#[inline]
fn normalize_char(c: char, remove_number: bool) -> Option<char> {
    match c {
        '％' => Some('%'),
        '～' => Some('〜'),
        _ if (script(c) != Script::Unknown && (!remove_number || !is_number(c)))
            || matches!(c, '々' | '%' | '〆' | '〜') =>
        {
            Some(c)
        }
        _ => None,
    }
}

#[inline]
fn normalize_into(s: &str, remove_number: bool, out: &mut String) {
    for c in s.chars() {
        if let Some(m) = normalize_char(c, remove_number) {
            out.push(m);
        }
    }
}

#[cfg(test)]
fn normalize(s: &str, remove_number: bool) -> String {
    let mut out = String::with_capacity(s.len());
    normalize_into(s, remove_number, &mut out);
    out
}

#[inline]
fn normalized_nonempty_and_not_hiragana(s: &str, remove_number: bool) -> bool {
    let mut any = false;
    let mut all_hiragana = true;
    for c in s.chars() {
        if let Some(m) = normalize_char(c, remove_number) {
            any = true;
            if script(m) != Script::Hiragana {
                all_hiragana = false;
                break;
            }
        }
    }
    any && !all_hiragana
}

#[inline]
fn normalized_eq(a: &str, b: &str, remove_number: bool) -> bool {
    let ia = a.chars().filter_map(|c| normalize_char(c, remove_number));
    let ib = b.chars().filter_map(|c| normalize_char(c, remove_number));
    ia.eq(ib)
}

#[inline]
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

/// Parses a leading-kanji + particle + kanji-containing-suffix compound in one pass.
/// Because all 8 particles are hiragana with distinct first characters, at most one
/// particle can match right after the leading kanji run.
#[inline]
fn parse_any_compound(v: &str) -> Option<(&str, &'static str, &str)> {
    let mut iter = v.char_indices();
    let (pos, ch) = loop {
        let (idx, c) = iter.next()?;
        if script(c) != Script::Kanji {
            if idx == 0 {
                return None;
            }
            break (idx, c);
        }
    };
    let p = match ch {
        'が' => "が",
        'を' => "を",
        'に' => "に",
        'へ' => "へ",
        'と' => "と",
        'か' => "から",
        'よ' => "より",
        'で' => "で",
        _ => return None,
    };
    let second = v[pos..].strip_prefix(p)?;
    if second.is_empty() || !second.chars().any(|c| script(c) == Script::Kanji) {
        return None;
    }
    Some((&v[..pos], p, second))
}

struct TopInfo<'a> {
    value: &'a str,
    content: &'a str,
    content_len: usize,
    aux: &'a str,
    aux_len: usize,
    has_number: bool,
    value_script: Script,
    content_script: Script,
    compound_particle: Option<&'static str>,
}

impl<'a> TopInfo<'a> {
    fn new(top: &'a Candidate) -> Self {
        let value = top.surface.as_str();
        let content = top.content.as_str();
        let content_len = char_len(content);
        let aux = value
            .strip_prefix(content)
            .unwrap_or_else(|| skip_chars(value, content_len));
        let aux_len = char_len(aux);
        TopInfo {
            value,
            content,
            content_len,
            aux,
            aux_len,
            has_number: contains_number(value),
            value_script: script_of(value),
            content_script: script_of(content),
            compound_particle: parse_any_compound(value).map(|(_, p, _)| p),
        }
    }
}

#[cfg(test)]
fn lookup_tokens(cand: &Candidate, top: &Candidate, side: Side) -> Option<Vec<String>> {
    let top_info = TopInfo::new(top);
    let mut arena = String::new();
    let mut ranges = Vec::new();
    if push_lookup_tokens(cand, &top_info, side, &mut arena, &mut ranges) {
        Some(
            ranges
                .into_iter()
                .map(|(s, e)| arena[s as usize..e as usize].to_string())
                .collect(),
        )
    } else {
        None
    }
}

/// Pushes `cand`'s lookup tokens into `arena` and their byte ranges into `ranges`.
/// Returns `false` (leaving `arena`/`ranges` untouched) if `cand` should not be matched.
fn push_lookup_tokens(
    cand: &Candidate,
    top: &TopInfo<'_>,
    side: Side,
    arena: &mut String,
    ranges: &mut Vec<(u32, u32)>,
) -> bool {
    let value = cand.surface.as_str();
    let content = cand.content.as_str();
    let top_value = top.value;
    let top_content = top.content;
    let top_content_len = top.content_len;
    let top_aux = top.aux;
    let top_aux_len = top.aux_len;
    let remove_number = side == Side::Left;

    let content_len = char_len(content);

    // 1
    if side == Side::Right && value != top_value && top_content_len >= 2 && content_len == 1 {
        return false;
    }

    // 3
    if contains_number(value) != top.has_number {
        return false;
    }

    // 4
    if side == Side::Left
        && top_aux_len == 0
        && top_value != value
        && top.value_script == Script::Katakana
    {
        return false;
    }

    let start_arena = arena.len();
    let start_ranges = ranges.len();

    // 2
    if side == Side::Left {
        let s = arena.len() as u32;
        normalize_into(value, true, arena);
        ranges.push((s, arena.len() as u32));
    } else {
        let s = arena.len() as u32;
        arena.push_str(content);
        ranges.push((s, arena.len() as u32));
        if content.starts_with('て') {
            let s = arena.len() as u32;
            normalize_into(
                take_chars(content, content_len.saturating_sub(1)),
                false,
                arena,
            );
            ranges.push((s, arena.len() as u32));
        }
    }

    // 5
    if top_content_len == 1 && matches!(top_content, "お" | "御" | "ご") {
        return true;
    }

    // 6
    let (aux, aux_len, value_len) = if let Some(aux) = value.strip_prefix(content) {
        let aux_len = char_len(aux);
        (aux, aux_len, content_len + aux_len)
    } else {
        let aux = skip_chars(value, content_len);
        (aux, char_len(aux), char_len(value))
    };
    if !aux.is_empty()
        && normalized_nonempty_and_not_hiragana(aux, remove_number)
        && (side == Side::Right || !normalized_eq(aux, top_aux, remove_number))
    {
        arena.truncate(start_arena);
        ranges.truncate(start_ranges);
        return false;
    }

    // 7
    if let Some(p) = top.compound_particle
        && let Some((first, p2, second)) = parse_any_compound(value)
        && p2 == p
    {
        if side == Side::Left {
            let s = arena.len() as u32;
            arena.push_str(second);
            ranges.push((s, arena.len() as u32));
            let s = arena.len() as u32;
            arena.push_str(first);
            arena.push_str(p);
            ranges.push((s, arena.len() as u32));
        } else {
            let s = arena.len() as u32;
            arena.push_str(first);
            ranges.push((s, arena.len() as u32));
        }
    }

    // 8
    if top_aux_len == 0 && aux_len == 2 && top_value.ends_with("いる") && aux.ends_with("いる")
    {
        if side == Side::Right {
            let s = arena.len() as u32;
            normalize_into(value, false, arena);
            ranges.push((s, arena.len() as u32));
        }
        return true;
    }
    if aux_len == 0 && top_aux_len == 2 && value.ends_with("いる") && top_aux.ends_with("いる")
    {
        if side == Side::Right {
            let s = arena.len() as u32;
            normalize_into(take_chars(value, value_len.saturating_sub(2)), false, arena);
            ranges.push((s, arena.len() as u32));
        }
        return true;
    }
    if top_aux_len == 0 && aux_len == 2 && top_value.ends_with("せる") && aux.ends_with("せる")
    {
        if side == Side::Right {
            let s = arena.len() as u32;
            normalize_into(value, false, arena);
            ranges.push((s, arena.len() as u32));
        }
        return true;
    }
    if aux_len == 0 && top_aux_len == 2 && value.ends_with("せる") && top_aux.ends_with("せる")
    {
        if side == Side::Right {
            let s = arena.len() as u32;
            normalize_into(take_chars(value, value_len.saturating_sub(2)), false, arena);
            ranges.push((s, arena.len() as u32));
        }
        return true;
    }
    if aux_len == 2 && aux.ends_with("する") {
        if !matches!(
            script_of(content),
            Script::Katakana | Script::Hiragana | Script::Kanji | Script::Alphabet
        ) {
            arena.truncate(start_arena);
            ranges.truncate(start_ranges);
            return false;
        }
        if side == Side::Right {
            let s = arena.len() as u32;
            normalize_into(take_chars(value, value_len.saturating_sub(1)), false, arena);
            ranges.push((s, arena.len() as u32));
        }
        return true;
    }
    if aux_len == 0 && value.ends_with('る') {
        if side == Side::Right {
            let s = arena.len() as u32;
            normalize_into(take_chars(value, value_len.saturating_sub(1)), false, arena);
            ranges.push((s, arena.len() as u32));
        }
        return true;
    }
    if value.ends_with('す') {
        let stem = take_chars(value, value_len.saturating_sub(1));
        if !stem.is_empty() && stem.chars().all(|c| script(c) == Script::Kanji) {
            if side == Side::Right {
                let s = arena.len() as u32;
                normalize_into(value, false, arena);
                arena.push('る');
                ranges.push((s, arena.len() as u32));
            }
            return true;
        }
    }
    if content.ends_with('し') && top_content.ends_with('し') && aux == "た" && top_aux == "た"
    {
        if side == Side::Right {
            let stem = take_chars(content, content_len.saturating_sub(1));
            if !stem.is_empty() && stem.chars().all(|c| script(c) == Script::Kanji) {
                let s = arena.len() as u32;
                normalize_into(stem, false, arena);
                ranges.push((s, arena.len() as u32));
            }
        }
        return true;
    }

    // 9
    if value_len.checked_sub(content_len) != Some(top_aux_len) {
        arena.truncate(start_arena);
        ranges.truncate(start_ranges);
        return false;
    }

    // 10
    if top.content_script == Script::Hiragana && script_of(content) == Script::Katakana {
        arena.truncate(start_arena);
        ranges.truncate(start_ranges);
        return false;
    }

    // 11
    if side == Side::Right && top.content_script == Script::Katakana && value != top_value {
        arena.truncate(start_arena);
        ranges.truncate(start_ranges);
        return false;
    }

    // 12
    if top_content_len == 1 && top.content_script == Script::Hiragana {
        arena.truncate(start_arena);
        ranges.truncate(start_ranges);
        return false;
    }

    // 13
    if top_content_len == 1
        && content_len == 1
        && top_aux_len >= 2
        && aux_len >= 2
        && top.content_script == Script::Kanji
        && script_of(content) == Script::Kanji
        && top_content != content
    {
        arena.truncate(start_arena);
        ranges.truncate(start_ranges);
        return false;
    }

    // 14
    true
}

fn promote(seg: &mut Segment, i: usize) {
    if i > 0 && i < seg.candidates.len() {
        let c = seg.candidates.remove(i);
        seg.candidates.insert(0, c);
    }
}

fn eligible<M: Matcher>(seg: &Segment, i: usize, ctx: &M) -> bool {
    seg.candidates[i].cost <= seg.candidates[0].cost.saturating_add(MAX_COST_DIFF)
        && !ctx.is_name(&seg.candidates[i])
}

#[inline]
fn surface_may_match_left<M: Matcher>(surface: &str, ctx: &M) -> bool {
    surface.chars().any(|c| {
        let m = match c {
            '％' => '%',
            '～' => '〜',
            _ => c,
        };
        ctx.may_start_with(m)
    })
}

fn using_next<M: Matcher>(
    segments: &mut [Segment],
    left_index: usize,
    right_index: usize,
    ctx: &M,
    scratch: &mut CollocationScratch,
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

    let left_limit = left.candidates.len().min(MAX_CANDIDATES);
    let any_possible = (0..left_limit).any(|i| {
        eligible(left, i, ctx) && surface_may_match_left(&left.candidates[i].surface, ctx)
    });
    if !any_possible {
        return false;
    }

    let left_top = TopInfo::new(&left.candidates[0]);
    let mut right_built = false;

    for i in 0..left_limit {
        if !eligible(left, i, ctx) || !surface_may_match_left(&left.candidates[i].surface, ctx) {
            continue;
        }
        scratch.left_arena.clear();
        scratch.left_ranges.clear();
        if !push_lookup_tokens(
            &left.candidates[i],
            &left_top,
            Side::Left,
            &mut scratch.left_arena,
            &mut scratch.left_ranges,
        ) {
            continue;
        }
        for &(ls, le) in &scratch.left_ranges {
            let cur = &scratch.left_arena[ls as usize..le as usize];
            let Some(token) = ctx.prefix_token(cur) else {
                continue;
            };
            if !right_built {
                right_built = true;
                scratch.right_arena.clear();
                scratch.right_tokens.clear();
                let right_top = TopInfo::new(&right.candidates[0]);
                let right_limit = right.candidates.len().min(MAX_CANDIDATES);
                for j in 0..right_limit {
                    if !eligible(right, j, ctx) {
                        continue;
                    }
                    scratch.tmp_ranges.clear();
                    if push_lookup_tokens(
                        &right.candidates[j],
                        &right_top,
                        Side::Right,
                        &mut scratch.right_arena,
                        &mut scratch.tmp_ranges,
                    ) {
                        for &(rs, re) in &scratch.tmp_ranges {
                            scratch.right_tokens.push((j, rs, re));
                        }
                    }
                }
            }
            for &(j, rs, re) in &scratch.right_tokens {
                let next = &scratch.right_arena[rs as usize..re as usize];
                if ctx.matches_suffix(cur, token, next) {
                    promote(left, i);
                    promote(right, j);
                    return true;
                }
            }
        }
    }

    false
}

fn from_prev<M: Matcher>(
    segments: &mut [Segment],
    prev_index: usize,
    index: usize,
    ctx: &M,
    scratch: &mut CollocationScratch,
) -> bool {
    if prev_index >= segments.len()
        || index >= segments.len()
        || segments[prev_index].candidates.is_empty()
        || segments[index].candidates.is_empty()
    {
        return false;
    }
    let Some(first_c) = segments[prev_index].candidates[0]
        .surface
        .chars()
        .find_map(|c| normalize_char(c, true))
    else {
        return false;
    };
    if !ctx.may_start_with(first_c) {
        return false;
    }
    scratch.left_arena.clear();
    normalize_into(
        &segments[prev_index].candidates[0].surface,
        true,
        &mut scratch.left_arena,
    );
    let Some(token) = ctx.prefix_token(&scratch.left_arena) else {
        return false;
    };
    let seg = &mut segments[index];
    let top = TopInfo::new(&seg.candidates[0]);
    let limit = seg.candidates.len().min(MAX_CANDIDATES);
    for i in 0..limit {
        if !eligible(seg, i, ctx) {
            continue;
        }
        scratch.right_arena.clear();
        scratch.left_ranges.clear();
        if !push_lookup_tokens(
            &seg.candidates[i],
            &top,
            Side::Right,
            &mut scratch.right_arena,
            &mut scratch.left_ranges,
        ) {
            continue;
        }
        for &(rs, re) in &scratch.left_ranges {
            let cur = &scratch.right_arena[rs as usize..re as usize];
            if ctx.matches_suffix(&scratch.left_arena, token, cur) {
                promote(seg, i);
                return true;
            }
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
