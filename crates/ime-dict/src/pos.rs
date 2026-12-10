use crate::DictError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PosClass {
    BosEos = 0,
    Noun = 1,
    Pronoun = 2,
    ProperNoun = 3,
    Number = 4,
    NounSuffix = 5,
    NounDependent = 6,
    Verb = 7,
    VerbDependent = 8,
    Adjective = 9,
    AdjectiveDependent = 10,
    Particle = 11,
    AuxVerb = 12,
    Prefix = 13,
    Adverb = 14,
    Adnominal = 15,
    Conjunction = 16,
    Interjection = 17,
    Symbol = 18,
    Other = 19,
}

impl PosClass {
    /// `self as u8` の逆。0..=19 以外は Other。
    pub fn from_u8(v: u8) -> PosClass {
        match v {
            0 => PosClass::BosEos,
            1 => PosClass::Noun,
            2 => PosClass::Pronoun,
            3 => PosClass::ProperNoun,
            4 => PosClass::Number,
            5 => PosClass::NounSuffix,
            6 => PosClass::NounDependent,
            7 => PosClass::Verb,
            8 => PosClass::VerbDependent,
            9 => PosClass::Adjective,
            10 => PosClass::AdjectiveDependent,
            11 => PosClass::Particle,
            12 => PosClass::AuxVerb,
            13 => PosClass::Prefix,
            14 => PosClass::Adverb,
            15 => PosClass::Adnominal,
            16 => PosClass::Conjunction,
            17 => PosClass::Interjection,
            18 => PosClass::Symbol,
            _ => PosClass::Other,
        }
    }

    /// 品詞名（例 "名詞,一般,*,*,*,*,*"）を分類する。
    pub fn classify(pos_name: &str) -> PosClass {
        let mut parts = pos_name.split(',');
        let f0 = parts.next().unwrap_or("");
        let f1 = parts.next().unwrap_or("");

        match (f0, f1) {
            ("BOS/EOS", _) => PosClass::BosEos,
            ("名詞", "代名詞") => PosClass::Pronoun,
            ("名詞", "固有名詞") => PosClass::ProperNoun,
            ("名詞", "数") => PosClass::Number,
            ("名詞", "接尾") => PosClass::NounSuffix,
            ("名詞", "非自立") => PosClass::NounDependent,
            ("名詞", _) => PosClass::Noun,
            ("動詞", "非自立" | "接尾") => PosClass::VerbDependent,
            ("動詞", _) => PosClass::Verb,
            ("形容詞", "非自立" | "接尾") => PosClass::AdjectiveDependent,
            ("形容詞", _) => PosClass::Adjective,
            ("助詞", _) => PosClass::Particle,
            ("助動詞", _) => PosClass::AuxVerb,
            ("接頭詞", _) => PosClass::Prefix,
            ("副詞", _) => PosClass::Adverb,
            ("連体詞", _) => PosClass::Adnominal,
            ("接続詞", _) => PosClass::Conjunction,
            ("感動詞", _) => PosClass::Interjection,
            ("記号", _) => PosClass::Symbol,
            _ => PosClass::Other,
        }
    }

    /// 直前の文節に付く付属語なら true:
    /// NounSuffix, NounDependent, VerbDependent, AdjectiveDependent, Particle, AuxVerb
    pub fn is_functional(self) -> bool {
        matches!(
            self,
            PosClass::NounSuffix
                | PosClass::NounDependent
                | PosClass::VerbDependent
                | PosClass::AdjectiveDependent
                | PosClass::Particle
                | PosClass::AuxVerb
        )
    }

    /// Prefix なら true
    pub fn is_prefix(self) -> bool {
        matches!(self, PosClass::Prefix)
    }
}

/// Mozc の id.def を解析し、ID を添字とする品詞名の Vec を返す。
pub fn parse_id_def(text: &str) -> crate::Result<Vec<String>> {
    let mut entries: Vec<(u16, String)> = Vec::new();
    let mut max_id: Option<u16> = None;

    for (idx, raw_line) in text.split('\n').enumerate() {
        let line_no = idx + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.trim().is_empty() {
            continue;
        }

        let (id_str, pos_str) = line.split_once(' ').ok_or_else(|| DictError::Parse {
            line: line_no,
            msg: "expected '<id> <pos>'".to_string(),
        })?;

        let id: u16 = id_str.parse().map_err(|e| DictError::Parse {
            line: line_no,
            msg: format!("invalid id '{id_str}': {e}"),
        })?;

        let pos = pos_str.trim().to_string();
        max_id = Some(match max_id {
            Some(m) => m.max(id),
            None => id,
        });
        entries.push((id, pos));
    }

    let Some(max_id) = max_id else {
        return Ok(Vec::new());
    };

    let mut result = vec![String::new(); max_id as usize + 1];
    for (id, pos) in entries {
        result[id as usize] = pos;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_basic() {
        assert_eq!(PosClass::classify("名詞,一般,*,*,*,*,*"), PosClass::Noun);
        assert_eq!(PosClass::classify("名詞,数,*,*,*,*,*"), PosClass::Number);
        assert_eq!(
            PosClass::classify("名詞,接尾,助数詞,*,*,*,*"),
            PosClass::NounSuffix
        );
        assert_eq!(
            PosClass::classify("助詞,格助詞,一般,*,*,*,*"),
            PosClass::Particle
        );
        assert_eq!(
            PosClass::classify("助動詞,*,*,*,特殊・デス,基本形,*"),
            PosClass::AuxVerb
        );
        assert_eq!(
            PosClass::classify("動詞,非自立,*,*,一段,基本形,*"),
            PosClass::VerbDependent
        );
        assert_eq!(
            PosClass::classify("BOS/EOS,*,*,*,*,*,*"),
            PosClass::BosEos
        );
        assert_eq!(
            PosClass::classify("接頭詞,名詞接続,*,*,*,*,*"),
            PosClass::Prefix
        );
        assert_eq!(
            PosClass::classify("フィラー,*,*,*,*,*,*"),
            PosClass::Other
        );
        assert_eq!(PosClass::classify(""), PosClass::Other);
    }

    #[test]
    fn functional_and_prefix() {
        assert!(PosClass::Particle.is_functional());
        assert!(!PosClass::Noun.is_functional());
        assert!(PosClass::Prefix.is_prefix());
        assert!(!PosClass::Noun.is_prefix());
    }

    #[test]
    fn from_u8_roundtrip() {
        for v in 0..=19u8 {
            let c = PosClass::from_u8(v);
            assert_eq!(c as u8, v);
            assert_eq!(PosClass::from_u8(c as u8), c);
        }
        assert_eq!(PosClass::from_u8(200), PosClass::Other);
    }

    #[test]
    fn parse_id_def_basic() {
        let input = "0 BOS/EOS,*,*,*,*,*,*\n1 名詞,一般,*,*,*,*,*\r\n\n3 助詞,格助詞,一般,*,*,*,*\n";
        let res = parse_id_def(input).unwrap();
        assert_eq!(res.len(), 4);
        assert_eq!(res[0], "BOS/EOS,*,*,*,*,*,*");
        assert_eq!(res[1], "名詞,一般,*,*,*,*,*");
        assert_eq!(res[2], "");
        assert_eq!(res[3], "助詞,格助詞,一般,*,*,*,*");
    }

    #[test]
    fn parse_id_def_error() {
        let input = "0 BOS\nabc 名詞\n";
        let err = parse_id_def(input).unwrap_err();
        assert!(matches!(err, DictError::Parse { line: 2, .. }));
    }

    #[test]
    fn parse_test_subset() {
        let input = include_str!("../../../data/test/id.def");
        let res = parse_id_def(input).unwrap();
        assert_eq!(res.len(), 22);
        assert_eq!(PosClass::classify(&res[1]), PosClass::Noun);
        assert_eq!(PosClass::classify(&res[6]), PosClass::Particle);
    }
}
