//! GPUI view for the compact input-mode HUD (S3).

use gpui::{Context, FontWeight, Window, div, prelude::*, px};

use crate::{
    model::InputMode,
    strings::Locale,
    theme::{FONT_SIZE_HUD, HUD_SIZE, RADIUS_XL, Theme},
};

/// Renders the 48x48 input-mode indicator badge.
pub struct ModeHud {
    mode: InputMode,
    locale: Locale,
}

impl ModeHud {
    pub fn new(mode: InputMode, locale: Locale) -> Self {
        Self { mode, locale }
    }

    pub fn mode(&self) -> InputMode {
        self.mode
    }

    pub fn set_mode(&mut self, mode: InputMode) {
        self.mode = mode;
    }

    pub fn locale(&self) -> Locale {
        self.locale
    }
}

impl Render for ModeHud {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::for_appearance(window.appearance());
        div()
            .size(px(HUD_SIZE))
            .bg(theme.surface)
            .border_1()
            .border_color(theme.border)
            .rounded(px(RADIUS_XL))
            .shadow_lg()
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(FONT_SIZE_HUD))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.text)
            .child(self.mode.symbol())
    }
}
