//! Kana, width, and Japanese numeral conversions.

/// ひらがな（U+3041..=U+3096）を +0x60 してカタカナに。ゝ(U+309D)→ヽ(U+30FD)、ゞ(U+309E)→ヾ(U+30FE)。他はそのまま。
pub fn hiragana_to_katakana(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{3041}'..='\u{3096}' => char::from_u32(c as u32 + 0x60).unwrap_or(c),
            '\u{309D}' => '\u{30FD}',
            '\u{309E}' => '\u{30FE}',
            _ => c,
        })
        .collect()
}

/// カタカナ（U+30A1..=U+30F6）を -0x60 してひらがなに。ヽ→ゝ、ヾ→ゞ。他はそのまま。
pub fn katakana_to_hiragana(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{30A1}'..='\u{30F6}' => char::from_u32(c as u32 - 0x60).unwrap_or(c),
            '\u{30FD}' => '\u{309D}',
            '\u{30FE}' => '\u{309E}',
            _ => c,
        })
        .collect()
}

fn katakana_char_to_halfwidth(c: char) -> Option<&'static str> {
    let hw = match c {
        'ア' => "ｱ",
        'イ' => "ｲ",
        'ウ' => "ｳ",
        'エ' => "ｴ",
        'オ' => "ｵ",
        'ァ' => "ｧ",
        'ィ' => "ｨ",
        'ゥ' => "ｩ",
        'ェ' => "ｪ",
        'ォ' => "ｫ",
        'カ' => "ｶ",
        'キ' => "ｷ",
        'ク' => "ｸ",
        'ケ' => "ｹ",
        'コ' => "ｺ",
        'サ' => "ｻ",
        'シ' => "ｼ",
        'ス' => "ｽ",
        'セ' => "ｾ",
        'ソ' => "ｿ",
        'タ' => "ﾀ",
        'チ' => "ﾁ",
        'ツ' => "ﾂ",
        'テ' => "ﾃ",
        'ト' => "ﾄ",
        'ッ' => "ｯ",
        'ナ' => "ﾅ",
        'ニ' => "ﾆ",
        'ヌ' => "ﾇ",
        'ネ' => "ﾈ",
        'ノ' => "ﾉ",
        'ハ' => "ﾊ",
        'ヒ' => "ﾋ",
        'フ' => "ﾌ",
        'ヘ' => "ﾍ",
        'ホ' => "ﾎ",
        'マ' => "ﾏ",
        'ミ' => "ﾐ",
        'ム' => "ﾑ",
        'メ' => "ﾒ",
        'モ' => "ﾓ",
        'ヤ' => "ﾔ",
        'ユ' => "ﾕ",
        'ヨ' => "ﾖ",
        'ャ' => "ｬ",
        'ュ' => "ｭ",
        'ョ' => "ｮ",
        'ラ' => "ﾗ",
        'リ' => "ﾘ",
        'ル' => "ﾙ",
        'レ' => "ﾚ",
        'ロ' => "ﾛ",
        'ワ' => "ﾜ",
        'ヲ' => "ｦ",
        'ン' => "ﾝ",
        'ー' => "ｰ",
        '。' => "｡",
        '、' => "､",
        '「' => "｢",
        '」' => "｣",
        '・' => "･",
        'ガ' => "ｶﾞ",
        'ギ' => "ｷﾞ",
        'グ' => "ｸﾞ",
        'ゲ' => "ｹﾞ",
        'ゴ' => "ｺﾞ",
        'ザ' => "ｻﾞ",
        'ジ' => "ｼﾞ",
        'ズ' => "ｽﾞ",
        'ゼ' => "ｾﾞ",
        'ゾ' => "ｿﾞ",
        'ダ' => "ﾀﾞ",
        'ヂ' => "ﾁﾞ",
        'ヅ' => "ﾂﾞ",
        'デ' => "ﾃﾞ",
        'ド' => "ﾄﾞ",
        'バ' => "ﾊﾞ",
        'ビ' => "ﾋﾞ",
        'ブ' => "ﾌﾞ",
        'ベ' => "ﾍﾞ",
        'ボ' => "ﾎﾞ",
        'ヴ' => "ｳﾞ",
        'パ' => "ﾊﾟ",
        'ピ' => "ﾋﾟ",
        'プ' => "ﾌﾟ",
        'ペ' => "ﾍﾟ",
        'ポ' => "ﾎﾟ",
        _ => return None,
    };
    Some(hw)
}

/// ひらがな・カタカナを半角カタカナに。先に hiragana_to_katakana してから、表で 1 文字ずつ置き換える。表に無い文字はそのまま。
pub fn to_halfwidth_katakana(s: &str) -> String {
    let katakana = hiragana_to_katakana(s);
    let mut out = String::with_capacity(katakana.len());
    for c in katakana.chars() {
        if let Some(hw) = katakana_char_to_halfwidth(c) {
            out.push_str(hw);
        } else {
            out.push(c);
        }
    }
    out
}

/// ASCII の '!'..='~' を +0xFEE0 した全角に、' ' を U+3000 に。他はそのまま。
pub fn to_fullwidth_ascii(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '!'..='~' => char::from_u32(c as u32 + 0xFEE0).unwrap_or(c),
            ' ' => '\u{3000}',
            _ => c,
        })
        .collect()
}

/// to_fullwidth_ascii の逆（U+FF01..=U+FF5E → -0xFEE0、U+3000 → ' '）。
pub fn to_halfwidth_ascii(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            '\u{3000}' => ' ',
            _ => c,
        })
        .collect()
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
    fn digits_and_commas_cases() {
        assert_eq!(digits_to_kanji("2026"), "二〇二六");
        assert_eq!(with_commas("1234567"), Some("1,234,567".to_string()));
        assert_eq!(with_commas("999"), Some("999".to_string()));
        assert_eq!(with_commas("1000"), Some("1,000".to_string()));
        assert_eq!(with_commas("12a"), None);
        assert_eq!(with_commas(""), None);
    }
}
