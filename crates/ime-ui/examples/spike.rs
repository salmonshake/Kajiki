//! Opens one non-activating pop-up panel to check that GPUI builds and draws.

use gpui::{
    App, Bounds, Context, Window, WindowBounds, WindowKind, WindowOptions, div, point, prelude::*,
    px, rgb, size,
};

struct Spike;

impl Render for Spike {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(rgb(0xffffff))
            .rounded(px(10.0))
            .p(px(4.0))
            .text_size(px(14.0))
            .text_color(rgb(0x1d1d1f))
            .child("1 記者")
            .child("2 汽車")
    }
}

fn main() {
    gpui_platform::application().run(|cx: &mut App| {
        let bounds = Bounds::new(point(px(200.0), px(200.0)), size(px(220.0), px(64.0)));
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: None,
                focus: false,
                show: true,
                kind: WindowKind::PopUp,
                is_movable: false,
                ..Default::default()
            },
            |_, cx| cx.new(|_| Spike),
        )
        .detach_and_log_err(cx);
    });
}
