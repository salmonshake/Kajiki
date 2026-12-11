//! GPUI view for the pre-conversion prediction window (S4).

use std::rc::Rc;

use gpui::{Context, MouseButton, Window, div, prelude::*, px};

use crate::{
    model::PredictionList,
    strings::{self, Locale},
    theme::{
        ANNOTATION_GAP, ANNOTATION_MAX_WIDTH, FONT_SIZE_MD, FONT_SIZE_XS, PANEL_PADDING,
        PREDICTION_HEADER_HEIGHT, RADIUS_LG, RADIUS_MD, ROW_HEIGHT, ROW_PADDING_X,
        ROW_PADDING_Y, Theme,
    },
};

type SelectCallback = Rc<dyn Fn(usize)>;

/// Renders the pre-conversion prediction list (up to 5 rows, no index column).
pub struct PredictionWindow {
    list: PredictionList,
    locale: Locale,
    on_select: Option<SelectCallback>,
}

impl PredictionWindow {
    pub fn new(list: PredictionList, locale: Locale) -> Self {
        Self {
            list,
            locale,
            on_select: None,
        }
    }

    pub fn on_select(mut self, cb: impl Fn(usize) + 'static) -> Self {
        self.on_select = Some(Rc::new(cb));
        self
    }

    pub fn list(&self) -> &PredictionList {
        &self.list
    }

    pub fn list_mut(&mut self) -> &mut PredictionList {
        &mut self.list
    }
}

impl Render for PredictionWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::for_appearance(window.appearance());
        if self.list.is_empty() {
            return div();
        }

        let selected_idx = self.list.selected();
        let hint = if selected_idx.is_some() {
            strings::prediction_hint_selected(self.locale)
        } else {
            strings::prediction_hint_unselected(self.locale)
        };

        let header = div()
            .w_full()
            .h(px(PREDICTION_HEADER_HEIGHT))
            .px(px(ROW_PADDING_X))
            .mb(px(2.0))
            .border_b_1()
            .border_color(theme.divider)
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .text_size(px(FONT_SIZE_XS))
            .text_color(theme.text_muted)
            .child(strings::prediction_title(self.locale))
            .child(hint);

        let mut list_col = div().flex().flex_col();
        for (idx, item) in self.list.items().iter().enumerate() {
            let is_selected = selected_idx == Some(idx);
            let mut row = div()
                .w_full()
                .h(px(ROW_HEIGHT))
                .px(px(ROW_PADDING_X))
                .py(px(ROW_PADDING_Y))
                .rounded(px(RADIUS_MD))
                .flex()
                .flex_row()
                .items_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _ev, _window, cx| {
                        this.list.select(idx);
                        if let Some(cb) = &this.on_select {
                            cb(idx);
                        }
                        cx.notify();
                    }),
                );

            row = if is_selected {
                row.bg(theme.primary).text_color(theme.on_primary)
            } else {
                row.text_color(theme.text)
                    .hover(|s| s.bg(theme.surface_hover))
            };

            row = row.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(FONT_SIZE_MD))
                    .child(item.text.clone()),
            );

            if let Some(ann) = &item.annotation {
                row = row.child(
                    div()
                        .flex_shrink_0()
                        .ml(px(ANNOTATION_GAP))
                        .max_w(px(ANNOTATION_MAX_WIDTH))
                        .truncate()
                        .text_size(px(FONT_SIZE_XS))
                        .text_color(if is_selected {
                            theme.on_primary
                        } else {
                            theme.text_muted
                        })
                        .child(ann.label(self.locale)),
                );
            }

            list_col = list_col.child(row);
        }

        div()
            .w_full()
            .bg(theme.surface_subtle)
            .border_1()
            .border_color(theme.border)
            .rounded(px(RADIUS_LG))
            .p(px(PANEL_PADDING))
            .shadow_lg()
            .flex()
            .flex_col()
            .child(header)
            .child(list_col)
    }
}
