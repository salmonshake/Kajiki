//! ReMozc's UI helper: draws the candidate window, the prediction list and the
//! input-mode HUD for ime-bridge.
//!
//! Usage: `remozc-candidates <socket path>`. The bridge listens on the socket;
//! this process connects, reads `ToUi` frames and writes `FromUi` frames back
//! (candidate clicks). A reader thread forwards frames to GPUI's main thread
//! through a futures channel. The process quits when it cannot reach the
//! bridge for a while, so it never outlives the input method.

use std::cell::{Cell, RefCell};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::channel::mpsc::{UnboundedSender, unbounded};
use gpui::{
    AnyView, App, AsyncApp, Bounds, Entity, Pixels, Point, Size, WindowBounds, WindowHandle,
    WindowKind, WindowOptions, div, point, prelude::*, px, size,
};
use ime_protocol::{FromUi, ToUi, read_frame, write_frame};
use ime_ui::candidate_window::CandidateWindow;
use ime_ui::mode_hud::ModeHud;
use ime_ui::model::{CandidateItem, CandidateList, InputMode, PredictionList};
use ime_ui::placement::{panel_width, place_panel, prediction_panel_width};
use ime_ui::prediction::PredictionWindow;
use ime_ui::strings::{Annotation, Locale};
use ime_ui::theme::{
    ANNOTATION_GAP, ANNOTATION_MAX_WIDTH, FONT_SIZE_MD, FONT_SIZE_XS, FOOTER_HEIGHT, HUD_SIZE,
    INDEX_GAP, INDEX_WIDTH, PANEL_PADDING, PREDICTION_HEADER_HEIGHT, ROW_HEIGHT, ROW_PADDING_X,
};
use ime_ui::{application, panel};

/// How long to keep retrying the socket before giving up.
const CONNECT_PATIENCE: Duration = Duration::from_secs(15);
const RETRY_INTERVAL: Duration = Duration::from_millis(250);
const HUD_DURATION: Duration = Duration::from_millis(1000);

enum Event {
    Connected(UnixStream),
    Message(ToUi),
    GiveUp,
}

/// Connects to the bridge and forwards every frame; reconnects after a drop.
fn reader_thread(path: PathBuf, tx: UnboundedSender<Event>) {
    let mut waited = Duration::ZERO;
    loop {
        match UnixStream::connect(&path) {
            Ok(stream) => {
                waited = Duration::ZERO;
                let Ok(writer) = stream.try_clone() else {
                    continue;
                };
                if tx.unbounded_send(Event::Connected(writer)).is_err() {
                    return;
                }
                let mut reader = stream;
                while let Ok(Some(msg)) = read_frame::<_, ToUi>(&mut reader) {
                    if tx.unbounded_send(Event::Message(msg)).is_err() {
                        return;
                    }
                }
                // The bridge went away: hide everything while we try again.
                let _ = tx.unbounded_send(Event::Message(ToUi::Hide));
            }
            Err(_) => {
                if waited >= CONNECT_PATIENCE {
                    let _ = tx.unbounded_send(Event::GiveUp);
                    return;
                }
                std::thread::sleep(RETRY_INTERVAL);
                waited += RETRY_INTERVAL;
            }
        }
    }
}

fn locale(l: ime_protocol::Locale) -> Locale {
    match l {
        ime_protocol::Locale::Ja => Locale::Ja,
        ime_protocol::Locale::En => Locale::En,
    }
}

fn input_mode(m: ime_protocol::InputMode) -> InputMode {
    use ime_protocol::InputMode as P;
    match m {
        P::Hiragana => InputMode::Hiragana,
        P::FullWidthKatakana => InputMode::FullWidthKatakana,
        P::HalfWidthAlphanumeric => InputMode::HalfWidthAlphanumeric,
        P::FullWidthAlphanumeric => InputMode::FullWidthAlphanumeric,
        P::HalfWidthKatakana => InputMode::HalfWidthKatakana,
    }
}

fn item(i: ime_protocol::Item) -> CandidateItem {
    use ime_protocol::Annotation as P;
    let annotation = i.annotation.map(|a| match a {
        P::FullWidth => Annotation::FullWidth,
        P::HalfWidth => Annotation::HalfWidth,
        P::PlatformDependent => Annotation::PlatformDependent,
        P::OldKanji => Annotation::OldKanji,
        P::Name => Annotation::Name,
        P::Company => Annotation::Company,
        P::ProperNoun => Annotation::ProperNoun,
        P::Date => Annotation::Date,
        P::Other(s) => Annotation::Other(s.into()),
    });
    CandidateItem::new(i.text, annotation)
}

fn bounds(r: ime_protocol::Rect) -> Bounds<Pixels> {
    Bounds::new(
        point(px(r.x as f32), px(r.y as f32)),
        size(px(r.width as f32), px(r.height.max(1.0) as f32)),
    )
}

/// Rough advance width of `text`: full-width glyphs are one em, ASCII and
/// half-width kana about half. Good enough to size the panel; text that is a
/// little wider is cut with an ellipsis by the view.
fn text_width(text: &str, font_size: f32) -> f32 {
    text.chars()
        .map(|c| {
            if c.is_ascii() || ('\u{FF61}'..='\u{FF9F}').contains(&c) {
                font_size * 0.6
            } else {
                font_size
            }
        })
        .sum()
}

fn row_width(item: &CandidateItem, locale: Locale) -> Pixels {
    let annotation = item.annotation.as_ref().map_or(0.0, |a| {
        ANNOTATION_GAP + text_width(&a.label(locale), FONT_SIZE_XS).min(ANNOTATION_MAX_WIDTH)
    });
    px(PANEL_PADDING * 2.0
        + 2.0
        + ROW_PADDING_X * 2.0
        + INDEX_WIDTH
        + INDEX_GAP
        + text_width(&item.text, FONT_SIZE_MD)
        + annotation)
}

fn candidate_size(list: &CandidateList, locale: Locale) -> Size<Pixels> {
    let rows = list.page_items().len() as f32;
    let footer = if list.show_footer() {
        FOOTER_HEIGHT + PANEL_PADDING + 1.0
    } else {
        0.0
    };
    let width = panel_width(list.page_items().iter().map(|i| row_width(i, locale)));
    size(
        width,
        px(PANEL_PADDING * 2.0 + 2.0 + rows * ROW_HEIGHT + footer),
    )
}

fn prediction_size(list: &PredictionList, locale: Locale) -> Size<Pixels> {
    let rows = list.items().len() as f32;
    let width = prediction_panel_width(list.items().iter().map(|i| row_width(i, locale)));
    size(
        width,
        px(PANEL_PADDING * 2.0 + 2.0 + PREDICTION_HEADER_HEIGHT + 3.0 + rows * ROW_HEIGHT),
    )
}

/// The usable area of the screen showing `anchor`.
fn visible_area(anchor: Bounds<Pixels>) -> Bounds<Pixels> {
    panel::visible_area_for(&panel::screen_areas(), anchor).unwrap_or(anchor)
}

/// Whether to print show/frame latencies to stderr (`REMOZC_UI_TRACE=1`).
fn tracing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("REMOZC_UI_TRACE").is_some())
}

/// Moves the panel to `origin`, shows it, and (when tracing) reports how long
/// after `start` it was shown and drawn.
fn show(window: &mut gpui::Window, origin: Point<Pixels>, start: Instant) {
    panel::show_top_left(window, origin);
    if tracing() {
        let shown = start.elapsed();
        window.on_next_frame(move |window, _| {
            eprintln!(
                "trace: shown {shown:?} drawn {:?} viewport {:?} drawable {:?}",
                start.elapsed(),
                window.viewport_size(),
                panel::drawable_size(window)
            );
        });
    }
}

/// Resizes `window` through GPUI if needed, then moves it to `origin` and
/// shows it. GPUI applies a resize on its foreground executor, so the move is
/// queued behind it: AppKit keeps the bottom-left corner on resize, and moving
/// first would leave the panel shifted. Without a resize the panel is shown
/// right away.
fn present<V: 'static>(
    window: &mut gpui::Window,
    cx: &mut gpui::Context<V>,
    panel_size: Size<Pixels>,
    origin: Point<Pixels>,
) {
    let start = Instant::now();
    if window.viewport_size() == panel_size {
        show(window, origin, start);
        return;
    }
    window.resize(panel_size);
    cx.spawn_in(window, async move |_, cx| {
        let _ = cx.update(|window, _| show(window, origin, start));
    })
    .detach();
}

fn offscreen_options(w: f32, h: f32) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(-20000.0), px(-20000.0)),
            size(px(w), px(h)),
        ))),
        titlebar: None,
        focus: false,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        // This app never becomes active, so GPUI's default ~30 fps cap for
        // inactive windows would apply to every update. Draw at full rate.
        inactive_frame_interval: None,
        low_power_frame_interval: None,
        ..Default::default()
    }
}

/// Which view the panel window shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shown {
    Nothing,
    Candidates,
    Prediction,
    Hud,
}

/// The one pop-up window. The candidate list, the prediction list and the
/// mode HUD are never needed at the same time, so they share a window (each
/// window costs its own Metal drawables and GPUI frame state).
struct Panel {
    candidates: Entity<CandidateWindow>,
    prediction: Entity<PredictionWindow>,
    hud: Entity<ModeHud>,
    shown: Shown,
}

impl Render for Panel {
    fn render(&mut self, _window: &mut gpui::Window, _cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let view: Option<AnyView> = match self.shown {
            Shown::Nothing => None,
            Shown::Candidates => Some(self.candidates.clone().into()),
            Shown::Prediction => Some(self.prediction.clone().into()),
            Shown::Hud => Some(self.hud.clone().into()),
        };
        div().size_full().children(view)
    }
}

struct Panels {
    window: WindowHandle<Panel>,
    /// The bridge connection, for click reports.
    writer: Rc<RefCell<Option<UnixStream>>>,
    /// Bumped on every HUD show, so only the latest timer hides it.
    hud_generation: Rc<Cell<u64>>,
}

impl Panels {
    fn hide(&self, cx: &mut AsyncApp) {
        let _ = self.window.update(cx, |panel, window, cx| {
            panel.shown = Shown::Nothing;
            panel::hide(window);
            cx.notify();
        });
    }

    fn handle(&self, msg: ToUi, cx: &mut AsyncApp) {
        match msg {
            ToUi::Candidates { anchor, items, selected, locale: l } => {
                let l = locale(l);
                let mut list = CandidateList::new(items.into_iter().map(item).collect());
                list.select(selected);
                let panel_size = candidate_size(&list, l);
                let anchor = bounds(anchor);
                let origin: Point<Pixels> = place_panel(anchor, panel_size, visible_area(anchor));
                let writer = self.writer.clone();
                let _ = self.window.update(cx, |panel, window, cx| {
                    panel.candidates.update(cx, |view, cx| {
                        *view = CandidateWindow::new(list, l).on_select(move |index| {
                            if let Some(stream) = writer.borrow_mut().as_mut() {
                                let _ = write_frame(stream, &FromUi::CandidateClicked { index });
                            }
                        });
                        cx.notify();
                    });
                    panel.shown = Shown::Candidates;
                    present(window, cx, panel_size, origin);
                    cx.notify();
                });
            }
            ToUi::Prediction { anchor, items, selected, locale: l } => {
                let l = locale(l);
                let mut list = PredictionList::new(items.into_iter().map(item).collect());
                if let Some(i) = selected {
                    list.select(i);
                }
                let panel_size = prediction_size(&list, l);
                let anchor = bounds(anchor);
                let origin = place_panel(anchor, panel_size, visible_area(anchor));
                let _ = self.window.update(cx, |panel, window, cx| {
                    panel.prediction.update(cx, |view, cx| {
                        *view = PredictionWindow::new(list, l);
                        cx.notify();
                    });
                    panel.shown = Shown::Prediction;
                    present(window, cx, panel_size, origin);
                    cx.notify();
                });
            }
            ToUi::ModeHud { anchor, mode } => {
                let panel_size = size(px(HUD_SIZE), px(HUD_SIZE));
                let anchor = bounds(anchor);
                let origin = place_panel(anchor, panel_size, visible_area(anchor));
                let _ = self.window.update(cx, |panel, window, cx| {
                    panel.hud.update(cx, |view, cx| {
                        view.set_mode(input_mode(mode));
                        cx.notify();
                    });
                    panel.shown = Shown::Hud;
                    present(window, cx, panel_size, origin);
                    cx.notify();
                });
                let generation = self.hud_generation.get() + 1;
                self.hud_generation.set(generation);
                let current = self.hud_generation.clone();
                let handle = self.window;
                cx.spawn(async move |cx: &mut AsyncApp| {
                    cx.background_executor().timer(HUD_DURATION).await;
                    if current.get() == generation {
                        let _ = handle.update(cx, |panel, window, cx| {
                            if panel.shown == Shown::Hud {
                                panel.shown = Shown::Nothing;
                                panel::hide(window);
                                cx.notify();
                            }
                        });
                    }
                })
                .detach();
            }
            ToUi::Hide => self.hide(cx),
        }
    }
}

fn main() {
    let Some(path) = std::env::args_os().nth(1).map(PathBuf::from) else {
        eprintln!("usage: remozc-candidates <socket path>");
        std::process::exit(2);
    };
    let (tx, mut rx) = unbounded::<Event>();
    std::thread::spawn(move || reader_thread(path, tx));

    application().run(move |cx: &mut App| {
        let window = cx.open_window(offscreen_options(HUD_SIZE, HUD_SIZE), |_, cx| {
            let candidates = cx.new(|_| CandidateWindow::new(CandidateList::new(Vec::new()), Locale::Ja));
            let prediction = cx.new(|_| PredictionWindow::new(PredictionList::new(Vec::new()), Locale::Ja));
            let hud = cx.new(|_| ModeHud::new(InputMode::Hiragana, Locale::Ja));
            cx.new(|_| Panel { candidates, prediction, hud, shown: Shown::Nothing })
        });
        cx.spawn(async move |cx: &mut AsyncApp| {
            let Ok(window) = window.await else {
                cx.update(|cx| cx.quit());
                return;
            };
            let panels = Panels {
                window,
                writer: Rc::new(RefCell::new(None)),
                hud_generation: Rc::new(Cell::new(0)),
            };
            panels.hide(cx);
            while let Some(event) = rx.next().await {
                match event {
                    Event::Connected(stream) => *panels.writer.borrow_mut() = Some(stream),
                    Event::Message(msg) => panels.handle(msg, cx),
                    Event::GiveUp => break,
                }
            }
            cx.update(|cx| cx.quit());
        })
        .detach();
    });
}
