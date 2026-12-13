//! Kana, width, and Japanese numeral conversions.

#[inline]
fn hiragana_char_to_katakana(c: char) -> char {
    match c {
        '\u{3041}'..='\u{3096}' => char::from_u32(c as u32 + 0x60).unwrap_or(c),
        '\u{309D}' => '\u{30FD}',
        '\u{309E}' => '\u{30FE}',
        _ => c,
    }
}

/// ひらがな（U+3041..=U+3096）を +0x60 してカタカナに。ゝ(U+309D)→ヽ(U+30FD)、ゞ(U+309E)→ヾ(U+30FE)。他はそのまま。
pub fn hiragana_to_katakana(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        out.push(hiragana_char_to_katakana(c));
    }
    out
}

/// カタカナ（U+30A1..=U+30F6）を -0x60 してひらがなに。ヽ→ゝ、ヾ→ゞ。他はそのまま。
pub fn katakana_to_hiragana(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        out.push(match c {
            '\u{30A1}'..='\u{30F6}' => char::from_u32(c as u32 - 0x60).unwrap_or(c),
            '\u{30FD}' => '\u{309D}',
            '\u{30FE}' => '\u{309E}',
            _ => c,
        });
    }
    out
}

/// Direct lookup table for `U+30A1..=U+30F4` ('ァ'..='ヴ') to halfwidth katakana.
const KATAKANA_HW_TABLE: [&str; 84] = [
    "ｧ", "ｱ", "ｨ", "ｲ", "ｩ", "ｳ", "ｪ", "ｴ", "ｫ", "ｵ", // ァ..オ (30A1..30AA)
    "ｶ", "ｶﾞ", "ｷ", "ｷﾞ", "ｸ", "ｸﾞ", "ｹ", "ｹﾞ", "ｺ", "ｺﾞ", // カ..ゴ (30AB..30B4)
    "ｻ", "ｻﾞ", "ｼ", "ｼﾞ", "ｽ", "ｽﾞ", "ｾ", "ｾﾞ", "ｿ", "ｿﾞ", // サ..ゾ (30B5..30BE)
    "ﾀ", "ﾀﾞ", "ﾁ", "ﾁﾞ", "ｯ", "ﾂ", "ﾂﾞ", "ﾃ", "ﾃﾞ", "ﾄ", "ﾄﾞ", // タ..ド (30BF..30C9)
    "ﾅ", "ﾆ", "ﾇ", "ﾈ", "ﾉ", // ナ..ノ (30CA..30CE)
    "ﾊ", "ﾊﾞ", "ﾊﾟ", "ﾋ", "ﾋﾞ", "ﾋﾟ", "ﾌ", "ﾌﾞ", "ﾌﾟ", "ﾍ", "ﾍﾞ", "ﾍﾟ", "ﾎ", "ﾎﾞ",
    "ﾎﾟ", // ハ..ポ (30CF..30DD)
    "ﾏ", "ﾐ", "ﾑ", "ﾒ", "ﾓ", // マ..モ (30DE..30E2)
    "ｬ", "ﾔ", "ｭ", "ﾕ", "ｮ", "ﾖ", // ャ..ヨ (30E3..30E8)
    "ﾗ", "ﾘ", "ﾙ", "ﾚ", "ﾛ", // ラ..ロ (30E9..30ED)
    "", "ﾜ", "", "", "ｦ", "ﾝ", "ｳﾞ", // ヮ ワ ヰ ヱ ヲ ン ヴ (30EE..30F4)
];

#[inline]
fn katakana_char_to_halfwidth(c: char) -> Option<&'static str> {
    let u = c as u32;
    if (0x30A1..=0x30F4).contains(&u) {
        let s = KATAKANA_HW_TABLE[(u - 0x30A1) as usize];
        return if s.is_empty() { None } else { Some(s) };
    }
    match c {
        'ー' => Some("ｰ"),
        '。' => Some("｡"),
        '、' => Some("､"),
        '「' => Some("｢"),
        '」' => Some("｣"),
        '・' => Some("･"),
        _ => None,
    }
}

#[inline]
pub(crate) fn push_halfwidth_from_katakana(katakana: &str, out: &mut String) {
    out.reserve(katakana.len());
    for c in katakana.chars() {
        if let Some(hw) = katakana_char_to_halfwidth(c) {
            out.push_str(hw);
        } else {
            out.push(c);
        }
    }
}

pub(crate) fn push_halfwidth_katakana(s: &str, out: &mut String) {
    out.reserve(s.len());
    for c in s.chars() {
        let kc = hiragana_char_to_katakana(c);
        if let Some(hw) = katakana_char_to_halfwidth(kc) {
            out.push_str(hw);
        } else {
            out.push(kc);
        }
    }
}

/// ひらがな・カタカナを半角カタカナに。先に hiragana_to_katakana してから、表で 1 文字ずつ置き換える。表に無い文字はそのまま。
pub fn to_halfwidth_katakana(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    push_halfwidth_katakana(s, &mut out);
    out
}

/// ASCII の '!'..='~' を +0xFEE0 した全角に、' ' を U+3000 に。他はそのまま。
pub fn to_fullwidth_ascii(s: &str) -> String {
    let mut out = String::with_capacity(s.len().saturating_mul(3));
    for c in s.chars() {
        out.push(match c {
            '!'..='~' => char::from_u32(c as u32 + 0xFEE0).unwrap_or(c),
            ' ' => '\u{3000}',
            _ => c,
        });
    }
    out
}

/// to_fullwidth_ascii の逆（U+FF01..=U+FF5E → -0xFEE0、U+3000 → ' '）。
pub fn to_halfwidth_ascii(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        out.push(match c {
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            '\u{3000}' => ' ',
            _ => c,
        });
    }
    out
}

/// Bit 0: contains fullwidth ASCII (`U+FF01..=U+FF5E` or `U+3000`).
/// Bit 1: contains ASCII digit (`'0'..='9'`).
#[inline]
pub(crate) fn scan_number_chars(s: &str) -> u8 {
    let b = s.as_bytes();
    let mut flags = 0u8;
    let mut i = 0;
    while i < b.len() {
        let byte = b[i];
        if byte.wrapping_sub(b'0') < 10 {
            flags |= 2;
        } else if byte == 0xEF && i + 2 < b.len() {
            let b1 = b[i + 1];
            let b2 = b[i + 2];
            if (b1 == 0xBC && b2 >= 0x81) || (b1 == 0xBD && b2 <= 0x9E) {
                flags |= 1;
                return flags;
            }
        } else if byte == 0x80 && i > 0 && b[i - 1] == 0xE3 && i + 1 < b.len() && b[i + 1] == 0x80 {
            flags |= 1;
            return flags;
        }
        i += 1;
    }
    flags
}

#[inline]
pub(crate) fn is_kanji_numeral(c: char) -> bool {
    matches!(
        c,
        '〇' | '零'
            | '一'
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

pub fn is_hiragana(c: char) -> bool {
    matches!(c, '\u{3041}'..='\u{309F}')
}

pub fn is_katakana(c: char) -> bool {
    matches!(c, '\u{30A1}'..='\u{30FF}')
}

pub fn is_kanji(c: char) -> bool {
    matches!(
        c,
        '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}' | '\u{F900}'..='\u{FAFF}' | '々'
    )
}

/// 文字列が空でなく、すべてひらがな（is_hiragana）または 'ー' なら true
pub fn is_all_hiragana(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| is_hiragana(c) || c == 'ー')
}

/// 0 → "〇"。それ以外は位取りの漢数字: 一 二 三 四 五 六 七 八 九 と 十 百 千、4 桁ごとに 万 億 兆 京。
/// 十・百・千の前の「一」は書かない（10→十, 100→百, 1000→千）。万以上の単位の前の「一」は書く（10000→一万）。
/// 4 桁のまとまりが 0 ならその単位は書かない（100000000→一億、100010000→一億一万）。
pub fn number_to_kanji(n: u64) -> String {
    if n == 0 {
        return "〇".to_string();
    }

    const DIGITS: [&str; 10] = ["", "一", "二", "三", "四", "五", "六", "七", "八", "九"];
    const SMALL_UNITS: [&str; 4] = ["", "十", "百", "千"];
    const LARGE_UNITS: [&str; 5] = ["", "万", "億", "兆", "京"];

    let mut parts: Vec<String> = Vec::new();
    let mut rem = n;
    let mut group_idx = 0;

    while rem > 0 {
        let chunk = (rem % 10_000) as usize;
        rem /= 10_000;

        if chunk > 0 {
            let mut part = String::new();
            let mut div = 1000;
            for j in (0..4).rev() {
                let d = (chunk / div) % 10;
                div /= 10;
                if d == 0 {
                    continue;
                }
                if !(d == 1 && j > 0) {
                    part.push_str(DIGITS[d]);
                }
                part.push_str(SMALL_UNITS[j]);
            }
            if let Some(&unit) = LARGE_UNITS.get(group_idx) {
                part.push_str(unit);
            }
            parts.push(part);
        }

        group_idx += 1;
    }

    parts.reverse();
    parts.concat()
}

/// Mozc's "arabic and kanji" number style: 万/億/兆 stay as kanji, each 4-digit group
/// becomes Arabic digits, zero groups are dropped. Numbers below 10000 return the
/// plain digits. 100000 -> "10万", 123456789 -> "1億2345万6789", 100000000 -> "1億",
/// 120005 -> "12万5", 10000 -> "1万", 0 -> "0", 9999 -> "9999".
pub fn number_to_mixed(n: u64) -> String {
    if n < 10_000 {
        return n.to_string();
    }

    const UNITS: [&str; 5] = ["", "万", "億", "兆", "京"];

    let mut parts: Vec<String> = Vec::new();
    let mut rem = n;
    let mut group_idx = 0;

    while rem > 0 {
        let chunk = rem % 10_000;
        rem /= 10_000;
        if chunk > 0 {
            let unit = UNITS.get(group_idx).copied().unwrap_or("");
            parts.push(format!("{chunk}{unit}"));
        }
        group_idx += 1;
    }

    parts.reverse();
    parts.concat()
}

/// ASCII 数字を 1 桁ずつ 〇一二三四五六七八九 に。数字以外はそのまま。"2026" → "二〇二六"
pub fn digits_to_kanji(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '0' => '〇',
            '1' => '一',
            '2' => '二',
            '3' => '三',
            '4' => '四',
            '5' => '五',
            '6' => '六',
            '7' => '七',
            '8' => '八',
            '9' => '九',
            _ => c,
        })
        .collect()
}

/// ASCII 数字だけからなる文字列に 3 桁ごとのカンマを入れる。数字以外を含む・空なら None。"1234567" → Some("1,234,567")、"999" → Some("999")
pub fn with_commas(s: &str) -> Option<String> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }

    let len = s.len();
    let mut out = String::with_capacity(len + (len - 1) / 3);
    for (idx, ch) in s.chars().enumerate() {
        if idx > 0 && (len - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    Some(out)
}

/// 漢数字の文字列を数値にする。解析できなければ None。
pub fn parse_kanji_number(s: &str) -> Option<u64> {
    fn kanji_digit(ch: char) -> Option<u64> {
        match ch {
            '〇' | '零' => Some(0),
            '一' => Some(1),
            '二' => Some(2),
            '三' => Some(3),
            '四' => Some(4),
            '五' => Some(5),
            '六' => Some(6),
            '七' => Some(7),
            '八' => Some(8),
            '九' => Some(9),
            _ => None,
        }
    }

    fn small_unit(ch: char) -> Option<u64> {
        match ch {
            '十' => Some(10),
            '百' => Some(100),
            '千' => Some(1000),
            _ => None,
        }
    }

    fn large_unit(ch: char) -> Option<u64> {
        match ch {
            '万' => Some(10_000),
            '億' => Some(100_000_000),
            '兆' => Some(1_000_000_000_000),
            _ => None,
        }
    }

    if s.is_empty() {
        return None;
    }

    let mut has_unit = false;
    for ch in s.chars() {
        if kanji_digit(ch).is_some() {
            continue;
        }
        if small_unit(ch).is_some() || large_unit(ch).is_some() {
            has_unit = true;
            continue;
        }
        return None;
    }

    if !has_unit {
        let mut val: u64 = 0;
        for ch in s.chars() {
            let d = kanji_digit(ch)?;
            val = val.checked_mul(10)?.checked_add(d)?;
        }
        return Some(val);
    }

    let mut total: u64 = 0;
    let mut section: u64 = 0;
    let mut current: Option<u64> = None;

    for ch in s.chars() {
        if let Some(d) = kanji_digit(ch) {
            if current.is_some() {
                return None;
            }
            current = Some(d);
        } else if let Some(u) = small_unit(ch) {
            let term = current.unwrap_or(1).checked_mul(u)?;
            section = section.checked_add(term)?;
            current = None;
        } else {
            let big = large_unit(ch)?;
            let mut n = section.checked_add(current.unwrap_or(0))?;
            if n == 0 {
                n = 1;
            }
            let term = n.checked_mul(big)?;
            total = total.checked_add(term)?;
            section = 0;
            current = None;
        }
    }

    total
        .checked_add(section)?
        .checked_add(current.unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hiragana_katakana_roundtrip() {
        assert_eq!(
            hiragana_to_katakana("きょうはいいてんきです"),
            "キョウハイイテンキデス"
        );
        assert_eq!(hiragana_to_katakana("abc漢字"), "abc漢字");
        assert_eq!(katakana_to_hiragana("キョウ"), "きょう");
    }

    #[test]
    fn halfwidth_katakana_cases() {
        assert_eq!(to_halfwidth_katakana("がっこう"), "ｶﾞｯｺｳ");
        assert_eq!(to_halfwidth_katakana("パーティー"), "ﾊﾟｰﾃｨｰ");
        assert_eq!(to_halfwidth_katakana("ヴ"), "ｳﾞ");
    }

    #[test]
    fn fullwidth_halfwidth_ascii_cases() {
        assert_eq!(to_fullwidth_ascii("abc 123!"), "ａｂｃ　１２３！");
        assert_eq!(to_halfwidth_ascii("ａｂｃ　１２３！"), "abc 123!");
    }

    #[test]
    fn char_predicates() {
        assert!(is_kanji('漢'));
        assert!(!is_kanji('か'));
        assert!(is_kanji('々'));
        assert!(!is_hiragana('ー'));
        assert!(is_all_hiragana("きょー"));
        assert!(!is_all_hiragana(""));
        assert!(!is_all_hiragana("カ"));
    }

    #[test]
    fn number_to_kanji_cases() {
        assert_eq!(number_to_kanji(0), "〇");
        assert_eq!(number_to_kanji(5), "五");
        assert_eq!(number_to_kanji(10), "十");
        assert_eq!(number_to_kanji(11), "十一");
        assert_eq!(number_to_kanji(20), "二十");
        assert_eq!(number_to_kanji(105), "百五");
        assert_eq!(number_to_kanji(123), "百二十三");
        assert_eq!(number_to_kanji(1000), "千");
        assert_eq!(number_to_kanji(2026), "二千二十六");
        assert_eq!(number_to_kanji(10_000), "一万");
        assert_eq!(number_to_kanji(12_345), "一万二千三百四十五");
        assert_eq!(number_to_kanji(100_000_000), "一億");
        assert_eq!(number_to_kanji(100_010_000), "一億一万");
    }

    #[test]
    fn number_to_mixed_cases() {
        assert_eq!(number_to_mixed(0), "0");
        assert_eq!(number_to_mixed(9999), "9999");
        assert_eq!(number_to_mixed(10_000), "1万");
        assert_eq!(number_to_mixed(100_000), "10万");
        assert_eq!(number_to_mixed(120_005), "12万5");
        assert_eq!(number_to_mixed(100_000_000), "1億");
        assert_eq!(number_to_mixed(123_456_789), "1億2345万6789");
        assert_eq!(number_to_mixed(1_000_000_000_000), "1兆");
        assert_eq!(number_to_mixed(10_000_000_000_000_000), "1京");
    }

    #[test]
    fn digits_and_commas_cases() {
        assert_eq!(digits_to_kanji("2026"), "二〇二六");
        assert_eq!(with_commas("1234567"), Some("1,234,567".to_string()));
        assert_eq!(with_commas("999"), Some("999".to_string()));
        assert_eq!(with_commas("1000"), Some("1,000".to_string()));
        assert_eq!(with_commas("12a"), None);
        assert_eq!(with_commas(""), None);
    }

    #[test]
    fn parse_kanji_number_positional() {
        assert_eq!(parse_kanji_number("一"), Some(1));
        assert_eq!(parse_kanji_number("十"), Some(10));
        assert_eq!(parse_kanji_number("十五"), Some(15));
        assert_eq!(parse_kanji_number("二十"), Some(20));
        assert_eq!(parse_kanji_number("百"), Some(100));
        assert_eq!(parse_kanji_number("三千"), Some(3000));
        assert_eq!(parse_kanji_number("千五"), Some(1005));
        assert_eq!(parse_kanji_number("二千二十六"), Some(2026));
        assert_eq!(parse_kanji_number("一万"), Some(10_000));
        assert_eq!(parse_kanji_number("万"), Some(10_000));
        assert_eq!(parse_kanji_number("十万"), Some(100_000));
        assert_eq!(parse_kanji_number("一億二千万"), Some(120_000_000));
        assert_eq!(
            parse_kanji_number("三百四十五万六千七百八十九"),
            Some(3_456_789)
        );
        assert_eq!(parse_kanji_number("零"), Some(0));
    }

    #[test]
    fn parse_kanji_number_digits() {
        assert_eq!(parse_kanji_number("二〇二六"), Some(2026));
        assert_eq!(parse_kanji_number("〇"), Some(0));
        assert_eq!(parse_kanji_number("一〇"), Some(10));
        assert_eq!(parse_kanji_number("九九九"), Some(999));
    }

    #[test]
    fn parse_kanji_number_invalid() {
        assert_eq!(parse_kanji_number(""), None);
        assert_eq!(parse_kanji_number("一緒"), None);
        assert_eq!(parse_kanji_number("二三百"), None);
        assert_eq!(parse_kanji_number("abc"), None);
        assert_eq!(
            parse_kanji_number("九九九九九九九九九九九九九九九九九九九九九"),
            None
        );
    }
}
