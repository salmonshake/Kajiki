//! Extracts high-signal content-word stem bigrams from forced-aligned `train.tsv`
//! into the TSV format expected by `ime-dictc build --lex-bigrams`.
//!
//! cargo run --release -p ime-core --example extract_lex_bigrams -- <dict> <train.tsv> \
//!     --out lex_bigrams.tsv [--min-count 3] [--min-pmi 1.0] [--k0 5.0] \
//!     [--pmi-scale 220.0] [--max-bonus 1200] [--max-entries 80000]

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

use ime_core::connector::{Connector, PARTICLE_OMISSION_BONUS};
use ime_core::lattice::LatticeOptions;
use ime_dict::Dictionary;
use ime_dict::lex::{
    LEX_TAG_ADJ, LEX_TAG_ADV, LEX_TAG_IGNORE, LEX_TAG_NOUN, LEX_TAG_VERB, is_kanji, lex_pos_tag,
    lex_stem,
};
use rustc_hash::FxHashMap;

struct Options {
    dict: String,
    train_tsv: String,
    out: String,
    min_count: u64,
    min_pmi: f64,
    k0: f64,
    pmi_scale: f64,
    max_bonus: i32,
    max_entries: usize,
}

fn parse_args() -> Result<Options, Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut positional = Vec::new();
    let mut out = None;
    let mut min_count = 3u64;
    let mut min_pmi = 1.0f64;
    let mut k0 = 5.0f64;
    let mut pmi_scale = 220.0f64;
    let mut max_bonus = 1200i32;
    let mut max_entries = 80000usize;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => out = Some(args.next().ok_or("--out requires a path")?),
            "--min-count" => {
                min_count = args.next().ok_or("--min-count requires a value")?.parse()?
            }
            "--min-pmi" => min_pmi = args.next().ok_or("--min-pmi requires a value")?.parse()?,
            "--k0" => k0 = args.next().ok_or("--k0 requires a value")?.parse()?,
            "--pmi-scale" => {
                pmi_scale = args.next().ok_or("--pmi-scale requires a value")?.parse()?
            }
            "--max-bonus" => {
                max_bonus = args.next().ok_or("--max-bonus requires a value")?.parse()?
            }
            "--max-entries" => {
                max_entries = args.next().ok_or("--max-entries requires a value")?.parse()?
            }
            s if s.starts_with("--") => return Err(format!("unknown option: {s}").into()),
            _ => positional.push(arg),
        }
    }

    let [dict, train_tsv] = positional.as_slice() else {
        return Err(
            "usage: extract_lex_bigrams <dict> <train.tsv> --out <path> [--min-count 3] \
             [--min-pmi 1.0] [--k0 5.0] [--pmi-scale 220.0] [--max-bonus 1200] \
             [--max-entries 80000]"
                .into(),
        );
    };
    let out = out.ok_or("--out is required")?;

    Ok(Options {
        dict: dict.clone(),
        train_tsv: train_tsv.clone(),
        out,
        min_count,
        min_pmi,
        k0,
        pmi_scale,
        max_bonus,
        max_entries,
    })
}

struct Node {
    end: usize,
    lid: u16,
    rid: u16,
    surface: String,
    cost: i64,
}

#[derive(Clone, Copy)]
struct ForcedState {
    cost: i64,
    prev_pos: usize,
    prev_gold_byte: usize,
    prev_rid: u16,
    node_pos: usize,
    node_idx: usize,
}

fn is_tanaka_archaic_stem(stem: &str) -> bool {
    matches!(
        stem,
        "下さい"
            | "下さ"
            | "私達"
            | "彼等"
            | "俺達"
            | "僕達"
            | "君達"
            | "貴方"
            | "何処"
            | "何時"
            | "何故"
            | "其れ"
            | "此れ"
            | "彼れ"
            | "出来"
            | "居"
            | "有"
            | "無"
            | "欲し"
            | "呉れ"
            | "貰"
            | "仕舞"
            | "有難"
            | "沢山"
            | "迚も"
            | "既"
            | "様々"
            | "為"
            | "迄"
            | "筈"
            | "訳"
            | "程"
            | "位"
            | "掛"
            | "捜"
            | "独り"
    )
}

fn tag_char(tag: u8) -> char {
    match tag {
        LEX_TAG_ADJ => 'A',
        LEX_TAG_VERB => 'V',
        LEX_TAG_ADV => 'D',
        LEX_TAG_NOUN => 'N',
        _ => '?',
    }
}

fn build_lattice(
    reading: &str,
    offsets: &[usize],
    chars: &[char],
    dict: &Dictionary,
    opts: &LatticeOptions,
) -> Vec<Vec<Node>> {
    let char_len = chars.len();
    let mut nodes_at: Vec<Vec<Node>> = (0..char_len).map(|_| Vec::new()).collect();

    for begin in 0..char_len {
        let rest = &reading[offsets[begin]..];
        let mut covered_one = false;
        for m in dict.common_prefix_search(rest) {
            let key = &rest[..m.len];
            let end = begin + key.chars().count();
            if end == begin + 1 {
                covered_one = true;
            }
            for t in dict.tokens(key, m.first, m.count) {
                let mut wcost = i32::from(t.cost);
                if t.lid == opts.number_id && t.surface.bytes().any(|b| b.is_ascii_digit()) {
                    wcost += opts.arabic_entry_penalty;
                }
                if opts.boundary_penalties && dict.has_penalties() {
                    if begin == 0 {
                        wcost += dict.prefix_penalty(t.lid);
                    }
                    if end == char_len {
                        wcost += dict.suffix_penalty(t.rid);
                    }
                }
                nodes_at[begin].push(Node {
                    end,
                    lid: t.lid,
                    rid: t.rid,
                    surface: t.surface.into_owned(),
                    cost: i64::from(wcost),
                });
            }
        }
        if !covered_one {
            let mut wcost = opts.unknown_cost;
            if opts.boundary_penalties && dict.has_penalties() {
                if begin == 0 {
                    wcost += dict.prefix_penalty(opts.unknown_id);
                }
                if begin + 1 == char_len {
                    wcost += dict.suffix_penalty(opts.unknown_id);
                }
            }
            nodes_at[begin].push(Node {
                end: begin + 1,
                lid: opts.unknown_id,
                rid: opts.unknown_id,
                surface: chars[begin].to_string(),
                cost: i64::from(wcost),
            });
        }
    }

    nodes_at
}

fn forced_viterbi<'a>(
    nodes_at: &'a [Vec<Node>],
    char_len: usize,
    gold_surface: &str,
    dict: &Dictionary,
    connector: &Connector,
) -> Option<Vec<&'a Node>> {
    let mut dp: Vec<FxHashMap<(usize, u16), ForcedState>> =
        vec![FxHashMap::default(); char_len + 1];
    dp[0].insert(
        (0, 0),
        ForcedState {
            cost: 0,
            prev_pos: 0,
            prev_gold_byte: 0,
            prev_rid: 0,
            node_pos: 0,
            node_idx: 0,
        },
    );

    for begin in 0..char_len {
        if dp[begin].is_empty() {
            continue;
        }
        let prev_states: Vec<((usize, u16), ForcedState)> =
            dp[begin].iter().map(|(&k, &st)| (k, st)).collect();
        for (node_idx, node) in nodes_at[begin].iter().enumerate() {
            for &((gold_byte, prev_rid), prev_st) in &prev_states {
                if !gold_surface[gold_byte..].starts_with(&node.surface) {
                    continue;
                }
                let next_byte = gold_byte + node.surface.len();
                let cand_cost = prev_st.cost
                    + i64::from(connector.cost(dict, prev_rid, node.lid))
                    + node.cost;
                let entry = dp[node.end]
                    .entry((next_byte, node.rid))
                    .or_insert(ForcedState {
                        cost: i64::MAX,
                        prev_pos: 0,
                        prev_gold_byte: 0,
                        prev_rid: 0,
                        node_pos: 0,
                        node_idx: 0,
                    });
                if cand_cost < entry.cost {
                    *entry = ForcedState {
                        cost: cand_cost,
                        prev_pos: begin,
                        prev_gold_byte: gold_byte,
                        prev_rid,
                        node_pos: begin,
                        node_idx,
                    };
                }
            }
        }
    }

    let (&(end_byte, best_rid), _) = dp[char_len]
        .iter()
        .filter(|((b, _), _)| *b == gold_surface.len())
        .min_by_key(|((_, r), st)| st.cost + i64::from(connector.cost(dict, *r, 0)))?;

    let mut path = Vec::new();
    let mut pos = char_len;
    let mut g_byte = end_byte;
    let mut rid = best_rid;
    while pos > 0 {
        let st = dp[pos][&(g_byte, rid)];
        path.push(&nodes_at[st.node_pos][st.node_idx]);
        pos = st.prev_pos;
        g_byte = st.prev_gold_byte;
        rid = st.prev_rid;
    }
    path.reverse();
    Some(path)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let opts = parse_args()?;
    let dict = Dictionary::open(Path::new(&opts.dict))?;
    let connector = Connector::new(&dict, PARTICLE_OMISSION_BONUS);
    let lattice_opts = LatticeOptions::for_dictionary(&dict);

    let pos_count = dict.pos_count();
    let mut lex_tags = vec![LEX_TAG_IGNORE; pos_count];
    let mut is_person_name = vec![false; pos_count];
    dict.for_each_pos_name(|id, name| {
        let idx = id as usize;
        if idx < pos_count {
            lex_tags[idx] = lex_pos_tag(dict.pos_class(id), name);
            is_person_name[idx] = name.starts_with("名詞,固有名詞,人名");
        }
    });

    let text = std::fs::read_to_string(&opts.train_tsv)?;
    let mut c_uni: FxHashMap<(u8, String), u64> = FxHashMap::default();
    let mut c_bi: FxHashMap<(u8, String, u8, String), u64> = FxHashMap::default();
    let mut total_uni = 0u64;
    let mut total_bi = 0u64;
    let mut aligned_sentences = 0usize;
    let mut oov_skipped = 0usize;

    for line in text.lines() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((reading, gold_surface)) = line.split_once('\t') else {
            continue;
        };
        let reading = reading.trim();
        let gold_surface = gold_surface.trim();
        if reading.is_empty() || !gold_surface.chars().any(is_kanji) {
            continue;
        }

        let chars: Vec<char> = reading.chars().collect();
        let mut offsets: Vec<usize> = reading.char_indices().map(|(b, _)| b).collect();
        offsets.push(reading.len());
        let char_len = chars.len();

        let nodes_at = build_lattice(reading, &offsets, &chars, &dict, &lattice_opts);
        let Some(gold_nodes) =
            forced_viterbi(&nodes_at, char_len, gold_surface, &dict, &connector)
        else {
            oov_skipped += 1;
            continue;
        };
        aligned_sentences += 1;

        let mut prev: Option<(u8, String)> = None;
        let mut prev_non_adv: Option<(u8, String)> = None;

        for node in gold_nodes {
            let person = is_person_name.get(node.lid as usize).copied().unwrap_or(false)
                || is_person_name.get(node.rid as usize).copied().unwrap_or(false);
            if person {
                prev = None;
                prev_non_adv = None;
                continue;
            }
            let tag = lex_tags
                .get(node.lid as usize)
                .copied()
                .unwrap_or(LEX_TAG_IGNORE);
            if tag == LEX_TAG_IGNORE {
                continue;
            }
            let stem = lex_stem(tag, &node.surface);
            if is_tanaka_archaic_stem(stem) {
                prev = None;
                prev_non_adv = None;
                continue;
            }

            let stem_owned = stem.to_string();
            *c_uni.entry((tag, stem_owned.clone())).or_default() += 1;
            total_uni += 1;

            if let Some((pt, ps)) = &prev {
                *c_bi
                    .entry((*pt, ps.clone(), tag, stem_owned.clone()))
                    .or_default() += 1;
                total_bi += 1;
                if *pt == LEX_TAG_ADV
                    && let Some((nt, ns)) = &prev_non_adv
                {
                    *c_bi
                        .entry((*nt, ns.clone(), tag, stem_owned.clone()))
                        .or_default() += 1;
                    total_bi += 1;
                }
            }

            if tag != LEX_TAG_ADV {
                prev_non_adv = Some((tag, stem_owned.clone()));
            }
            prev = Some((tag, stem_owned));
        }
    }

    let mut pairs_above_min = 0usize;
    struct ScoredPair {
        t1: u8,
        s1: String,
        t2: u8,
        s2: String,
        bonus: i32,
        count: u64,
        pmi: f64,
        rank_score: f64,
    }
    let mut scored: Vec<ScoredPair> = Vec::new();
    let total_bi_f = total_bi.max(1) as f64;

    for ((t1, s1, t2, s2), c_xy) in c_bi {
        if c_xy < opts.min_count {
            continue;
        }
        pairs_above_min += 1;
        let c_x = c_uni.get(&(t1, s1.clone())).copied().unwrap_or(0) as f64;
        let c_y = c_uni.get(&(t2, s2.clone())).copied().unwrap_or(0) as f64;
        let pmi = ((c_xy as f64 * total_bi_f) / ((c_x + 5.0) * (c_y + 5.0))).ln();
        if pmi < opts.min_pmi {
            continue;
        }
        let conf = c_xy as f64 / (c_xy as f64 + opts.k0);
        let bonus = -((opts.pmi_scale * conf * pmi)
            .round()
            .clamp(0.0, opts.max_bonus as f64) as i32);
        if bonus > -32 {
            continue;
        }
        let rank_score = (-bonus as f64) * (1.0 + c_xy as f64).ln();
        scored.push(ScoredPair {
            t1,
            s1,
            t2,
            s2,
            bonus,
            count: c_xy,
            pmi,
            rank_score,
        });
    }

    scored.sort_by(|a, b| b.rank_score.total_cmp(&a.rank_score));
    scored.truncate(opts.max_entries);

    let top_preview: Vec<(u8, String, u8, String, i32, u64, f64)> = scored
        .iter()
        .take(30)
        .map(|p| (p.t1, p.s1.clone(), p.t2, p.s2.clone(), p.bonus, p.count, p.pmi))
        .collect();

    scored.sort_by(|a, b| {
        a.t1.cmp(&b.t1)
            .then_with(|| a.s1.cmp(&b.s1))
            .then_with(|| a.t2.cmp(&b.t2))
            .then_with(|| a.s2.cmp(&b.s2))
    });

    {
        let mut w = BufWriter::new(File::create(&opts.out)?);
        for p in &scored {
            writeln!(
                w,
                "{}\t{}\t{}\t{}\t{}",
                tag_char(p.t1),
                p.s1,
                tag_char(p.t2),
                p.s2,
                p.bonus
            )?;
        }
        w.flush()?;
    }

    println!(
        "summary: aligned_sentences={} oov_skipped={} total_uni={} total_bi={} pairs_ge_min_count={} exported={}",
        aligned_sentences,
        oov_skipped,
        total_uni,
        total_bi,
        pairs_above_min,
        scored.len()
    );
    println!("\n--- Top 30 pairs by score ---");
    for (t1, s1, t2, s2, bonus, count, pmi) in top_preview {
        println!(
            "{bonus:>6}  (n={count:>4}, pmi={pmi:.2})  {}\t{s1}\t{}\t{s2}",
            tag_char(t1),
            tag_char(t2)
        );
    }

    Ok(())
}
