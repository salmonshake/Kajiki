//! Trains discriminative word (and optional connection) cost deltas using
//! Exact Forced-Alignment Averaged Passive-Aggressive (PA-I) with an
//! orthography-drift guard for Tanaka/Tatoeba corpus training.
//!
//! cargo run --release -p ime-core --example train_costs -- <dict> <train.tsv> \
//!     --out-word word_deltas.tsv [--out-conn conn_deltas.tsv]

use std::fs::File;
use std::io::{BufWriter, Write};

use ime_core::connector::{Connector, PARTICLE_OMISSION_BONUS};
use ime_core::lattice::LatticeOptions;
use ime_dict::Dictionary;
use rustc_hash::{FxHashMap, FxHashSet};

struct Options {
    dict: String,
    train_tsv: String,
    out_word: String,
    out_conn: Option<String>,
    epochs: usize,
    step_cap: f64,
    conn_step_cap: f64,
    margin: f64,
    max_word_delta: f32,
    max_conn_delta: f64,
    min_updates: u32,
    min_abs_delta: f64,
    l2_decay: f32,
    top_print: usize,
}

fn parse_args() -> Result<Options, Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut positional = Vec::new();
    let mut out_word = None;
    let mut out_conn = None;
    let mut epochs = 4usize;
    let mut step_cap = 80.0f64;
    let mut conn_step_cap = 20.0f64;
    let mut margin = 300.0f64;
    let mut max_word_delta = 1500.0f32;
    let mut max_conn_delta = 400.0f64;
    let mut min_updates = 3u32;
    let mut min_abs_delta = 50.0f64;
    let mut l2_decay = 0.95f32;
    let mut top_print = 40usize;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out-word" => out_word = Some(args.next().ok_or("--out-word requires a path")?),
            "--out-conn" => out_conn = Some(args.next().ok_or("--out-conn requires a path")?),
            "--epochs" => epochs = args.next().ok_or("--epochs requires a value")?.parse()?,
            "--step-cap" => step_cap = args.next().ok_or("--step-cap requires a value")?.parse()?,
            "--conn-step-cap" => {
                conn_step_cap = args.next().ok_or("--conn-step-cap requires a value")?.parse()?
            }
            "--margin" => margin = args.next().ok_or("--margin requires a value")?.parse()?,
            "--max-word-delta" => {
                max_word_delta = args.next().ok_or("--max-word-delta requires a value")?.parse()?
            }
            "--max-conn-delta" => {
                max_conn_delta = args.next().ok_or("--max-conn-delta requires a value")?.parse()?
            }
            "--min-updates" => {
                min_updates = args.next().ok_or("--min-updates requires a value")?.parse()?
            }
            "--min-abs-delta" => {
                min_abs_delta = args.next().ok_or("--min-abs-delta requires a value")?.parse()?
            }
            "--l2-decay" => {
                l2_decay = args.next().ok_or("--l2-decay requires a value")?.parse()?
            }
            "--top-print" => {
                top_print = args.next().ok_or("--top-print requires a value")?.parse()?
            }
            s if s.starts_with("--") => return Err(format!("unknown option: {s}").into()),
            _ => positional.push(arg),
        }
    }

    let [dict, train_tsv] = positional.as_slice() else {
        return Err(
            "usage: train_costs <dict> <train.tsv> --out-word <path> [--out-conn <path>] \
             [--epochs 4] [--step-cap 80] [--conn-step-cap 20] [--margin 300] \
             [--max-word-delta 1500] [--max-conn-delta 400] [--min-updates 3] \
             [--min-abs-delta 50] [--l2-decay 0.95] [--top-print 40]"
                .into(),
        );
    };
    let out_word = out_word.ok_or("--out-word is required")?;

    Ok(Options {
        dict: dict.clone(),
        train_tsv: train_tsv.clone(),
        out_word,
        out_conn,
        epochs,
        step_cap,
        conn_step_cap,
        margin,
        max_word_delta,
        max_conn_delta,
        min_updates,
        min_abs_delta,
        l2_decay,
        top_print,
    })
}

#[derive(Clone)]
struct TrainNode {
    begin: usize,
    end: usize,
    lid: u16,
    rid: u16,
    entry_idx: u32,
    surface: String,
    cost: f64,
}

#[derive(Clone, Copy)]
struct FreeState {
    cost: f64,
    prev_pos: usize,
    prev_rid: u16,
    node_pos: usize,
    node_idx: usize,
}

#[derive(Clone, Copy)]
struct ForcedState {
    cost: f64,
    prev_pos: usize,
    prev_gold_byte: usize,
    prev_rid: u16,
    node_pos: usize,
    node_idx: usize,
}

#[derive(Default, Clone, Copy)]
struct ConnState {
    delta: f64,
    sum: f64,
    last: u64,
    updates: u32,
}

fn is_pure_hiragana(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| ('\u{3041}'..='\u{3096}').contains(&c) || matches!(c, 'ー' | 'ゝ' | 'ゞ'))
}

fn has_kanji(s: &str) -> bool {
    s.chars().any(|c| {
        ('\u{4E00}'..='\u{9FFF}').contains(&c)
            || ('\u{3400}'..='\u{4DBF}').contains(&c)
            || ('\u{F900}'..='\u{FAFF}').contains(&c)
            || c == '々'
    })
}

fn has_katakana(s: &str) -> bool {
    s.chars().any(|c| {
        ('\u{30A1}'..='\u{30F6}').contains(&c) || matches!(c, 'ヴ' | 'ヵ' | 'ヶ' | 'ヽ' | 'ヾ')
    })
}

fn is_tanaka_kanji_mixed(pred_str: &str, gold_str: &str) -> bool {
    if matches!(pred_str, "かけ" | "おろ") {
        return true;
    }
    if gold_str == "友達" && pred_str == "友だち" {
        return true;
    }
    if gold_str == "独り" && matches!(pred_str, "ひとり" | "一人") {
        return true;
    }
    if gold_str == "我々" && pred_str == "われわれ" {
        return true;
    }
    matches!(
        gold_str,
        "私達"
            | "彼等"
            | "俺達"
            | "僕達"
            | "君達"
            | "子供達"
            | "出来ない"
            | "出来"
            | "下さい"
            | "下さ"
            | "掛け"
            | "掛か"
            | "下ろ"
            | "下り"
            | "捜し"
            | "捜す"
            | "為"
            | "迄"
            | "筈"
            | "訳"
            | "程"
            | "位"
            | "居る"
            | "居た"
            | "居て"
            | "有る"
            | "無い"
            | "良い"
            | "欲しい"
            | "呉れる"
            | "貰う"
            | "仕舞う"
            | "有難う"
            | "沢山"
            | "迚も"
            | "既に"
            | "様々"
    )
}

fn is_tanaka_kanji_functional(s: &str) -> bool {
    matches!(
        s,
        "下さい"
            | "私達"
            | "貴方"
            | "彼等"
            | "何処"
            | "何時"
            | "何故"
            | "其れ"
            | "此れ"
            | "彼れ"
            | "為"
            | "事"
            | "時"
            | "物"
            | "所"
            | "訳"
            | "筈"
            | "程"
            | "迄"
            | "位"
            | "丈"
            | "出来る"
            | "出来"
            | "居る"
            | "居"
            | "有る"
            | "成る"
            | "無い"
            | "良い"
            | "欲しい"
            | "呉れる"
            | "貰う"
            | "上げる"
            | "仕舞う"
            | "置く"
            | "有難う"
            | "沢山"
            | "迚も"
            | "既に"
            | "様々"
            | "如何"
    )
}

fn is_functional_pos(dict: &Dictionary, lid: u16) -> bool {
    if dict.pos_class(lid).is_functional() {
        return true;
    }
    let name = dict.pos_name(lid);
    name.contains("非自立")
        || name.contains("副詞")
        || name.contains("代名詞")
        || name.contains("接続詞")
        || name.contains("感動詞")
}

fn xorshift64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn read_train_tsv(path: &str) -> Result<Vec<(String, String)>, Box<dyn std::error::Error>> {
    let text = std::fs::read_to_string(path)?;
    let mut pairs = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((reading, surface)) = line.split_once('\t') else {
            continue;
        };
        let reading = reading.trim();
        let surface = surface.trim();
        if !reading.is_empty() && !surface.is_empty() {
            pairs.push((reading.to_string(), surface.to_string()));
        }
    }
    Ok(pairs)
}

#[inline]
fn transition_cost(
    dict: &Dictionary,
    connector: &Connector,
    c_map: Option<&FxHashMap<(u16, u16), ConnState>>,
    rid: u16,
    lid: u16,
) -> f64 {
    let base = f64::from(connector.cost(dict, rid, lid));
    let delta = c_map
        .and_then(|m| m.get(&(rid, lid)))
        .map_or(0.0, |s| s.delta);
    base + delta
}

fn build_lattice(
    reading: &str,
    offsets: &[usize],
    chars: &[char],
    dict: &Dictionary,
    opts: &LatticeOptions,
    w_delta: &[f32],
) -> Vec<Vec<TrainNode>> {
    let char_len = chars.len();
    let mut nodes_at: Vec<Vec<TrainNode>> = vec![Vec::new(); char_len];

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
                let idx = t.index as usize;
                let cost = f64::from(wcost) + f64::from(w_delta[idx]);
                nodes_at[begin].push(TrainNode {
                    begin,
                    end,
                    lid: t.lid,
                    rid: t.rid,
                    entry_idx: t.index,
                    surface: t.surface.into_owned(),
                    cost,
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
            nodes_at[begin].push(TrainNode {
                begin,
                end: begin + 1,
                lid: opts.unknown_id,
                rid: opts.unknown_id,
                entry_idx: u32::MAX,
                surface: chars[begin].to_string(),
                cost: f64::from(wcost),
            });
        }
    }

    nodes_at
}

fn free_viterbi<'a>(
    nodes_at: &'a [Vec<TrainNode>],
    char_len: usize,
    dict: &Dictionary,
    connector: &Connector,
    c_map: Option<&FxHashMap<(u16, u16), ConnState>>,
) -> Option<(Vec<&'a TrainNode>, f64)> {
    let mut dp: Vec<FxHashMap<u16, FreeState>> = vec![FxHashMap::default(); char_len + 1];
    dp[0].insert(
        0,
        FreeState {
            cost: 0.0,
            prev_pos: 0,
            prev_rid: 0,
            node_pos: 0,
            node_idx: 0,
        },
    );

    for begin in 0..char_len {
        if dp[begin].is_empty() {
            continue;
        }
        let prev_states: Vec<(u16, FreeState)> =
            dp[begin].iter().map(|(&rid, &st)| (rid, st)).collect();
        for (node_idx, node) in nodes_at[begin].iter().enumerate() {
            let mut best_cost = f64::INFINITY;
            let mut best_prev_rid = 0u16;
            for &(prev_rid, prev_st) in &prev_states {
                let c = prev_st.cost
                    + transition_cost(dict, connector, c_map, prev_rid, node.lid)
                    + node.cost;
                if c < best_cost {
                    best_cost = c;
                    best_prev_rid = prev_rid;
                }
            }
            if best_cost.is_finite() {
                let entry = dp[node.end].entry(node.rid).or_insert(FreeState {
                    cost: f64::INFINITY,
                    prev_pos: 0,
                    prev_rid: 0,
                    node_pos: 0,
                    node_idx: 0,
                });
                if best_cost < entry.cost {
                    *entry = FreeState {
                        cost: best_cost,
                        prev_pos: begin,
                        prev_rid: best_prev_rid,
                        node_pos: begin,
                        node_idx,
                    };
                }
            }
        }
    }

    let (&best_rid, &best_end) = dp[char_len].iter().min_by(|(r1, s1), (r2, s2)| {
        let c1 = s1.cost + transition_cost(dict, connector, c_map, **r1, 0);
        let c2 = s2.cost + transition_cost(dict, connector, c_map, **r2, 0);
        c1.total_cmp(&c2)
    })?;
    let total_cost = best_end.cost + transition_cost(dict, connector, c_map, best_rid, 0);

    let mut path = Vec::new();
    let mut pos = char_len;
    let mut rid = best_rid;
    while pos > 0 {
        let st = dp[pos][&rid];
        path.push(&nodes_at[st.node_pos][st.node_idx]);
        pos = st.prev_pos;
        rid = st.prev_rid;
    }
    path.reverse();
    Some((path, total_cost))
}

fn forced_viterbi<'a>(
    nodes_at: &'a [Vec<TrainNode>],
    char_len: usize,
    gold_surface: &str,
    dict: &Dictionary,
    connector: &Connector,
    c_map: Option<&FxHashMap<(u16, u16), ConnState>>,
) -> Option<(Vec<&'a TrainNode>, f64)> {
    let mut dp: Vec<FxHashMap<(usize, u16), ForcedState>> =
        vec![FxHashMap::default(); char_len + 1];
    dp[0].insert(
        (0, 0),
        ForcedState {
            cost: 0.0,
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
                    + transition_cost(dict, connector, c_map, prev_rid, node.lid)
                    + node.cost;
                let entry = dp[node.end]
                    .entry((next_byte, node.rid))
                    .or_insert(ForcedState {
                        cost: f64::INFINITY,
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

    let (&(end_byte, best_rid), &best_end) = dp[char_len]
        .iter()
        .filter(|((b, _), _)| *b == gold_surface.len())
        .min_by(|((_, r1), s1), ((_, r2), s2)| {
            let c1 = s1.cost + transition_cost(dict, connector, c_map, *r1, 0);
            let c2 = s2.cost + transition_cost(dict, connector, c_map, *r2, 0);
            c1.total_cmp(&c2)
        })?;
    let total_cost = best_end.cost + transition_cost(dict, connector, c_map, best_rid, 0);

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
    Some((path, total_cost))
}

fn collect_conn_pairs(nodes: &[&TrainNode]) -> FxHashSet<(u16, u16)> {
    let mut set = FxHashSet::default();
    let mut prev_rid = 0u16;
    for n in nodes {
        set.insert((prev_rid, n.lid));
        prev_rid = n.rid;
    }
    set.insert((prev_rid, 0));
    set
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let opts = parse_args()?;
    let dict = Dictionary::open(std::path::Path::new(&opts.dict))?;
    let connector = Connector::new(&dict, PARTICLE_OMISSION_BONUS);
    let lattice_opts = LatticeOptions::for_dictionary(&dict);
    let all_pairs = read_train_tsv(&opts.train_tsv)?;
    let total_raw_pairs = all_pairs.len();
    let mut pairs: Vec<(String, String)> = all_pairs
        .into_iter()
        .filter(|(_, surface)| has_kanji(surface))
        .collect();
    let hiragana_only_skipped = total_raw_pairs - pairs.len();
    if pairs.is_empty() {
        return Err("no training pairs found after filtering pure-hiragana sentences".into());
    }

    let pos_count = dict.pos_count();
    let mut major_pos_id = vec![0u8; pos_count];
    let mut is_person_name = vec![false; pos_count];
    let mut is_functional_pos_id = vec![false; pos_count];
    let mut major_map: FxHashMap<String, u8> = FxHashMap::default();
    for id in 0..pos_count {
        let pid = id as u16;
        let name = dict.pos_name(pid);
        let major = name.split(',').next().unwrap_or("");
        let next_id = major_map.len() as u8;
        let mid = *major_map.entry(major.to_string()).or_insert(next_id);
        major_pos_id[id] = mid;
        is_person_name[id] = name.starts_with("名詞,固有名詞,人名");
        is_functional_pos_id[id] = is_functional_pos(&dict, pid);
    }

    let entry_count = dict.entry_count();
    let mut w_delta = vec![0.0f32; entry_count];
    let mut w_sum = vec![0.0f64; entry_count];
    let mut w_last = vec![0u64; entry_count];
    let mut w_updates = vec![0u32; entry_count];
    let mut entry_meta: FxHashMap<u32, (String, u16, u16, String)> = FxHashMap::default();

    let use_conn = opts.out_conn.is_some() && opts.conn_step_cap > 0.0;
    let mut c_map: Option<FxHashMap<(u16, u16), ConnState>> =
        opts.out_conn.as_ref().map(|_| FxHashMap::default());

    let mut step = 0u64;
    let mut oov_skipped = 0usize;
    let mut ortho_spans_skipped = 0usize;
    let mut updates_applied = 0usize;

    for epoch in 0..opts.epochs {
        let mut rng = 0x9E37_79B9_7F4A_7C15u64 ^ ((epoch as u64).wrapping_add(1) * 0xBF58_476D_1CE4_E5B9);
        for i in (1..pairs.len()).rev() {
            let j = (xorshift64(&mut rng) as usize) % (i + 1);
            pairs.swap(i, j);
        }

        let mut epoch_updates = 0usize;
        for (reading, gold_surface) in &pairs {
            let chars: Vec<char> = reading.chars().collect();
            if chars.is_empty() {
                continue;
            }
            let mut offsets: Vec<usize> = reading.char_indices().map(|(b, _)| b).collect();
            offsets.push(reading.len());
            let char_len = chars.len();

            let nodes_at = build_lattice(reading, &offsets, &chars, &dict, &lattice_opts, &w_delta);
            let Some((pred_nodes, pred_cost)) =
                free_viterbi(&nodes_at, char_len, &dict, &connector, c_map.as_ref())
            else {
                oov_skipped += 1;
                continue;
            };

            let pred_surface: String = pred_nodes.iter().map(|n| n.surface.as_str()).collect();
            if pred_surface == *gold_surface {
                step += 1;
                continue;
            }

            let Some((gold_nodes, gold_cost)) = forced_viterbi(
                &nodes_at,
                char_len,
                gold_surface,
                &dict,
                &connector,
                c_map.as_ref(),
            ) else {
                oov_skipped += 1;
                continue;
            };

            // Align pred_nodes and gold_nodes by char spans to find maximal mismatched spans.
            let mut gold_set: FxHashSet<u32> = FxHashSet::default();
            let mut pred_set: FxHashSet<u32> = FxHashSet::default();
            let mut pi = 0usize;
            let mut gi = 0usize;
            while pi < pred_nodes.len() && gi < gold_nodes.len() {
                let pn = pred_nodes[pi];
                let gn = gold_nodes[gi];
                if pn.begin == gn.begin
                    && pn.end == gn.end
                    && pn.entry_idx == gn.entry_idx
                    && pn.surface == gn.surface
                {
                    pi += 1;
                    gi += 1;
                    continue;
                }

                let p_start = pi;
                let g_start = gi;
                let mut p_end = pn.end;
                let mut g_end = gn.end;
                pi += 1;
                gi += 1;
                while p_end != g_end {
                    if p_end < g_end {
                        p_end = pred_nodes[pi].end;
                        pi += 1;
                    } else {
                        g_end = gold_nodes[gi].end;
                        gi += 1;
                    }
                }

                let pred_span = &pred_nodes[p_start..pi];
                let gold_span = &gold_nodes[g_start..gi];
                if pred_span
                    .iter()
                    .chain(gold_span.iter())
                    .any(|n| {
                        is_person_name.get(n.lid as usize).copied().unwrap_or(false)
                            || is_person_name.get(n.rid as usize).copied().unwrap_or(false)
                    })
                {
                    ortho_spans_skipped += 1;
                    continue;
                }

                let pred_str: String = pred_span.iter().map(|n| n.surface.as_str()).collect();
                let gold_str: String = gold_span.iter().map(|n| n.surface.as_str()).collect();

                if is_tanaka_kanji_mixed(&pred_str, &gold_str) {
                    ortho_spans_skipped += 1;
                    continue;
                }

                if is_pure_hiragana(&pred_str)
                    && (is_tanaka_kanji_functional(&gold_str)
                        || pred_span.iter().all(|n| {
                            is_functional_pos_id
                                .get(n.lid as usize)
                                .copied()
                                .unwrap_or(false)
                        }))
                {
                    ortho_spans_skipped += 1;
                    continue;
                }

                if is_pure_hiragana(&gold_str)
                    && !has_katakana(&pred_str)
                    && !pred_span.is_empty()
                    && !gold_span.is_empty()
                    && major_pos_id.get(pred_span[0].lid as usize)
                        == major_pos_id.get(gold_span[0].lid as usize)
                {
                    ortho_spans_skipped += 1;
                    continue;
                }

                for n in gold_span {
                    if n.entry_idx != u32::MAX
                        && !is_person_name.get(n.lid as usize).copied().unwrap_or(false)
                        && !is_person_name.get(n.rid as usize).copied().unwrap_or(false)
                    {
                        gold_set.insert(n.entry_idx);
                        entry_meta.entry(n.entry_idx).or_insert_with(|| {
                            (
                                reading[offsets[n.begin]..offsets[n.end]].to_string(),
                                n.lid,
                                n.rid,
                                n.surface.clone(),
                            )
                        });
                    }
                }
                for n in pred_span {
                    if n.entry_idx != u32::MAX
                        && !is_person_name.get(n.lid as usize).copied().unwrap_or(false)
                        && !is_person_name.get(n.rid as usize).copied().unwrap_or(false)
                    {
                        pred_set.insert(n.entry_idx);
                        entry_meta.entry(n.entry_idx).or_insert_with(|| {
                            (
                                reading[offsets[n.begin]..offsets[n.end]].to_string(),
                                n.lid,
                                n.rid,
                                n.surface.clone(),
                            )
                        });
                    }
                }
            }

            let gold_only: Vec<u32> = gold_set.difference(&pred_set).copied().collect();
            let pred_only: Vec<u32> = pred_set.difference(&gold_set).copied().collect();
            if gold_only.is_empty() && pred_only.is_empty() {
                step += 1;
                continue;
            }

            let (gold_conn_only, pred_conn_only) = if use_conn {
                let gc = collect_conn_pairs(&gold_nodes);
                let pc = collect_conn_pairs(&pred_nodes);
                let g_only: Vec<(u16, u16)> = gc.difference(&pc).copied().collect();
                let p_only: Vec<(u16, u16)> = pc.difference(&gc).copied().collect();
                (g_only, p_only)
            } else {
                (Vec::new(), Vec::new())
            };

            let loss = (gold_cost - pred_cost).max(0.0) + opts.margin;
            let mut denom = (gold_only.len() + pred_only.len()) as f64;
            if use_conn {
                denom += (gold_conn_only.len() + pred_conn_only.len()) as f64;
            }
            let tau = (loss / denom.max(1.0)).min(opts.step_cap);

            for idx in gold_only {
                let i = idx as usize;
                w_sum[i] += f64::from(w_delta[i]) * (step - w_last[i]) as f64;
                w_last[i] = step;
                w_delta[i] = (w_delta[i] - tau as f32)
                    .clamp(-opts.max_word_delta, opts.max_word_delta);
                w_updates[i] += 1;
            }
            for idx in pred_only {
                let i = idx as usize;
                w_sum[i] += f64::from(w_delta[i]) * (step - w_last[i]) as f64;
                w_last[i] = step;
                w_delta[i] = (w_delta[i] + tau as f32)
                    .clamp(-opts.max_word_delta, opts.max_word_delta);
                w_updates[i] += 1;
            }

            if let Some(cmap) = c_map.as_mut()
                && use_conn
            {
                let tau_c = (tau * 0.25).min(opts.conn_step_cap);
                for pair in gold_conn_only {
                    let st = cmap.entry(pair).or_default();
                    st.sum += st.delta * (step - st.last) as f64;
                    st.last = step;
                    st.delta = (st.delta - tau_c).clamp(-opts.max_conn_delta, opts.max_conn_delta);
                    st.updates += 1;
                }
                for pair in pred_conn_only {
                    let st = cmap.entry(pair).or_default();
                    st.sum += st.delta * (step - st.last) as f64;
                    st.last = step;
                    st.delta = (st.delta + tau_c).clamp(-opts.max_conn_delta, opts.max_conn_delta);
                    st.updates += 1;
                }
            }

            step += 1;
            updates_applied += 1;
            epoch_updates += 1;
        }
        if opts.l2_decay < 1.0 {
            for &idx in entry_meta.keys() {
                let i = idx as usize;
                w_sum[i] += f64::from(w_delta[i]) * (step - w_last[i]) as f64;
                w_last[i] = step;
                w_delta[i] *= opts.l2_decay;
            }
            if let Some(cmap) = c_map.as_mut() {
                let decay = f64::from(opts.l2_decay);
                for st in cmap.values_mut() {
                    st.sum += st.delta * (step - st.last) as f64;
                    st.last = step;
                    st.delta *= decay;
                }
            }
        }
        eprintln!(
            "epoch {}/{}: {} updates, total steps={}, oov_skipped={}, ortho_spans_skipped={}",
            epoch + 1,
            opts.epochs,
            epoch_updates,
            step,
            oov_skipped,
            ortho_spans_skipped
        );
    }

    let total_steps = step.max(1);
    let mut exported_words: Vec<(String, u16, u16, String, i32, u32)> = Vec::new();
    for (&idx, (reading, lid, rid, surface)) in &entry_meta {
        let i = idx as usize;
        if w_updates[i] < opts.min_updates {
            continue;
        }
        let avg = (w_sum[i] + f64::from(w_delta[i]) * (total_steps - w_last[i]) as f64)
            / total_steps as f64;
        if avg.abs() < opts.min_abs_delta {
            continue;
        }
        let rounded = avg.round() as i32;
        if rounded != 0 {
            exported_words.push((
                reading.clone(),
                *lid,
                *rid,
                surface.clone(),
                rounded,
                w_updates[i],
            ));
        }
    }

    exported_words.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.3.cmp(&b.3))
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });

    {
        let mut w = BufWriter::new(File::create(&opts.out_word)?);
        for (reading, lid, rid, surface, delta, _) in &exported_words {
            writeln!(w, "{reading}\t{lid}\t{rid}\t{surface}\t{delta}")?;
        }
        w.flush()?;
    }

    let mut exported_conn_count = 0usize;
    if let (Some(out_conn_path), Some(cmap)) = (&opts.out_conn, c_map.as_ref()) {
        let mut exported_conn: Vec<(u16, u16, i32)> = Vec::new();
        for (&(rid, lid), st) in cmap {
            if st.updates < opts.min_updates {
                continue;
            }
            let avg = (st.sum + st.delta * (total_steps - st.last) as f64) / total_steps as f64;
            if avg.abs() < opts.min_abs_delta {
                continue;
            }
            let rounded = avg.round() as i32;
            if rounded != 0 {
                exported_conn.push((rid, lid, rounded));
            }
        }
        exported_conn.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        exported_conn_count = exported_conn.len();
        let mut w = BufWriter::new(File::create(out_conn_path)?);
        for (rid, lid, delta) in &exported_conn {
            writeln!(w, "{rid}\t{lid}\t{delta}")?;
        }
        w.flush()?;
    }

    println!(
        "summary: epochs={} kept_pairs={} hiragana_only_skipped={} total_steps={} updates_applied={} oov_skipped={} ortho_spans_skipped={} exported_word_deltas={} exported_conn_deltas={}",
        opts.epochs,
        pairs.len(),
        hiragana_only_skipped,
        step,
        updates_applied,
        oov_skipped,
        ortho_spans_skipped,
        exported_words.len(),
        exported_conn_count
    );

    if opts.top_print > 0 && !exported_words.is_empty() {
        let mut by_delta: Vec<&(String, u16, u16, String, i32, u32)> =
            exported_words.iter().collect();
        by_delta.sort_by(|a, b| a.4.cmp(&b.4).then_with(|| a.0.cmp(&b.0)));

        println!("\n--- Top {} most negative (boosted) ---", opts.top_print);
        for (reading, lid, rid, surface, delta, upd) in by_delta.iter().take(opts.top_print) {
            println!("{delta:>6}  ({upd:>4}x)  {reading}\t{surface}\tlid={lid} rid={rid}");
        }

        println!("\n--- Top {} most positive (penalized) ---", opts.top_print);
        for (reading, lid, rid, surface, delta, upd) in by_delta.iter().rev().take(opts.top_print) {
            println!("{delta:>6}  ({upd:>4}x)  {reading}\t{surface}\tlid={lid} rid={rid}");
        }
    }

    Ok(())
}
