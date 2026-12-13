//! Romaji-to-hiragana incremental composer.

use std::sync::OnceLock;

use crate::settings::RomajiConfig;

const TABLE: &[(&str, &str)] = &[
    ("a", "あ"),
    ("i", "い"),
    ("u", "う"),
    ("e", "え"),
    ("o", "お"),
    ("ka", "か"),
    ("ki", "き"),
    ("ku", "く"),
    ("ke", "け"),
    ("ko", "こ"),
    ("ga", "が"),
    ("gi", "ぎ"),
    ("gu", "ぐ"),
    ("ge", "げ"),
    ("go", "ご"),
    ("sa", "さ"),
    ("si", "し"),
    ("shi", "し"),
    ("su", "す"),
    ("se", "せ"),
    ("so", "そ"),
    ("za", "ざ"),
    ("zi", "じ"),
    ("ji", "じ"),
    ("zu", "ず"),
    ("ze", "ぜ"),
    ("zo", "ぞ"),
    ("ta", "た"),
    ("ti", "ち"),
    ("chi", "ち"),
    ("tu", "つ"),
    ("tsu", "つ"),
    ("te", "て"),
    ("to", "と"),
    ("da", "だ"),
    ("di", "ぢ"),
    ("du", "づ"),
    ("de", "で"),
    ("do", "ど"),
    ("na", "な"),
    ("ni", "に"),
    ("nu", "ぬ"),
    ("ne", "ね"),
    ("no", "の"),
    ("ha", "は"),
    ("hi", "ひ"),
    ("hu", "ふ"),
    ("fu", "ふ"),
    ("he", "へ"),
    ("ho", "ほ"),
    ("ba", "ば"),
    ("bi", "び"),
    ("bu", "ぶ"),
    ("be", "べ"),
    ("bo", "ぼ"),
    ("pa", "ぱ"),
    ("pi", "ぴ"),
    ("pu", "ぷ"),
    ("pe", "ぺ"),
    ("po", "ぽ"),
    ("ma", "ま"),
    ("mi", "み"),
    ("mu", "む"),
    ("me", "め"),
    ("mo", "も"),
    ("ya", "や"),
    ("yu", "ゆ"),
    ("ye", "いぇ"),
    ("yo", "よ"),
    ("ra", "ら"),
    ("ri", "り"),
    ("ru", "る"),
    ("re", "れ"),
    ("ro", "ろ"),
    ("la", "ぁ"),
    ("li", "ぃ"),
    ("lu", "ぅ"),
    ("le", "ぇ"),
    ("lo", "ぉ"),
    ("xa", "ぁ"),
    ("xi", "ぃ"),
    ("xu", "ぅ"),
    ("xe", "ぇ"),
    ("xo", "ぉ"),
    ("wa", "わ"),
    ("wi", "うぃ"),
    ("we", "うぇ"),
    ("wo", "を"),
    ("nn", "ん"),
    ("n'", "ん"),
    ("xn", "ん"),
    ("va", "ゔぁ"),
    ("vi", "ゔぃ"),
    ("vu", "ゔ"),
    ("ve", "ゔぇ"),
    ("vo", "ゔぉ"),
    ("kya", "きゃ"),
    ("kyi", "きぃ"),
    ("kyu", "きゅ"),
    ("kye", "きぇ"),
    ("kyo", "きょ"),
    ("gya", "ぎゃ"),
    ("gyi", "ぎぃ"),
    ("gyu", "ぎゅ"),
    ("gye", "ぎぇ"),
    ("gyo", "ぎょ"),
    ("sya", "しゃ"),
    ("syu", "しゅ"),
    ("sye", "しぇ"),
    ("syo", "しょ"),
    ("sha", "しゃ"),
    ("shu", "しゅ"),
    ("she", "しぇ"),
    ("sho", "しょ"),
    ("zya", "じゃ"),
    ("zyu", "じゅ"),
    ("zye", "じぇ"),
    ("zyo", "じょ"),
    ("ja", "じゃ"),
    ("ju", "じゅ"),
    ("je", "じぇ"),
    ("jo", "じょ"),
    ("jya", "じゃ"),
    ("jyu", "じゅ"),
    ("jye", "じぇ"),
    ("jyo", "じょ"),
    ("tya", "ちゃ"),
    ("tyu", "ちゅ"),
    ("tye", "ちぇ"),
    ("tyo", "ちょ"),
    ("cha", "ちゃ"),
    ("chu", "ちゅ"),
    ("che", "ちぇ"),
    ("cho", "ちょ"),
    ("cya", "ちゃ"),
    ("cyu", "ちゅ"),
    ("cye", "ちぇ"),
    ("cyo", "ちょ"),
    ("dya", "ぢゃ"),
    ("dyu", "ぢゅ"),
    ("dye", "ぢぇ"),
    ("dyo", "ぢょ"),
    ("tsa", "つぁ"),
    ("tsi", "つぃ"),
    ("tse", "つぇ"),
    ("tso", "つぉ"),
    ("tha", "てゃ"),
    ("thi", "てぃ"),
    ("thu", "てゅ"),
    ("the", "てぇ"),
    ("tho", "てょ"),
    ("dha", "でゃ"),
    ("dhi", "でぃ"),
    ("dhu", "でゅ"),
    ("dhe", "でぇ"),
    ("dho", "でょ"),
    ("twu", "とぅ"),
    ("dwu", "どぅ"),
    ("nya", "にゃ"),
    ("nyi", "にぃ"),
    ("nyu", "にゅ"),
    ("nye", "にぇ"),
    ("nyo", "にょ"),
    ("hya", "ひゃ"),
    ("hyi", "ひぃ"),
    ("hyu", "ひゅ"),
    ("hye", "ひぇ"),
    ("hyo", "ひょ"),
    ("fa", "ふぁ"),
    ("fi", "ふぃ"),
    ("fe", "ふぇ"),
    ("fo", "ふぉ"),
    ("fyu", "ふゅ"),
    ("bya", "びゃ"),
    ("byi", "びぃ"),
    ("byu", "びゅ"),
    ("bye", "びぇ"),
    ("byo", "びょ"),
    ("pya", "ぴゃ"),
    ("pyi", "ぴぃ"),
    ("pyu", "ぴゅ"),
    ("pye", "ぴぇ"),
    ("pyo", "ぴょ"),
    ("mya", "みゃ"),
    ("myi", "みぃ"),
    ("myu", "みゅ"),
    ("mye", "みぇ"),
    ("myo", "みょ"),
    ("rya", "りゃ"),
    ("ryi", "りぃ"),
    ("ryu", "りゅ"),
    ("rye", "りぇ"),
    ("ryo", "りょ"),
    ("lya", "ゃ"),
    ("lyu", "ゅ"),
    ("lyo", "ょ"),
    ("xya", "ゃ"),
    ("xyu", "ゅ"),
    ("xyo", "ょ"),
    ("ltu", "っ"),
    ("xtu", "っ"),
    ("ltsu", "っ"),
    ("xtsu", "っ"),
    ("lwa", "ゎ"),
    ("xwa", "ゎ"),
    ("lka", "ヵ"),
    ("xka", "ヵ"),
    ("lke", "ヶ"),
    ("xke", "ヶ"),
    ("-", "ー"),
    (",", "、"),
    (".", "。"),
    ("[", "「"),
    ("]", "」"),
    ("/", "・"),
    ("~", "〜"),
    ("?", "？"),
    ("!", "！"),
    ("z/", "・"),
    ("z.", "…"),
    ("z,", "‥"),
    ("zh", "←"),
    ("zj", "↓"),
    ("zk", "↑"),
    ("zl", "→"),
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

/// `TABLE` sorted by key, with an index of each ASCII first byte.
struct RomajiIndex {
    entries: Vec<(&'static str, &'static str)>,
    buckets: [(u16, u16); 128],
}

fn romaji_index() -> &'static RomajiIndex {
    static INDEX: OnceLock<RomajiIndex> = OnceLock::new();
    INDEX.get_or_init(|| {
        let mut entries: Vec<(&'static str, &'static str)> = TABLE.to_vec();
        entries.sort_unstable_by(|a, b| a.0.cmp(b.0));

        let mut buckets = [(0u16, 0u16); 128];
        let mut i = 0;
        while i < entries.len() {
            let b0 = entries[i].0.as_bytes()[0] as usize;
            let start = i;
            while i < entries.len() && entries[i].0.as_bytes()[0] as usize == b0 {
                i += 1;
            }
            if b0 < 128 {
                buckets[b0] = (start as u16, i as u16);
            }
        }

        RomajiIndex { entries, buckets }
    })
}

/// Returns `(exact_match, has_longer_prefix)` for non-empty ASCII `pending`.
fn lookup_state(pending: &str, config: RomajiConfig) -> (Option<&'static str>, bool) {
    if pending.is_empty() {
        return (None, false);
    }
    match pending {
        "," => return (Some(config.punctuation.comma()), false),
        "." => return (Some(config.punctuation.period()), false),
        "/" => return (Some(config.slash_key.as_str()), false),
        _ => {}
    }
    let b0 = pending.as_bytes()[0];
    if b0 >= 128 {
        return (None, false);
    }

    let index = romaji_index();
    let (start, end) = index.buckets[b0 as usize];
    let mut exact = None;
    let mut longer = false;
    for &(k, v) in &index.entries[start as usize..end as usize] {
        if k == pending {
            exact = Some(v);
        } else if k.len() > pending.len() && k.starts_with(pending) {
            longer = true;
        }
    }
    (exact, longer)
}

fn lookup_table(pending: &str, config: RomajiConfig) -> Option<&'static str> {
    lookup_state(pending, config).0
}

fn flush_str(pending: &str, config: RomajiConfig) -> &str {
    if pending == "n" {
        "ん"
    } else if let Some(kana) = lookup_table(pending, config) {
        kana
    } else {
        pending
    }
}

/// One-kana romaji for the leading kana of a two-kana table entry.
fn single_kana_romaji(c: char) -> &'static str {
    match c {
        'き' => "ki",
        'ぎ' => "gi",
        'し' => "shi",
        'じ' => "ji",
        'ち' => "chi",
        'ぢ' => "di",
        'つ' => "tsu",
        'て' => "te",
        'で' => "de",
        'と' => "to",
        'ど' => "do",
        'に' => "ni",
        'ひ' => "hi",
        'ふ' => "fu",
        'び' => "bi",
        'ぴ' => "pi",
        'み' => "mi",
        'り' => "ri",
        'い' => "i",
        'う' => "u",
        'ゔ' => "vu",
        _ => "",
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Composer {
    committed: String, // 変換済みのかな
    pending: String,   // まだかなにならないローマ字（小文字 ASCII）
    config: RomajiConfig,
    /// `committed` に対応する打鍵列。
    raw_committed: String,
    /// `committed` に追加した各チャンクの `(kana_chars, raw_bytes)`。
    committed_spans: Vec<(u8, u8)>,
}

impl Composer {
    pub fn new() -> Self {
        Self::default()
    }

    /// 指定した設定で Composer を作る。
    pub fn with_config(config: RomajiConfig) -> Self {
        Self {
            config,
            ..Self::default()
        }
    }

    /// 以降の入力に使う設定を差し替える。
    pub fn set_config(&mut self, config: RomajiConfig) {
        self.config = config;
    }

    /// 現在の設定を返す。
    pub fn config(&self) -> RomajiConfig {
        self.config
    }

    /// `committed` と打鍵列の対応を保ったまま 1 チャンク追加する。
    fn push_committed_chunk(&mut self, kana: &str, raw: &str) {
        self.committed.push_str(kana);
        self.raw_committed.push_str(raw);
        self.committed_spans
            .push((kana.chars().count() as u8, raw.len() as u8));
    }

    /// 1 文字入力する。
    pub fn push(&mut self, c: char) {
        if !c.is_ascii() || c.is_ascii_digit() {
            if !self.pending.is_empty() {
                if self.pending == "n" || lookup_table(&self.pending, self.config).is_some() {
                    let kana = flush_str(&self.pending, self.config).to_string();
                    let raw = std::mem::take(&mut self.pending);
                    self.push_committed_chunk(&kana, &raw);
                } else {
                    // 未変換の ASCII 列は 1 文字ずつ戻せるように分割する。
                    let pending = std::mem::take(&mut self.pending);
                    for b in pending.bytes() {
                        let mut buf = [0u8; 4];
                        let raw = (b as char).encode_utf8(&mut buf);
                        self.push_committed_chunk(raw, raw);
                    }
                }
            }
            let mut buf = [0u8; 4];
            let raw = c.encode_utf8(&mut buf);
            self.push_committed_chunk(raw, raw);
            return;
        }

        self.pending.push(c.to_ascii_lowercase());

        loop {
            if self.pending.is_empty() {
                break;
            }
            let (exact, longer) = lookup_state(&self.pending, self.config);

            if let Some(kana) = exact
                && !longer
            {
                let raw = std::mem::take(&mut self.pending);
                self.push_committed_chunk(kana, &raw);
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
                let mut buf = [0u8; 4];
                let raw = first.encode_utf8(&mut buf);
                self.pending.clear();
                self.push_committed_chunk(raw, raw);
                continue;
            };

            if first == 'n' && second != 'y' {
                let mut buf = [0u8; 4];
                let raw = first.encode_utf8(&mut buf);
                self.push_committed_chunk("ん", raw);
                self.pending.remove(0);
                continue;
            }
            if (first == second && is_consonant(first)) || (first == 't' && second == 'c') {
                let mut buf = [0u8; 4];
                let raw = first.encode_utf8(&mut buf);
                self.push_committed_chunk("っ", raw);
                self.pending.remove(0);
                continue;
            }

            let mut buf = [0u8; 4];
            let raw = first.encode_utf8(&mut buf);
            self.push_committed_chunk(raw, raw);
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
            return;
        }
        if self.committed.pop().is_some()
            && let Some((kana_chars, raw_bytes)) = self.committed_spans.pop()
        {
            let new_len = self.raw_committed.len().saturating_sub(raw_bytes as usize);
            self.raw_committed.truncate(new_len);
            if kana_chars > 1
                && let Some(last) = self.committed.chars().last()
            {
                let repl = single_kana_romaji(last);
                self.raw_committed.push_str(repl);
                self.committed_spans
                    .push((kana_chars - 1, repl.len() as u8));
            }
        }
    }

    /// `committed` と `pending` に対応する打鍵列を返す。
    pub fn raw_keys(&self) -> String {
        let mut out = self.raw_committed.clone();
        out.push_str(&self.pending);
        out
    }

    /// 表示用: committed + pending をそのまま連結した文字列。
    pub fn preedit(&self) -> String {
        let mut out = self.committed.clone();
        out.push_str(&self.pending);
        out
    }

    /// pending を確定させて（下の flush 規則）committed 全体を返し、内部を空にする。
    pub fn finish(&mut self) -> String {
        self.committed
            .push_str(flush_str(&self.pending, self.config));
        self.pending.clear();
        self.raw_committed.clear();
        self.committed_spans.clear();
        std::mem::take(&mut self.committed)
    }

    /// pending を確定させた場合の結果を返す（内部は変えない）。
    pub fn peek_finished(&self) -> String {
        let mut out = self.committed.clone();
        out.push_str(flush_str(&self.pending, self.config));
        out
    }

    pub fn clear(&mut self) {
        self.committed.clear();
        self.pending.clear();
        self.raw_committed.clear();
        self.committed_spans.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.committed.is_empty() && self.pending.is_empty()
    }
}

/// Converts `input` to hiragana and appends to `out` (after clearing `out`),
/// matching `Composer::with_config(config)` + `push_str` + `finish` exactly,
/// without tracking raw-key spans or allocating intermediate strings.
pub(crate) fn romaji_to_hiragana_into(input: &str, config: RomajiConfig, out: &mut String) {
    out.clear();
    out.reserve(input.len());

    // `TABLE` の最長キーは 4 バイトなので、8 バイトあれば常に収まる。
    let mut pending = [0u8; 8];
    let mut plen = 0usize;

    for c in input.chars() {
        if !c.is_ascii() || c.is_ascii_digit() {
            if plen > 0 {
                let p = std::str::from_utf8(&pending[..plen]).unwrap();
                out.push_str(flush_str(p, config));
                plen = 0;
            }
            out.push(c);
            continue;
        }

        if plen == pending.len() {
            // 安全弁: 通常は到達しないが、バッファ溢れを避ける。
            out.push(pending[0] as char);
            pending.copy_within(1..plen, 0);
            plen -= 1;
        }
        pending[plen] = (c as u8).to_ascii_lowercase();
        plen += 1;

        while plen > 0 {
            let p = std::str::from_utf8(&pending[..plen]).unwrap();
            let (exact, longer) = lookup_state(p, config);
            if let Some(kana) = exact
                && !longer
            {
                out.push_str(kana);
                plen = 0;
                break;
            }
            if longer {
                break;
            }
            if plen == 1 {
                out.push(pending[0] as char);
                plen = 0;
                continue;
            }

            let (first, second) = (pending[0], pending[1]);
            if first == b'n' && second != b'y' {
                out.push('ん');
            } else if (first == second && is_consonant(first as char))
                || (first == b't' && second == b'c')
            {
                out.push('っ');
            } else {
                out.push(first as char);
            }
            pending.copy_within(1..plen, 0);
            plen -= 1;
        }
    }

    if plen > 0 {
        let p = std::str::from_utf8(&pending[..plen]).unwrap();
        out.push_str(flush_str(p, config));
    }
}

/// Composer で文字列全体を変換して finish した結果。
pub fn romaji_to_hiragana(input: &str) -> String {
    let mut out = String::new();
    romaji_to_hiragana_into(input, RomajiConfig::default(), &mut out);
    out
}

/// 指定した設定で文字列全体を変換して finish した結果。
pub fn romaji_to_hiragana_with_config(input: &str, config: RomajiConfig) -> String {
    let mut out = String::new();
    romaji_to_hiragana_into(input, config, &mut out);
    out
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

    fn raw_keys_after(input: &str) -> String {
        let mut composer = Composer::new();
        composer.push_str(input);
        composer.raw_keys()
    }

    #[test]
    fn raw_keys_track_normal_words() {
        for input in ["kyou", "gakkou", "matcha", "kanji", "konnnichiha"] {
            assert_eq!(raw_keys_after(input), input, "input: {input}");
        }
    }

    #[test]
    fn raw_keys_track_typo_examples() {
        for input in ["kpnnichiha", "arigaotu", "benkyuou", "ohayu"] {
            assert_eq!(raw_keys_after(input), input, "input: {input}");
        }
    }

    #[test]
    fn raw_keys_drop_pending_on_backspace() {
        let mut composer = Composer::new();
        composer.push_str("ky");
        assert_eq!(composer.raw_keys(), "ky");
        composer.backspace();
        assert_eq!(composer.raw_keys(), "k");
        assert_eq!(composer.preedit(), "k");

        composer.push('a');
        assert_eq!(composer.raw_keys(), "ka");
        assert_eq!(composer.preedit(), "か");
    }

    #[test]
    fn raw_keys_drop_committed_on_backspace() {
        let mut composer = Composer::new();
        composer.push_str("ka");
        assert_eq!(composer.raw_keys(), "ka");

        composer.backspace();
        assert_eq!(composer.raw_keys(), "");
        assert_eq!(composer.preedit(), "");
    }

    #[test]
    fn raw_keys_split_two_kana_yoon_on_backspace() {
        let mut composer = Composer::new();
        composer.push_str("kyou");
        assert_eq!(composer.raw_keys(), "kyou");

        composer.backspace();
        assert_eq!(composer.preedit(), "きょ");
        assert_eq!(composer.raw_keys(), "kyo");

        composer.backspace();
        assert_eq!(composer.preedit(), "き");
        assert_eq!(composer.raw_keys(), "ki");

        composer.push('a');
        assert_eq!(composer.preedit(), "きあ");
        assert_eq!(composer.raw_keys(), "kia");
    }

    #[test]
    fn raw_keys_include_digits_and_non_ascii() {
        assert_eq!(raw_keys_after("123en"), "123en");
        assert_eq!(raw_keys_after("ky1"), "ky1");
        assert_eq!(raw_keys_after("kaあ"), "kaあ");

        let mut composer = Composer::new();
        composer.push_str("123en");
        assert_eq!(composer.peek_finished(), "123えん");
        assert_eq!(composer.raw_keys(), "123en");
    }

    #[test]
    fn raw_keys_lowercase_ascii_uppercase_input() {
        assert_eq!(raw_keys_after("KYOU"), "kyou");
        assert_eq!(raw_keys_after("KaNji"), "kanji");
    }

    #[test]
    fn raw_keys_are_empty_after_clear_and_finish() {
        let mut composer = Composer::new();
        composer.push_str("kyou");
        assert_eq!(composer.finish(), "きょう");
        assert_eq!(composer.raw_keys(), "");
        assert!(composer.is_empty());

        let mut composer = Composer::new();
        composer.push_str("shin");
        assert_eq!(composer.raw_keys(), "shin");
        composer.clear();
        assert_eq!(composer.raw_keys(), "");
        assert_eq!(composer.preedit(), "");
    }

    use crate::settings::{Punctuation, SlashKey};

    fn config(punctuation: Punctuation, slash_key: SlashKey) -> RomajiConfig {
        RomajiConfig {
            punctuation,
            slash_key,
        }
    }

    #[test]
    fn punctuation_configuration_applies_to_comma_and_period() {
        let cases = [
            (Punctuation::ToutenKuten, "、。"),
            (Punctuation::CommaPeriod, "，．"),
            (Punctuation::ToutenPeriod, "、．"),
            (Punctuation::CommaKuten, "，。"),
        ];
        for (punctuation, expected) in cases {
            assert_eq!(
                romaji_to_hiragana_with_config(",.", config(punctuation, SlashKey::Nakaguro)),
                expected,
                "punctuation: {punctuation:?}"
            );
        }
    }

    #[test]
    fn slash_key_configuration_applies_to_slash() {
        let cases = [(SlashKey::Nakaguro, "・"), (SlashKey::Slash, "／")];
        for (slash_key, expected) in cases {
            assert_eq!(
                romaji_to_hiragana_with_config("/", config(Punctuation::ToutenKuten, slash_key)),
                expected,
                "slash key: {slash_key:?}"
            );
        }
    }

    #[test]
    fn two_char_symbol_sequences_ignore_romaji_config() {
        let configs = [
            config(Punctuation::ToutenKuten, SlashKey::Nakaguro),
            config(Punctuation::CommaPeriod, SlashKey::Slash),
            config(Punctuation::ToutenPeriod, SlashKey::Slash),
            config(Punctuation::CommaKuten, SlashKey::Nakaguro),
        ];
        for config in configs {
            assert_eq!(romaji_to_hiragana_with_config("z,", config), "‥");
            assert_eq!(romaji_to_hiragana_with_config("z.", config), "…");
            assert_eq!(romaji_to_hiragana_with_config("z/", config), "・");
        }
    }

    #[test]
    fn n_before_symbol_is_confirmed_before_symbol_is_emitted() {
        let config = config(Punctuation::CommaPeriod, SlashKey::Slash);
        assert_eq!(romaji_to_hiragana_with_config("kan,", config), "かん，");
        assert_eq!(romaji_to_hiragana_with_config("kan.", config), "かん．");
        assert_eq!(romaji_to_hiragana_with_config("kan/", config), "かん／");
    }

    #[test]
    fn set_config_mid_input_applies_to_later_symbols() {
        let mut composer = Composer::new();
        composer.push_str("kan");
        let config = config(Punctuation::ToutenPeriod, SlashKey::Slash);
        composer.set_config(config);
        assert_eq!(composer.config(), config);
        composer.push(',');
        assert_eq!(composer.preedit(), "かん、");
        composer.push('.');
        assert_eq!(composer.preedit(), "かん、．");
        composer.push('/');
        assert_eq!(composer.preedit(), "かん、．／");
    }

    #[test]
    fn with_config_sets_initial_config() {
        let config = config(Punctuation::CommaPeriod, SlashKey::Slash);
        let composer = Composer::with_config(config);
        assert_eq!(composer.config(), config);
        assert!(composer.preedit().is_empty());
    }

    fn all_configs() -> [RomajiConfig; 8] {
        [
            config(Punctuation::ToutenKuten, SlashKey::Nakaguro),
            config(Punctuation::ToutenKuten, SlashKey::Slash),
            config(Punctuation::CommaPeriod, SlashKey::Nakaguro),
            config(Punctuation::CommaPeriod, SlashKey::Slash),
            config(Punctuation::ToutenPeriod, SlashKey::Nakaguro),
            config(Punctuation::ToutenPeriod, SlashKey::Slash),
            config(Punctuation::CommaKuten, SlashKey::Nakaguro),
            config(Punctuation::CommaKuten, SlashKey::Slash),
        ]
    }

    fn assert_into_matches_composer(input: &str, config: RomajiConfig) {
        let mut composer = Composer::with_config(config);
        composer.push_str(input);
        let expected = composer.finish();

        let mut out = String::from("dirty");
        romaji_to_hiragana_into(input, config, &mut out);
        assert_eq!(out, expected, "input: {input:?}, config: {config:?}");
    }

    #[test]
    fn romaji_to_hiragana_into_matches_composer_for_all_table_keys() {
        let configs = all_configs();
        let mut inputs: Vec<String> = Vec::new();
        for &(key, _) in TABLE {
            inputs.push(key.to_string());
            inputs.push(format!("{key}a"));
            inputs.push(format!("k{key}"));
            inputs.push(key.to_uppercase());
            for end in 1..key.len() {
                inputs.push(key[..end].to_string());
            }
        }

        for config in configs {
            for input in &inputs {
                assert_into_matches_composer(input, config);
            }
        }
    }

    #[test]
    fn romaji_to_hiragana_into_matches_composer_for_punctuation_and_slash_configs() {
        let inputs = [
            ",", ".", "/", ",.", "./", "/,", "z,", "z.", "z/", "kan,", "kan.", "kan/", "n,",
        ];
        for config in all_configs() {
            for input in inputs {
                assert_into_matches_composer(input, config);
            }
        }
    }

    #[test]
    fn romaji_to_hiragana_into_matches_composer_for_complex_inputs() {
        let inputs = [
            "",
            "kpnnichiha",
            "matcha",
            "ltsu",
            "xtsu",
            "n'a",
            "konnnichiha",
            "z,z.z/",
            "123en",
            "ky1",
            "kaあ",
            "KYOU",
            "n",
            "k",
            "zzzz",
            "ttsu",
        ];
        for config in all_configs() {
            for input in inputs {
                assert_into_matches_composer(input, config);
            }
        }
    }
}
