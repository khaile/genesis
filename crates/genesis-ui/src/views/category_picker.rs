//! The category editor used by the library's Categorize dialog.
//!
//! Existing categories render as toggle chips over a text field. Typing shows
//! matching names directly under the field, plus an option to create the typed
//! name when nothing matches. It is its own entity so a chip click redraws the
//! suggestion list while the dialog stays open; the dialog builder alone is
//! not re-run by clicks.

use std::collections::HashMap;

use gpui_kit::{
    App, ClickEvent, Context, Div, Entity, Window,
    assets::IconName,
    component::{
        Icon, Sizable as _,
        input::{Enter, Input, InputState},
    },
    div,
    prelude::*,
    px,
};
use rust_i18n::t;

use crate::{
    components::{ClickableExt as _, chip},
    theme,
};
use genesis_core::db::default_category_hue;

/// Most suggestions shown under the field at once.
const MAX_SUGGESTIONS: usize = 8;

/// The category editor inside the Categorize dialog.
pub(crate) struct CategoryPicker {
    /// Every category in the library, plus any created while the dialog is
    /// open, sorted.
    categories: Vec<String>,
    /// Categories toggled on.
    selected: Vec<String>,
    /// Stored colors by name, including names no document uses any more, so a
    /// re-created category shows the color it will keep after saving.
    colors: HashMap<String, u32>,
    /// Comma-separated names not picked from a suggestion, applied on save.
    input: Entity<InputState>,
}

impl CategoryPicker {
    /// Start the picker from the library's categories, a document's own, and
    /// the stored category colors.
    pub(crate) fn new(
        categories: Vec<String>,
        selected: Vec<String>,
        colors: HashMap<String, u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx
            .new(|cx| InputState::new(window, cx).placeholder(t!("library.category_placeholder")));
        Self {
            categories,
            selected,
            colors,
            input,
        }
    }

    /// The text field, for focusing it and listening to Enter.
    pub(crate) fn input(&self) -> &Entity<InputState> {
        &self.input
    }

    /// The categories to save: the toggled ones plus the typed names.
    pub(crate) fn categories_to_save(&self, cx: &App) -> Vec<String> {
        merge_categories(&self.selected, &self.input.read(cx).value())
    }

    /// Enter in the field: add the best match for the typed text, or the text
    /// itself as a new category. An empty field does nothing.
    fn accept_typed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value().trim().to_string();
        if query.is_empty() {
            return;
        }
        let selected_already = self
            .selected
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&query));
        if selected_already {
            // Already applied: just clear the field and stay open, instead of
            // closing the dialog as if Enter meant save.
            self.input
                .update(cx, |input, cx| input.set_value("", window, cx));
            cx.notify();
            return;
        }
        let best = visible_categories(&self.categories, &self.selected, &query)
            .into_iter()
            .find(|(_, is_selected)| !is_selected)
            .map(|(category, _)| category)
            .unwrap_or(query);
        self.toggle(&best, window, cx);
    }

    /// Enter in the field commits the typed text as a chip and stops there.
    ///
    /// A single-line input propagates Enter so an enclosing form can submit
    /// on it. Taking the action here — without propagating — keeps it from
    /// the dialog's Confirm shortcut, so Enter adds a chip and leaves the
    /// dialog open for the next entry.
    fn accept_enter(&mut self, _: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        self.accept_typed(window, cx);
    }

    /// Toggle a category, creating it when the typed name is new. Picking a
    /// chip clears the text field so the full list is shown again.
    fn toggle(&mut self, category: &str, window: &mut Window, cx: &mut Context<Self>) {
        match self
            .selected
            .iter()
            .position(|name| name.eq_ignore_ascii_case(category))
        {
            Some(index) => {
                self.selected.remove(index);
            }
            None => {
                if !self
                    .categories
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(category))
                {
                    self.categories.push(category.to_string());
                    self.categories.sort_by_key(|known| known.to_lowercase());
                }
                self.selected.push(category.to_string());
                self.input
                    .update(cx, |input, cx| input.set_value("", window, cx));
            }
        }
        cx.notify();
    }

    /// A category's color: its stored hue, or the hue of its name when it has
    /// none yet.
    fn hue(&self, name: &str) -> u32 {
        self.colors
            .iter()
            .find(|(category, _)| category.eq_ignore_ascii_case(name))
            .map_or_else(|| default_category_hue(name), |(_, hue)| *hue)
    }

    /// The chips of every category, when the field is empty.
    fn render_chips(&self, cx: &mut Context<Self>) -> Div {
        let mut chips = div().flex().flex_wrap().items_center().gap_1();
        for category in &self.categories {
            let is_selected = self
                .selected
                .iter()
                .any(|name| name.eq_ignore_ascii_case(category));
            chips = chips.child(self.chip_button(category, is_selected, cx));
        }
        chips
    }

    /// The suggestion list under the field while typing: matching categories,
    /// then a create row when the typed name is new.
    fn render_suggestions(&self, query: &str, cx: &mut Context<Self>) -> Div {
        let mut list = div()
            .flex()
            .flex_col()
            .rounded(px(4.))
            .border_1()
            .border_color(theme::border());

        for (category, is_selected) in visible_categories(&self.categories, &self.selected, query)
            .into_iter()
            .take(MAX_SUGGESTIONS)
        {
            let name = category.clone();
            let color = theme::category_color(self.hue(&category));
            list = list.child(
                div()
                    .id(format!("category-suggestion-{name}"))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px(px(8.))
                    .py(px(5.))
                    .text_size(theme::rem(11.5))
                    .clickable()
                    .hover(|style| style.bg(theme::surface()))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.toggle(&name, window, cx);
                    }))
                    .child(div().size(px(5.)).rounded_full().bg(color))
                    .child(div().flex_1().truncate().child(category.clone()))
                    .when(is_selected, |this| {
                        this.child(Icon::new(IconName::Check).xsmall().text_color(color))
                    }),
            );
        }

        if creates_category(&self.categories, query) {
            let name = query.to_string();
            list = list.child(
                div()
                    .id("category-suggestion-create")
                    .flex()
                    .items_center()
                    .gap_2()
                    .px(px(8.))
                    .py(px(5.))
                    .text_size(theme::rem(11.5))
                    .text_color(theme::muted())
                    .clickable()
                    .hover(|style| style.bg(theme::surface()))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.toggle(&name, window, cx);
                    }))
                    .child(Icon::new(IconName::Plus).xsmall())
                    .child(t!("library.create_category", name = query)),
            );
        }

        list
    }

    fn chip_button(
        &self,
        category: &str,
        is_selected: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let name = category.to_string();
        chip(
            format!("category-toggle-{category}"),
            category.to_string(),
            Some(theme::category_color(self.hue(category))),
            is_selected,
        )
        .clickable()
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
            this.toggle(&name, window, cx);
        }))
    }
}

/// The categories to show for `query`: every selected category, plus the
/// unselected ones matching the query (all of them while it is empty), each
/// with whether it is selected.
fn visible_categories(
    categories: &[String],
    selected: &[String],
    query: &str,
) -> Vec<(String, bool)> {
    let query = query.trim().to_lowercase();
    categories
        .iter()
        .filter_map(|category| {
            let is_selected = selected
                .iter()
                .any(|name| name.eq_ignore_ascii_case(category));
            let matches = query.is_empty() || category.to_lowercase().contains(&query);
            (is_selected || matches).then(|| (category.clone(), is_selected))
        })
        .collect()
}

/// Whether the typed text would create a category: something was typed and no
/// existing name equals it (names compare case-insensitively).
fn creates_category(categories: &[String], query: &str) -> bool {
    let query = query.trim();
    !query.is_empty()
        && !categories
            .iter()
            .any(|name| name.eq_ignore_ascii_case(query))
}

/// Combine toggled categories with the comma-separated typed names, trimming
/// and skipping empty pieces. Duplicates are left to the library, which
/// normalizes case-insensitive repeats when it stores them.
fn merge_categories(selected: &[String], typed: &str) -> Vec<String> {
    let mut categories = selected.to_vec();
    categories.extend(
        typed
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string),
    );
    categories
}

impl Render for CategoryPicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.input.read(cx).value().trim().to_string();
        let typed = !query.is_empty();
        div()
            .flex()
            .flex_col()
            .gap_2()
            // Enter commits the typed text instead of reaching the dialog's
            // Confirm shortcut; see [`Self::accept_enter`].
            .on_action(cx.listener(Self::accept_enter))
            .child(Input::new(&self.input))
            .when(typed, |this| {
                this.child(self.render_suggestions(&query, cx))
            })
            .when(!typed && !self.categories.is_empty(), |this| {
                this.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .pt(px(2.))
                        .child(
                            div()
                                .text_size(theme::rem(10.5))
                                .text_color(theme::faint())
                                .child(t!("library.existing_categories")),
                        )
                        .child(self.render_chips(cx)),
                )
            })
            .child(
                div()
                    .text_size(theme::rem(11.5))
                    .text_color(theme::muted())
                    .child(t!("library.categorize_hint")),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{creates_category, merge_categories, visible_categories};

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn typed_names_join_the_toggled_categories() {
        let selected = names(&["Physics"]);
        assert_eq!(
            merge_categories(&selected, " Research , , Books "),
            names(&["Physics", "Research", "Books"])
        );
        assert_eq!(
            merge_categories(&[], "   "),
            Vec::<String>::new(),
            "empty pieces are dropped"
        );
    }

    #[test]
    fn typing_filters_to_matches_but_keeps_selected_chips() {
        let categories = names(&["Physics", "Research", "Statistics"]);
        assert_eq!(
            visible_categories(&categories, &[], ""),
            vec![
                ("Physics".to_string(), false),
                ("Research".to_string(), false),
                ("Statistics".to_string(), false)
            ]
        );

        let selected = names(&["Statistics"]);
        assert_eq!(
            visible_categories(&categories, &selected, "res"),
            vec![
                ("Research".to_string(), false),
                ("Statistics".to_string(), true)
            ],
            "the selected chip stays visible while its name does not match"
        );
    }

    #[test]
    fn a_new_name_offers_to_be_created() {
        let categories = names(&["Physics"]);
        assert!(!creates_category(&categories, ""));
        assert!(!creates_category(&categories, "  "));
        assert!(
            !creates_category(&categories, "physics"),
            "matches ignore case"
        );
        assert!(creates_category(&categories, "Machine Learning"));
    }
}
