//! Opens S1 (3 variants), S3 (mode HUD), and S4 (prediction) side-by-side in
//! non-activating pop-up windows.
//!
//! Usage:
//!   cargo run -p ime-ui --example demo -- [--en] [reading]

use gpui::{
    App, Bounds, Pixels, WindowBounds, WindowKind, WindowOptions, point, prelude::*, px, size,
};
use ime_core::{CandidateSource, Engine, EngineConfig};
use ime_ui::{
    application,
    candidate_window::CandidateWindow,
    mode_hud::ModeHud,
    model::{CandidateItem, CandidateList, InputMode, PredictionList},
    prediction::PredictionWindow,
    strings::{Annotation, Locale},
    theme::{
        FOOTER_HEIGHT, HUD_SIZE, PANEL_MAX_WIDTH, PANEL_MIN_WIDTH, PANEL_PADDING,
        PREDICTION_HEADER_HEIGHT, PREDICTION_MAX_WIDTH, ROW_HEIGHT,
    },
};

fn parse_args() -> (Locale, Option<String>) {
    let mut locale = Locale::Ja;
    let mut reading = None;
    for arg in std::env::args().skip(1) {
        if arg == "--en" {
            locale = Locale::En;
        } else if !arg.starts_with("--") && reading.is_none() {
            reading = Some(arg);
        }
    }
    (locale, reading)
}

fn load_engine_candidates(reading: &str) -> Option<Vec<CandidateItem>> {
    let dic_path =
        std::env::var("REMOZC_DIC").unwrap_or_else(|_| "data/mozc/remozc.dic".to_string());
    let engine = Engine::open(std::path::Path::new(&dic_path), EngineConfig::default()).ok()?;
    let conv = engine.convert(reading);
    if conv.candidates.is_empty() {
        return None;
    }
    let items = conv
        .candidates
        .into_iter()
        .map(|c| {
            let ann = match c.source {
                CandidateSource::HalfWidthKatakana | CandidateSource::HalfWidth => {
                    Some(Annotation::HalfWidth)
                }
                CandidateSource::FullWidth => Some(Annotation::FullWidth),
                CandidateSource::Date => Some(Annotation::Date),
                _ => None,
            };
            CandidateItem::new(c.surface, ann)
        })
        .collect();
    Some(items)
}

fn sample_paged_candidates() -> Vec<CandidateItem> {
    let mut items = vec![
        CandidateItem::new("記者", None),
        CandidateItem::new("汽車", None),
        CandidateItem::new("帰社", None),
        CandidateItem::new("貴社", Some(Annotation::Company)),
        CandidateItem::new("喜捨", None),
        CandidateItem::new("騎射", None),
        CandidateItem::new("キシャ", None),
        CandidateItem::new("きしゃ", None),
        CandidateItem::new("ｷｼｬ", Some(Annotation::HalfWidth)),
    ];
    for i in 10..=27 {
        items.push(CandidateItem::new(format!("候補{i}"), None));
    }
    items
}

fn candidate_window_height(list: &CandidateList) -> Pixels {
    let rows = list.page_items().len() as f32;
    let footer = if list.show_footer() {
        FOOTER_HEIGHT + PANEL_PADDING + 1.0
    } else {
        0.0
    };
    px(PANEL_PADDING * 2.0 + 2.0 + rows * ROW_HEIGHT + footer)
}

fn prediction_window_height(list: &PredictionList) -> Pixels {
    let rows = list.items().len() as f32;
    px(PANEL_PADDING * 2.0 + 2.0 + PREDICTION_HEADER_HEIGHT + 3.0 + rows * ROW_HEIGHT)
}

fn popup_options(x: f32, y: f32, w: Pixels, h: Pixels) -> WindowOptions {
    let bounds = Bounds::new(point(px(x), px(y)), size(w, h));
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: None,
        focus: false,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        ..Default::default()
    }
}

fn main() {
    let (locale, reading) = parse_args();
    let s1_paged_items = reading
        .as_deref()
        .and_then(load_engine_candidates)
        .unwrap_or_else(sample_paged_candidates);

    application().run(move |cx: &mut App| {
        // S1-1: Standard / paged candidates
        let paged_list = CandidateList::new(s1_paged_items);
        let h1 = candidate_window_height(&paged_list);
        cx.open_window(popup_options(60.0, 100.0, px(280.0), h1), move |_, cx| {
            cx.new(|_| CandidateWindow::new(paged_list, locale))
        })
        .detach_and_log_err(cx);

        // S1-2: Single candidate ("ぬ")
        let single_list = CandidateList::new(vec![CandidateItem::new("ぬ", None)]);
        let h2 = candidate_window_height(&single_list);
        cx.open_window(
            popup_options(360.0, 100.0, px(PANEL_MIN_WIDTH), h2),
            move |_, cx| cx.new(|_| CandidateWindow::new(single_list, locale)),
        )
        .detach_and_log_err(cx);

        // S1-3: Long candidates (ellipsis at 420px)
        let long_list = CandidateList::new(vec![
            CandidateItem::new("プレストーリーウルトラビースト", None),
            CandidateItem::new(
                "国際連合教育科学文化機関憲章第一条に基づく",
                Some(Annotation::ProperNoun),
            ),
            CandidateItem::new("10000", None),
            CandidateItem::new("１００００", Some(Annotation::FullWidth)),
        ]);
        let h3 = candidate_window_height(&long_list);
        cx.open_window(
            popup_options(600.0, 100.0, px(PANEL_MAX_WIDTH), h3),
            move |_, cx| cx.new(|_| CandidateWindow::new(long_list, locale)),
        )
        .detach_and_log_err(cx);

        // S3: Input-mode HUD
        cx.open_window(
            popup_options(60.0, 420.0, px(HUD_SIZE), px(HUD_SIZE)),
            move |_, cx| cx.new(|_| ModeHud::new(InputMode::Hiragana, locale)),
        )
        .detach_and_log_err(cx);

        // S4: Prediction window
        let pred_list = PredictionList::new(vec![
            CandidateItem::new("今日はいい天気ですね", None),
            CandidateItem::new("2026/12/11", Some(Annotation::Date)),
            CandidateItem::new("令和8年12月11日", None),
            CandidateItem::new("よろしくお願いいたします", None),
        ]);
        let h4 = prediction_window_height(&pred_list);
        cx.open_window(
            popup_options(140.0, 420.0, px(PREDICTION_MAX_WIDTH), h4),
            move |_, cx| cx.new(|_| PredictionWindow::new(pred_list, locale)),
        )
        .detach_and_log_err(cx);
    });
}
