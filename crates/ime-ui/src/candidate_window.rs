//! GPUI view for the conversion candidate window (S1).

use std::rc::Rc;

use gpui::{Context, FontWeight, MouseButton, Window, div, prelude::*, px};

use crate::{
    model::CandidateList,
    strings::{self, Locale},
    theme::{
        ANNOTATION_GAP, ANNOTATION_MAX_WIDTH, FONT_SIZE_MD, FONT_SIZE_SM, FONT_SIZE_XS,
        FOOTER_HEIGHT, INDEX_GAP, INDEX_WIDTH, PANEL_PADDING, RADIUS_LG, RADIUS_MD, ROW_HEIGHT,
        ROW_PADDING_X, ROW_PADDING_Y, Theme,
    },
};

type SelectCallback = Rc<dyn Fn(usize)>;

/// Renders the vertical conversion candidate list (up to 9 rows per page).
pub struct CandidateWindow {
    list: CandidateList,
    locale: Locale,
    on_select: Option<SelectCallback>,
}

impl CandidateWindow {
    pub fn new(list: CandidateList, locale: Locale) -> Self {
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

    pub fn list(&self) -> &CandidateList {
        &self.list
    }

    pub fn list_mut(&mut self) -> &mut CandidateList {
        &mut self.list
    }
}

impl Render for CandidateWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::for_appearance(window.appearance());
        if self.list.is_empty() {
            return div();
        }

        let page_offset = self.list.page_index() * CandidateList::PAGE_SIZE;
        let selected_in_page = self.list.selected_in_page();

        let mut list_col = div().flex().flex_col();
        for (page_idx, item) in self.list.page_items().iter().enumerate() {
            let global_idx = page_offset + page_idx;
            let is_selected = page_idx == selected_in_page;
            let muted_or_selected = if is_selected {
                theme.on_primary
            } else {
                theme.text_muted
            };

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
                        this.list.select(global_idx);
                        if let Some(cb) = &this.on_select {
                            cb(global_idx);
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

            row = row
                .child(
                    div()
                        .w(px(INDEX_WIDTH))
                        .flex_shrink_0()
                        .mr(px(INDEX_GAP))
                        .text_right()
                        .text_size(px(FONT_SIZE_SM))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(muted_or_selected)
                        .child(format!("{}", page_idx + 1)),
                )
                .child(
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
                        .text_color(muted_or_selected)
                        .child(ann.label(self.locale)),
                );
            }

            list_col = list_col.child(row);
        }

        let mut panel = div()
            .w_full()
            .bg(theme.surface)
            .border_1()
            .border_color(theme.border)
            .rounded(px(RADIUS_LG))
            .p(px(PANEL_PADDING))
            .shadow_lg()
            .flex()
            .flex_col()
            .child(list_col);

        if self.list.show_footer() {
            panel = panel.child(
                div()
                    .w_full()
                    .h(px(FOOTER_HEIGHT))
                    .mt(px(PANEL_PADDING))
                    .px(px(ROW_PADDING_X))
                    .border_t_1()
                    .border_color(theme.divider)
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .text_size(px(FONT_SIZE_XS))
                    .text_color(theme.text_muted)
                    .child(strings::footer_next_hint(self.locale))
                    .child(self.list.position_label()),
            );
        }

        panel
    }
}
