//! UI-independent state models for candidate selection, prediction, and input mode.

use gpui::SharedString;

use crate::strings::{
    self, Annotation, Locale, mode_name_full_alpha, mode_name_full_katakana,
    mode_name_half_alpha, mode_name_half_katakana, mode_name_hiragana,
};

/// A single candidate row with optional trailing annotation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateItem {
    pub text: SharedString,
    pub annotation: Option<Annotation>,
}

impl CandidateItem {
    pub fn new(text: impl Into<SharedString>, annotation: Option<Annotation>) -> Self {
        Self {
            text: text.into(),
            annotation,
        }
    }
}

/// Paginated conversion candidate list (9 items per page).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateList {
    items: Vec<CandidateItem>,
    selected: usize,
}

impl CandidateList {
    pub const PAGE_SIZE: usize = 9;

    pub fn new(items: Vec<CandidateItem>) -> Self {
        Self { items, selected: 0 }
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn selected_index(&self) -> usize {
        self.selected
    }

    pub fn selected_item(&self) -> Option<&CandidateItem> {
        self.items.get(self.selected)
    }

    pub fn page_index(&self) -> usize {
        self.selected / Self::PAGE_SIZE
    }

    pub fn page_count(&self) -> usize {
        self.items.len().div_ceil(Self::PAGE_SIZE)
    }

    pub fn selected_in_page(&self) -> usize {
        self.selected % Self::PAGE_SIZE
    }

    pub fn page_items(&self) -> &[CandidateItem] {
        if self.items.is_empty() {
            return &[];
        }
        let start = self.page_index() * Self::PAGE_SIZE;
        let end = (start + Self::PAGE_SIZE).min(self.items.len());
        &self.items[start..end]
    }

    pub fn select(&mut self, index: usize) {
        if index < self.items.len() {
            self.selected = index;
        }
    }

    /// Moves selection to the next candidate, wrapping at the end.
    pub fn select_next(&mut self) {
        if self.items.is_empty() {
            return;
        }
        self.selected = (self.selected + 1) % self.items.len();
    }

    /// Moves selection to the previous candidate, wrapping at the start.
    pub fn select_prev(&mut self) {
        if self.items.is_empty() {
            return;
        }
        self.selected = if self.selected == 0 {
            self.items.len() - 1
        } else {
            self.selected - 1
        };
    }

    /// Advances to the first candidate of the next page, wrapping around.
    pub fn next_page(&mut self) {
        let pages = self.page_count();
        if pages <= 1 {
            return;
        }
        let next_page = (self.page_index() + 1) % pages;
        self.selected = next_page * Self::PAGE_SIZE;
    }

    /// Moves to the first candidate of the previous page, wrapping around.
    pub fn prev_page(&mut self) {
        let pages = self.page_count();
        if pages <= 1 {
            return;
        }
        let prev_page = if self.page_index() == 0 {
            pages - 1
        } else {
            self.page_index() - 1
        };
        self.selected = prev_page * Self::PAGE_SIZE;
    }

    /// Selects the 1-based digit (`1..=9`) within the current page.
    /// Returns the global index if valid.
    pub fn select_page_digit(&mut self, digit: u8) -> Option<usize> {
        if !(1..=9).contains(&digit) {
            return None;
        }
        let idx = self.page_index() * Self::PAGE_SIZE + (digit as usize - 1);
        if idx < self.items.len() {
            self.selected = idx;
            Some(idx)
        } else {
            None
        }
    }

    /// Returns `"<1-based>/<total>"` (e.g. `"3/27"`), or empty if no candidates.
    pub fn position_label(&self) -> String {
        if self.items.is_empty() {
            String::new()
        } else {
            format!("{}/{}", self.selected + 1, self.items.len())
        }
    }

    /// Footer is shown only when candidates span multiple pages.
    pub fn show_footer(&self) -> bool {
        self.items.len() > Self::PAGE_SIZE
    }

    pub fn a11y_selected(&self, locale: Locale) -> Option<String> {
        let item = self.selected_item()?;
        Some(strings::a11y_candidate(
            item.text.as_ref(),
            item.annotation.as_ref(),
            self.selected + 1,
            self.items.len(),
            locale,
        ))
    }
}

/// Pre-conversion prediction list (up to 5 items, initially unselected).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PredictionList {
    items: Vec<CandidateItem>,
    selected: Option<usize>,
}

impl PredictionList {
    pub const MAX_ITEMS: usize = 5;

    pub fn new(mut items: Vec<CandidateItem>) -> Self {
        items.truncate(Self::MAX_ITEMS);
        Self {
            items,
            selected: None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn items(&self) -> &[CandidateItem] {
        &self.items
    }

    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    pub fn selected_item(&self) -> Option<&CandidateItem> {
        self.selected.and_then(|i| self.items.get(i))
    }

    pub fn select(&mut self, index: usize) {
        if index < self.items.len() {
            self.selected = Some(index);
        }
    }

    pub fn clear_selection(&mut self) {
        self.selected = None;
    }

    pub fn select_next(&mut self) {
        if self.items.is_empty() {
            return;
        }
        self.selected = Some(match self.selected {
            None => 0,
            Some(i) => (i + 1) % self.items.len(),
        });
    }

    pub fn select_prev(&mut self) {
        if self.items.is_empty() {
            return;
        }
        self.selected = Some(match self.selected {
            None | Some(0) => self.items.len() - 1,
            Some(i) => i - 1,
        });
    }
}

/// Input modes displayed by the S3 mode HUD.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    Hiragana,
    FullWidthKatakana,
    HalfWidthAlphanumeric,
    FullWidthAlphanumeric,
    HalfWidthKatakana,
}

impl InputMode {
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Hiragana => "あ",
            Self::FullWidthKatakana => "ア",
            Self::HalfWidthAlphanumeric => "A",
            Self::FullWidthAlphanumeric => "Ａ",
            Self::HalfWidthKatakana => "ｱ",
        }
    }

    pub fn name(self, locale: Locale) -> &'static str {
        match self {
            Self::Hiragana => mode_name_hiragana(locale),
            Self::FullWidthKatakana => mode_name_full_katakana(locale),
            Self::HalfWidthAlphanumeric => mode_name_half_alpha(locale),
            Self::FullWidthAlphanumeric => mode_name_full_alpha(locale),
            Self::HalfWidthKatakana => mode_name_half_katakana(locale),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_items(count: usize) -> Vec<CandidateItem> {
        (1..=count)
            .map(|i| CandidateItem::new(format!("候補{i}"), None))
            .collect()
    }

    #[test]
    fn paging_and_wrap_around() {
        let mut list = CandidateList::new(sample_items(27));
        assert_eq!(list.page_count(), 3);
        assert_eq!(list.position_label(), "1/27");
        assert!(list.show_footer());

        list.select_prev();
        assert_eq!(list.selected_index(), 26);
        assert_eq!(list.page_index(), 2);
        assert_eq!(list.position_label(), "27/27");

        list.select_next();
        assert_eq!(list.selected_index(), 0);
        assert_eq!(list.page_index(), 0);

        list.next_page();
        assert_eq!(list.selected_index(), 9);
        assert_eq!(list.page_index(), 1);

        list.prev_page();
        assert_eq!(list.selected_index(), 0);
        list.prev_page();
        assert_eq!(list.selected_index(), 18);
    }

    #[test]
    fn select_page_digit_works_within_current_page() {
        let mut list = CandidateList::new(sample_items(12));
        list.next_page();
        assert_eq!(list.select_page_digit(3), Some(11));
        assert_eq!(list.position_label(), "12/12");
        assert_eq!(list.select_page_digit(4), None);
        assert_eq!(list.select_page_digit(0), None);
    }

    #[test]
    fn single_page_hides_footer() {
        let list = CandidateList::new(sample_items(9));
        assert!(!list.show_footer());
        assert_eq!(list.page_items().len(), 9);
    }
}
