//! Romaji-to-hiragana incremental composer.

const TABLE: &[(&str, &str)] = &[
    ("a", "あ"), ("i", "い"), ("u", "う"), ("e", "え"), ("o", "お"),
    ("ka", "か"), ("ki", "き"), ("ku", "く"), ("ke", "け"), ("ko", "こ"),
    ("ga", "が"), ("gi", "ぎ"), ("gu", "ぐ"), ("ge", "げ"), ("go", "ご"),
    ("sa", "さ"), ("si", "し"), ("shi", "し"), ("su", "す"), ("se", "せ"), ("so", "そ"),
    ("za", "ざ"), ("zi", "じ"), ("ji", "じ"), ("zu", "ず"), ("ze", "ぜ"), ("zo", "ぞ"),
    ("ta", "た"), ("ti", "ち"), ("chi", "ち"), ("tu", "つ"), ("tsu", "つ"), ("te", "て"), ("to", "と"),
    ("da", "だ"), ("di", "ぢ"), ("du", "づ"), ("de", "で"), ("do", "ど"),
    ("na", "な"), ("ni", "に"), ("nu", "ぬ"), ("ne", "ね"), ("no", "の"),
    ("ha", "は"), ("hi", "ひ"), ("hu", "ふ"), ("fu", "ふ"), ("he", "へ"), ("ho", "ほ"),
    ("ba", "ば"), ("bi", "び"), ("bu", "ぶ"), ("be", "べ"), ("bo", "ぼ"),
    ("pa", "ぱ"), ("pi", "ぴ"), ("pu", "ぷ"), ("pe", "ぺ"), ("po", "ぽ"),
    ("ma", "ま"), ("mi", "み"), ("mu", "む"), ("me", "め"), ("mo", "も"),
    ("ya", "や"), ("yu", "ゆ"), ("ye", "いぇ"), ("yo", "よ"),
    ("ra", "ら"), ("ri", "り"), ("ru", "る"), ("re", "れ"), ("ro", "ろ"),
    ("la", "ぁ"), ("li", "ぃ"), ("lu", "ぅ"), ("le", "ぇ"), ("lo", "ぉ"),
    ("xa", "ぁ"), ("xi", "ぃ"), ("xu", "ぅ"), ("xe", "ぇ"), ("xo", "ぉ"),
    ("wa", "わ"), ("wi", "うぃ"), ("we", "うぇ"), ("wo", "を"),
    ("nn", "ん"), ("n'", "ん"), ("xn", "ん"),
    ("va", "ゔぁ"), ("vi", "ゔぃ"), ("vu", "ゔ"), ("ve", "ゔぇ"), ("vo", "ゔぉ"),
    ("kya", "きゃ"), ("kyi", "きぃ"), ("kyu", "きゅ"), ("kye", "きぇ"), ("kyo", "きょ"),
    ("gya", "ぎゃ"), ("gyi", "ぎぃ"), ("gyu", "ぎゅ"), ("gye", "ぎぇ"), ("gyo", "ぎょ"),
    ("sya", "しゃ"), ("syu", "しゅ"), ("sye", "しぇ"), ("syo", "しょ"),
    ("sha", "しゃ"), ("shu", "しゅ"), ("she", "しぇ"), ("sho", "しょ"),
    ("zya", "じゃ"), ("zyu", "じゅ"), ("zye", "じぇ"), ("zyo", "じょ"),
    ("ja", "じゃ"), ("ju", "じゅ"), ("je", "じぇ"), ("jo", "じょ"),
    ("jya", "じゃ"), ("jyu", "じゅ"), ("jye", "じぇ"), ("jyo", "じょ"),
    ("tya", "ちゃ"), ("tyu", "ちゅ"), ("tye", "ちぇ"), ("tyo", "ちょ"),
    ("cha", "ちゃ"), ("chu", "ちゅ"), ("che", "ちぇ"), ("cho", "ちょ"),
    ("cya", "ちゃ"), ("cyu", "ちゅ"), ("cye", "ちぇ"), ("cyo", "ちょ"),
    ("dya", "ぢゃ"), ("dyu", "ぢゅ"), ("dye", "ぢぇ"), ("dyo", "ぢょ"),
    ("tsa", "つぁ"), ("tsi", "つぃ"), ("tse", "つぇ"), ("tso", "つぉ"),
    ("tha", "てゃ"), ("thi", "てぃ"), ("thu", "てゅ"), ("the", "てぇ"), ("tho", "てょ"),
    ("dha", "でゃ"), ("dhi", "でぃ"), ("dhu", "でゅ"), ("dhe", "でぇ"), ("dho", "でょ"),
    ("twu", "とぅ"), ("dwu", "どぅ"),
    ("nya", "にゃ"), ("nyi", "にぃ"), ("nyu", "にゅ"), ("nye", "にぇ"), ("nyo", "にょ"),
    ("hya", "ひゃ"), ("hyi", "ひぃ"), ("hyu", "ひゅ"), ("hye", "ひぇ"), ("hyo", "ひょ"),
    ("fa", "ふぁ"), ("fi", "ふぃ"), ("fe", "ふぇ"), ("fo", "ふぉ"), ("fyu", "ふゅ"),
    ("bya", "びゃ"), ("byi", "びぃ"), ("byu", "びゅ"), ("bye", "びぇ"), ("byo", "びょ"),
    ("pya", "ぴゃ"), ("pyi", "ぴぃ"), ("pyu", "ぴゅ"), ("pye", "ぴぇ"), ("pyo", "ぴょ"),
    ("mya", "みゃ"), ("myi", "みぃ"), ("myu", "みゅ"), ("mye", "みぇ"), ("myo", "みょ"),
    ("rya", "りゃ"), ("ryi", "りぃ"), ("ryu", "りゅ"), ("rye", "りぇ"), ("ryo", "りょ"),
    ("lya", "ゃ"), ("lyu", "ゅ"), ("lyo", "ょ"), ("xya", "ゃ"), ("xyu", "ゅ"), ("xyo", "ょ"),
    ("ltu", "っ"), ("xtu", "っ"), ("ltsu", "っ"), ("xtsu", "っ"),
    ("lwa", "ゎ"), ("xwa", "ゎ"), ("lka", "ヵ"), ("xka", "ヵ"), ("lke", "ヶ"), ("xke", "ヶ"),
    ("-", "ー"), (",", "、"), (".", "。"), ("[", "「"), ("]", "」"),
    ("/", "・"), ("~", "〜"), ("?", "？"), ("!", "！"),
    ("z/", "・"), ("z.", "…"), ("z,", "‥"), ("zh", "←"), ("zj", "↓"), ("zk", "↑"), ("zl", "→"),
];

fn is_consonant(c: char) -> bool {
    matches!(
        c,
        'b' | 'c'
            | 'd'
            | 'f'
            | 'g'
            | 'h'
            | 'j'
            | 'k'
            | 'l'
            | 'm'
            | 'p'
            | 'q'
            | 'r'
            | 's'
            | 't'
            | 'v'
            | 'w'
            | 'x'
            | 'y'
            | 'z'
    )
}

fn flush_str(pending: &str) -> &str {
    if pending == "n" {
        "ん"
    } else if let Some(&(_, kana)) = TABLE.iter().find(|&&(k, _)| k == pending) {
        kana
    } else {
        pending
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Composer {
    committed: String, // 変換済みのかな
    pending: String,   // まだかなにならないローマ字（小文字 ASCII）
}

impl Composer {
    pub fn new() -> Self {
        Self::default()
    }

    /// 1 文字入力する。
    pub fn push(&mut self, c: char) {
        if !c.is_ascii() || c.is_ascii_digit() {
            self.committed.push_str(flush_str(&self.pending));
            self.pending.clear();
            self.committed.push(c);
            return;
        }

        self.pending.push(c.to_ascii_lowercase());

        loop {
            if self.pending.is_empty() {
                break;
            }
            let exact = TABLE
                .iter()
                .find(|&&(k, _)| k == self.pending)
                .map(|&(_, v)| v);
            let longer = TABLE
                .iter()
                .any(|&(k, _)| k.len() > self.pending.len() && k.starts_with(&self.pending));

            if let Some(kana) = exact
                && !longer
            {
                self.committed.push_str(kana);
                self.pending.clear();
                break;
            }
            if longer {
                break;
            }

            let mut chars = self.pending.chars();
            let Some(first) = chars.next() else {
                break;
            };
            let Some(second) = chars.next() else {
                self.committed.push(first);
                self.pending.clear();
                continue;
            };

            if first == 'n' && second != 'y' {
                self.committed.push('ん');
                self.pending.remove(0);
                continue;
            }
            if first == second && is_consonant(first) {
                self.committed.push('っ');
                self.pending.remove(0);
                continue;
            }
            if first == 't' && second == 'c' {
                self.committed.push('っ');
                self.pending.remove(0);
                continue;
            }

            self.committed.push(first);
            self.pending.remove(0);
        }
    }

    /// 文字列を順に push する。
    pub fn push_str(&mut self, s: &str) {
        for c in s.chars() {
            self.push(c);
        }
    }

    /// 1 文字消す: pending が空でなければ pending の末尾を、空なら committed の末尾の 1 文字を消す。
    pub fn backspace(&mut self) {
        if !self.pending.is_empty() {
            self.pending.pop();
        } else {
            self.committed.pop();
        }
    }

    /// 表示用: committed + pending をそのまま連結した文字列。
    pub fn preedit(&self) -> String {
        let mut out = self.committed.clone();
        out.push_str(&self.pending);
        out
    }

    /// pending を確定させて（下の flush 規則）committed 全体を返し、内部を空にする。
    pub fn finish(&mut self) -> String {
        self.committed.push_str(flush_str(&self.pending));
        self.pending.clear();
        std::mem::take(&mut self.committed)
    }

    /// pending を確定させた場合の結果を返す（内部は変えない）。
    pub fn peek_finished(&self) -> String {
        let mut out = self.committed.clone();
        out.push_str(flush_str(&self.pending));
        out
    }

    pub fn clear(&mut self) {
        self.committed.clear();
        self.pending.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.committed.is_empty() && self.pending.is_empty()
    }
}

/// Composer で文字列全体を変換して finish した結果。
pub fn romaji_to_hiragana(input: &str) -> String {
    let mut composer = Composer::new();
    composer.push_str(input);
    composer.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn romaji_to_hiragana_cases() {
        assert_eq!(
            romaji_to_hiragana("kyouhaiitenkidesu"),
            "きょうはいいてんきです"
        );
        assert_eq!(romaji_to_hiragana("konnnichiha"), "こんにちは");
        assert_eq!(romaji_to_hiragana("kanji"), "かんじ");
        assert_eq!(romaji_to_hiragana("shinbun"), "しんぶん");
        assert_eq!(romaji_to_hiragana("gakkou"), "がっこう");
        assert_eq!(romaji_to_hiragana("matcha"), "まっちゃ");
        assert_eq!(romaji_to_hiragana("nyuuryoku"), "にゅうりょく");
        assert_eq!(romaji_to_hiragana("henkan"), "へんかん");
        assert_eq!(romaji_to_hiragana("n'a"), "んあ");
        assert_eq!(romaji_to_hiragana("tokyo-"), "ときょー");
        assert_eq!(romaji_to_hiragana("123en"), "123えん");
        assert_eq!(romaji_to_hiragana("qa"), "qあ");
        assert_eq!(romaji_to_hiragana("ky"), "ky");
        assert_eq!(romaji_to_hiragana("KYOU"), "きょう");
    }

    #[test]
    fn composer_preedit_and_backspace() {
        let mut c = Composer::new();
        c.push_str("kyo");
        assert_eq!(c.preedit(), "きょ");
        c.push('u');
        assert_eq!(c.preedit(), "きょう");
        c.push('k');
        assert_eq!(c.preedit(), "きょうk");
        c.backspace();
        assert_eq!(c.preedit(), "きょう");
        c.backspace();
        assert_eq!(c.preedit(), "きょ");
    }

    #[test]
    fn composer_peek_does_not_change() {
        let mut c = Composer::new();
        c.push_str("shin");
        assert_eq!(c.peek_finished(), "しん");
        assert_eq!(c.preedit(), "しn");
        assert_eq!(c.finish(), "しん");
        assert!(c.is_empty());
    }
}
