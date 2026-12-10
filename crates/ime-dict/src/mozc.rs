use crate::DictError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawEntry {
    pub reading: String,
    pub lid: u16,
    pub rid: u16,
    pub cost: i16,
    pub surface: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ParseStats {
    pub entries: usize,
    pub skipped_lines: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionMatrix {
    pub size: usize,
    /// 長さ size * size。index = rid * size + lid
    pub costs: Vec<i16>,
}

impl ConnectionMatrix {
    /// 直前の単語の rid と次の単語の lid から連接コストを返す。
    /// rid または lid が size 以上なら i16::MAX を返す（panic しない）。
    pub fn cost(&self, rid: u16, lid: u16) -> i16 {
        let r = rid as usize;
        let l = lid as usize;
        if r >= self.size || l >= self.size {
            return i16::MAX;
        }
        self.costs
            .get(r * self.size + l)
            .copied()
            .unwrap_or(i16::MAX)
    }
}

/// Mozc の dictionaryNN.txt（読み\tlid\trid\tcost\t表層形）を解析する。
pub fn parse_dictionary_tsv(text: &str) -> (Vec<RawEntry>, ParseStats) {
    let mut entries = Vec::new();
    let mut stats = ParseStats::default();

    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }

        let mut fields = line.split('\t');
        let (Some(reading), Some(lid_str), Some(rid_str), Some(cost_str), Some(surface)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            stats.skipped_lines += 1;
            continue;
        };

        if reading.is_empty() || surface.is_empty() {
            stats.skipped_lines += 1;
            continue;
        }

        let Ok(lid) = lid_str.parse::<u16>() else {
            stats.skipped_lines += 1;
            continue;
        };
        let Ok(rid) = rid_str.parse::<u16>() else {
            stats.skipped_lines += 1;
            continue;
        };
        let Ok(cost_i32) = cost_str.parse::<i32>() else {
            stats.skipped_lines += 1;
            continue;
        };

        let cost = cost_i32.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        entries.push(RawEntry {
            reading: reading.to_string(),
            lid,
            rid,
            cost,
            surface: surface.to_string(),
        });
        stats.entries += 1;
    }

    (entries, stats)
}

/// Mozc の connection_single_column.txt を解析する。
pub fn parse_connection_single_column(text: &str) -> crate::Result<ConnectionMatrix> {
    let mut size: Option<usize> = None;
    let mut costs: Vec<i16> = Vec::new();

    for (idx, raw_line) in text.split('\n').enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        if let Some(expected_size) = size {
            if costs.capacity() == 0 {
                costs.reserve(expected_size.saturating_mul(expected_size));
            }
            let val: i32 = line.parse().map_err(|e| DictError::Parse {
                line: line_no,
                msg: format!("invalid connection cost '{line}': {e}"),
            })?;
            let clamped = val.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
            costs.push(clamped);
        } else {
            let parsed_size: usize = line.parse().map_err(|e| DictError::Parse {
                line: line_no,
                msg: format!("invalid matrix size '{line}': {e}"),
            })?;
            size = Some(parsed_size);
        }
    }

    let Some(size) = size else {
        return Err(DictError::Format("empty connection file".to_string()));
    };

    let expected = size
        .checked_mul(size)
        .ok_or_else(|| DictError::Format(format!("matrix size {size} overflows")))?;

    if costs.len() != expected {
        return Err(DictError::Format(format!(
            "expected {} costs, got {}",
            expected,
            costs.len()
        )));
    }

    if let Some(first) = costs.first_mut() {
        *first = 0;
    }

    Ok(ConnectionMatrix { size, costs })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_tsv_basic() {
        let input = "きょう\t2\t2\t3000\t今日\n# comment\nbad\tline\n\nは\t6\t6\t99999\tは\n";
        let (entries, stats) = parse_dictionary_tsv(input);
        assert_eq!(
            stats,
            ParseStats {
                entries: 2,
                skipped_lines: 2
            }
        );
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries[0],
            RawEntry {
                reading: "きょう".to_string(),
                lid: 2,
                rid: 2,
                cost: 3000,
                surface: "今日".to_string(),
            }
        );
        assert_eq!(entries[1].cost, i16::MAX);
    }

    #[test]
    fn parse_tsv_extra_column() {
        let input = "あばんしあ\t1\t1\t9281\tアヴァンシア\tSPELLING_CORRECTION\n";
        let (entries, stats) = parse_dictionary_tsv(input);
        assert_eq!(stats.skipped_lines, 0);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].surface, "アヴァンシア");
    }

    #[test]
    fn parse_tsv_test_subset() {
        let input = include_str!("../../../data/test/dictionary00.txt");
        let (entries, stats) = parse_dictionary_tsv(input);
        assert_eq!(stats.skipped_lines, 0);
        assert!(entries.len() > 50);
    }

    #[test]
    fn parse_connection_basic() {
        let input = "2\n5\n10\n20\n30\n";
        let mat = parse_connection_single_column(input).unwrap();
        assert_eq!(mat.size, 2);
        assert_eq!(mat.cost(0, 0), 0);
        assert_eq!(mat.cost(0, 1), 10);
        assert_eq!(mat.cost(1, 0), 20);
        assert_eq!(mat.cost(1, 1), 30);
        assert_eq!(mat.cost(2, 0), i16::MAX);
    }

    #[test]
    fn parse_connection_count_mismatch() {
        let input = "2\n1\n2\n3\n";
        let err = parse_connection_single_column(input).unwrap_err();
        assert!(matches!(err, DictError::Format(_)));
    }

    #[test]
    fn parse_connection_bad_number() {
        let input = "2\n1\nx\n3\n4\n";
        let err = parse_connection_single_column(input).unwrap_err();
        assert!(matches!(err, DictError::Parse { line: 3, .. }));
    }

    #[test]
    fn parse_connection_test_subset() {
        let input = include_str!("../../../data/test/connection_single_column.txt");
        let mat = parse_connection_single_column(input).unwrap();
        assert_eq!(mat.size, 22);
        assert_eq!(mat.costs.len(), 484);
    }
}
