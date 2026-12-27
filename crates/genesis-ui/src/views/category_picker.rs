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
    /// Comma-separated names not picked from a suggestion, committed by Enter
    /// or applied on save.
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

    /// Enter in the field: commit the typed names as chips and clear the
    /// field. Comma-separated text splits into the same categories Save would
    /// persist; a single name keeps the suggestion shortcut (its best existing
    /// match, or itself when new). Enter on an empty field does nothing.
    pub(crate) fn accept_typed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.input.read(cx).value().to_string();
        let typed = value.trim();
        if typed.is_empty() {
            return;
        }

        let mut names = split_typed_categories(&self.selected, typed);
        if !typed.contains(',') {
            // One typed name: prefer the best unselected suggestion the
            // picker shows, as clicking it would, and fall back to creating
            // the typed name.
            names = names
                .into_iter()
                .map(|name| {
                    suggestion_rows(&self.categories, &self.selected, &name)
                        .into_iter()
                        .find(|(_, is_selected)| !is_selected)
                        .map_or(name, |(category, _)| category)
                })
                .collect();
        }
        for name in &names {
            self.select(name);
        }
        // Always clear the accepted text, even when every name was already a
        // selected chip, so the next Enter sees an empty field instead of
        // re-committing stale text.
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    /// Add a category to the selected chips without toggling it off, creating
    /// it in the library list when the name is new. A name already known in a
    /// different case keeps the known spelling so the saved names match the
    /// chips shown.
    fn select(&mut self, category: &str) {
        if self
            .selected
            .iter()
            .any(|name| same_category(name, category))
        {
            return;
        }
        let name = match self
            .categories
            .iter()
            .find(|known| same_category(known, category))
        {
            Some(known) => known.clone(),
            None => {
                self.categories.push(category.to_string());
                self.categories.sort_by_key(|known| known.to_lowercase());
                category.to_string()
            }
        };
        self.selected.push(name);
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
            .position(|name| same_category(name, category))
        {
            Some(index) => {
                self.selected.remove(index);
            }
            None => {
                self.select(category);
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
            .find(|(category, _)| same_category(category, name))
            .map_or_else(|| default_category_hue(name), |(_, hue)| *hue)
    }

    /// The chips of every category, when the field is empty.
    fn render_chips(&self, cx: &mut Context<Self>) -> Div {
        let mut chips = div().flex().flex_wrap().items_center().gap_1();
        for category in &self.categories {
            let is_selected = self
                .selected
                .iter()
                .any(|name| same_category(name, category));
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

        for (category, is_selected) in suggestion_rows(&self.categories, &self.selected, query) {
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

/// The categories to show for `query`, each with whether it is selected:
/// matching categories first (all of them while the query is empty), then the
/// non-matching selected ones. Ranking matches ahead of selected chips keeps
/// `MAX_SUGGESTIONS` from cutting a matching suggestion out of the list.
fn visible_categories(
    categories: &[String],
    selected: &[String],
    query: &str,
) -> Vec<(String, bool)> {
    let query = query.trim().to_lowercase();
    let mut matching = Vec::new();
    let mut selected_only = Vec::new();
    for category in categories {
        let is_selected = selected.iter().any(|name| same_category(name, category));
        let matches = query.is_empty() || category.to_lowercase().contains(&query);
        if matches {
            matching.push((category.clone(), is_selected));
        } else if is_selected {
            selected_only.push((category.clone(), true));
        }
    }
    matching.extend(selected_only);
    matching
}

/// The suggestion rows the picker shows for `query`, cut to
/// `MAX_SUGGESTIONS`. Rendering and Enter both read this list so the keyboard
/// action only ever targets a row that is visible.
fn suggestion_rows(categories: &[String], selected: &[String], query: &str) -> Vec<(String, bool)> {
    visible_categories(categories, selected, query)
        .into_iter()
        .take(MAX_SUGGESTIONS)
        .collect()
}

/// Whether the typed text would create a category: something was typed and no
/// existing name equals it (names compare case-insensitively).
fn creates_category(categories: &[String], query: &str) -> bool {
    let query = query.trim();
    !query.is_empty() && !categories.iter().any(|name| same_category(name, query))
}

/// Whether two category names are the same category. Matches the library's
/// normalization (Unicode lowercase), so one document never holds two chips
/// that differ only in case.
fn same_category(left: &str, right: &str) -> bool {
    left.to_lowercase() == right.to_lowercase()
}

/// The category names a comma-separated typed string contributes: trim each
/// token, drop empty ones, and skip names that already exist in `existing` or
/// were already seen earlier in `typed` (case-insensitively). `existing` is
/// left untouched; new names keep the order they were typed in.
///
/// Both Enter (to commit chips) and Save (to build the persisted list) use
/// this so the two gestures can never split input differently.
fn split_typed_categories(existing: &[String], typed: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for token in typed
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        let duplicate = existing
            .iter()
            .chain(names.iter())
            .any(|known| same_category(known, token));
        if !duplicate {
            names.push(token.to_string());
        }
    }
    names
}

/// Combine toggled categories with the comma-separated typed names: the chips
/// already present keep their order, and the typed names add the normalized
/// names Save would persist after Enter.
fn merge_categories(selected: &[String], typed: &str) -> Vec<String> {
    let mut categories = selected.to_vec();
    categories.extend(split_typed_categories(selected, typed));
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
    use std::collections::HashMap;

    use genesis_core::{
        config::BucketConfig,
        db::Db,
        library::{Library, LibraryPaths},
    };
    use gpui_kit::{Entity, TestAppContext, VisualTestContext};

    use super::{
        CategoryPicker, MAX_SUGGESTIONS, creates_category, merge_categories,
        split_typed_categories, suggestion_rows, visible_categories,
    };

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    /// A minimal single-page PDF the import path accepts.
    fn tiny_pdf(label: &str) -> Vec<u8> {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>",
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", index + 1, object).as_bytes());
        }
        let xref_offset = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        out.extend_from_slice(label.as_bytes());
        out
    }

    /// Build a picker in a headless window with the component globals ready.
    fn open_picker(
        cx: &mut TestAppContext,
        categories: Vec<String>,
        selected: Vec<String>,
    ) -> (Entity<CategoryPicker>, &mut VisualTestContext) {
        cx.update(gpui_kit::init);
        cx.update(crate::theme::init);
        cx.add_window_view(|window, cx| {
            CategoryPicker::new(categories, selected, HashMap::new(), window, cx)
        })
    }

    /// Type `value` into the picker's field and press Enter.
    fn type_and_press_enter(
        picker: &Entity<CategoryPicker>,
        value: &str,
        vcx: &mut VisualTestContext,
    ) {
        vcx.update(|window, cx| {
            picker.update(cx, |picker, cx| {
                picker
                    .input
                    .update(cx, |input, cx| input.set_value(value, window, cx));
                picker.accept_typed(window, cx);
            });
        });
    }

    /// (field text, every chip, selected chips, categories Save persists).
    fn picker_state(
        picker: &Entity<CategoryPicker>,
        vcx: &mut VisualTestContext,
    ) -> (String, Vec<String>, Vec<String>, Vec<String>) {
        vcx.update(|_window, cx| {
            picker.read_with(cx, |picker, cx| {
                (
                    picker.input.read(cx).value().to_string(),
                    picker.categories.clone(),
                    picker.selected.clone(),
                    picker.categories_to_save(cx),
                )
            })
        })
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
        assert_eq!(
            split_typed_categories(&selected, "physics, Math, PHYSICS, math"),
            names(&["Math"]),
            "names already selected or repeated are dropped ignoring case"
        );
        assert_eq!(
            merge_categories(&names(&["Statistics", "Physics"]), "Math, statistics, Math"),
            names(&["Statistics", "Physics", "Math"]),
            "existing chips keep their order and new names keep their typed order"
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

    /// CR-D-57: Enter must commit comma-separated names as separate chips,
    /// clearing the field, instead of storing one "Physics, Math" chip.
    #[gpui_kit::test]
    fn enter_splits_comma_separated_names_into_two_chips(cx: &mut TestAppContext) {
        let (picker, vcx) = open_picker(cx, Vec::new(), Vec::new());
        type_and_press_enter(&picker, "Physics, Math", vcx);

        let (field, categories, selected, to_save) = picker_state(&picker, vcx);
        assert_eq!(field, "", "Enter clears the accepted text");
        assert_eq!(
            categories,
            names(&["Math", "Physics"]),
            "both names become chips"
        );
        assert_eq!(
            selected,
            names(&["Physics", "Math"]),
            "both chips are selected in typed order"
        );
        assert_eq!(
            to_save,
            names(&["Physics", "Math"]),
            "Save persists exactly the two chips shown"
        );
    }

    /// Existing chips keep their order and a typed repeat of one is skipped
    /// rather than duplicated or toggled off; the known spelling wins.
    #[gpui_kit::test]
    fn enter_keeps_existing_chips_and_skips_repeats(cx: &mut TestAppContext) {
        let (picker, vcx) = open_picker(
            cx,
            names(&["Physics", "Statistics"]),
            names(&["Statistics"]),
        );
        type_and_press_enter(&picker, "physics, Math, statistics, Math", vcx);

        let (field, categories, selected, to_save) = picker_state(&picker, vcx);
        assert_eq!(field, "");
        assert_eq!(
            selected,
            names(&["Statistics", "Physics", "Math"]),
            "the existing chip stays first and typed order follows"
        );
        assert_eq!(categories, names(&["Math", "Physics", "Statistics"]));
        assert_eq!(to_save, names(&["Statistics", "Physics", "Math"]));
    }

    /// CR-D-57: Enter on an empty field does nothing — no empty chip, no
    /// re-commit of the text already cleared, and nothing to save but the
    /// chips that are already there.
    #[gpui_kit::test]
    fn enter_on_an_empty_field_is_a_no_op(cx: &mut TestAppContext) {
        let (picker, vcx) = open_picker(cx, names(&["Physics"]), names(&["Physics"]));
        type_and_press_enter(&picker, "", vcx);

        let (field, categories, selected, to_save) = picker_state(&picker, vcx);
        assert_eq!(field, "");
        assert_eq!(categories, names(&["Physics"]));
        assert_eq!(selected, names(&["Physics"]));
        assert_eq!(to_save, names(&["Physics"]));

        // The real bug sequence: Enter commits the two names and clears the
        // field; pressing Enter again must not re-commit anything.
        let (picker, vcx) = open_picker(cx, Vec::new(), Vec::new());
        type_and_press_enter(&picker, "Physics, Math", vcx);
        type_and_press_enter(&picker, "", vcx);
        let (field, categories, selected, to_save) = picker_state(&picker, vcx);
        assert_eq!(field, "");
        assert_eq!(categories, names(&["Math", "Physics"]));
        assert_eq!(selected, names(&["Physics", "Math"]));
        assert_eq!(to_save, names(&["Physics", "Math"]));
    }

    /// Single-name input keeps the suggestion shortcut and already-selected
    /// chips keep their previous behavior.
    #[gpui_kit::test]
    fn single_name_enter_still_picks_a_suggestion_or_creates_a_chip(cx: &mut TestAppContext) {
        let (picker, vcx) = open_picker(cx, names(&["Physics"]), Vec::new());

        type_and_press_enter(&picker, "Phy", vcx);
        let (field, _, selected, _) = picker_state(&picker, vcx);
        assert_eq!(field, "");
        assert_eq!(selected, names(&["Physics"]), "the best match is selected");

        type_and_press_enter(&picker, "physics", vcx);
        let (field, _, selected, _) = picker_state(&picker, vcx);
        assert_eq!(field, "");
        assert_eq!(
            selected,
            names(&["Physics"]),
            "an already selected chip is not duplicated or toggled off"
        );

        type_and_press_enter(&picker, "Math", vcx);
        let (_, categories, selected, _) = picker_state(&picker, vcx);
        assert_eq!(selected, names(&["Physics", "Math"]));
        assert_eq!(categories, names(&["Math", "Physics"]));
    }

    /// The Save-only path and Enter-then-Save produce the same categories.
    #[gpui_kit::test]
    fn save_only_and_enter_then_save_agree(cx: &mut TestAppContext) {
        let save_only = {
            let (picker, vcx) = open_picker(cx, names(&["Physics"]), names(&["Physics"]));
            vcx.update(|window, cx| {
                picker.update(cx, |picker, cx| {
                    picker
                        .input
                        .update(cx, |input, cx| input.set_value("Physics, Math", window, cx));
                    picker.categories_to_save(cx)
                })
            })
        };
        assert_eq!(save_only, names(&["Physics", "Math"]));

        let (picker, vcx) = open_picker(cx, names(&["Physics"]), names(&["Physics"]));
        type_and_press_enter(&picker, "Physics, Math", vcx);
        let after_enter = picker_state(&picker, vcx).3;
        assert_eq!(
            after_enter, save_only,
            "Save after the Enter path matches the Save-only path"
        );
    }

    /// CR-D-57: a document saved after the Enter path stores two separate
    /// categories, the same ones the Save-only path persists.
    #[gpui_kit::test]
    fn saving_after_enter_persists_two_separate_categories(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("library")).unwrap();
        std::fs::create_dir_all(dir.path().join("covers")).unwrap();
        let db = Db::open_in_memory().unwrap();
        let (library, _events) = Library::open(
            db.clone(),
            LibraryPaths::new(dir.path().join("library"), dir.path().join("covers")),
            BucketConfig::default(),
        )
        .unwrap();
        let book_path = dir.path().join("book.pdf");
        std::fs::write(&book_path, tiny_pdf("book")).unwrap();
        let book = library.import_file(&book_path).unwrap();

        let entered = {
            let (picker, vcx) = open_picker(cx, library.categories().unwrap(), Vec::new());
            type_and_press_enter(&picker, "Physics, Math", vcx);
            picker_state(&picker, vcx).3
        };
        let saved = library.set_categories(&book.id, &entered).unwrap();
        assert_eq!(saved, names(&["Physics", "Math"]));
        assert_eq!(
            db.document_categories(&book.id).unwrap(),
            names(&["Math", "Physics"]),
            "the document stores two separate categories after the Enter path"
        );

        // The Save-only path on a second document stores the same categories.
        let second_path = dir.path().join("second.pdf");
        std::fs::write(&second_path, tiny_pdf("second")).unwrap();
        let second = library.import_file(&second_path).unwrap();
        let save_only = {
            let (picker, vcx) = open_picker(cx, library.categories().unwrap(), Vec::new());
            vcx.update(|window, cx| {
                picker.update(cx, |picker, cx| {
                    picker
                        .input
                        .update(cx, |input, cx| input.set_value("Physics, Math", window, cx));
                    picker.categories_to_save(cx)
                })
            })
        };
        library.set_categories(&second.id, &save_only).unwrap();
        assert_eq!(
            db.document_categories(&second.id).unwrap(),
            db.document_categories(&book.id).unwrap(),
            "Enter-then-Save and Save-only persist the same categories"
        );
    }

    /// The ordered suggestion list the picker renders, cut to the same limit
    /// `render_suggestions` applies.
    fn rendered(categories: &[String], selected: &[String], query: &str) -> Vec<(String, bool)> {
        suggestion_rows(categories, selected, query)
    }

    /// What Enter toggles: the first unselected entry of that same ordered
    /// list, which is exactly what `accept_typed` picks.
    fn enter_target(categories: &[String], selected: &[String], query: &str) -> Option<String> {
        suggestion_rows(categories, selected, query)
            .into_iter()
            .find(|(_, is_selected)| !is_selected)
            .map(|(category, _)| category)
    }

    #[test]
    fn matching_suggestion_is_not_crowded_out_by_selected_chips() {
        // Library: Alpha … Hotel, then Target (sorted). The document is tagged
        // with the first eight, so "target" matches only Target, which sits
        // behind eight non-matching selected chips.
        let categories = names(&[
            "Alpha", "Bravo", "Charlie", "Delta", "Echo", "Foxtrot", "Golf", "Hotel", "Target",
        ]);
        let selected = names(&[
            "Alpha", "Bravo", "Charlie", "Delta", "Echo", "Foxtrot", "Golf", "Hotel",
        ]);
        let query = "target";

        let shown = rendered(&categories, &selected, query);
        let shown_names: Vec<&str> = shown.iter().map(|(name, _)| name.as_str()).collect();

        assert!(
            shown_names.contains(&"Target"),
            "query {query:?} must keep the matching suggestion Target visible, but the picker shows [{}] \
             — the selected chips are yielded first and take({MAX_SUGGESTIONS}) drops Target",
            shown_names.join(", ")
        );

        let target = enter_target(&categories, &selected, query)
            .expect("Target is the only match, so Enter toggles it");
        assert!(
            shown_names.contains(&target.as_str()),
            "Enter toggles {target:?}, but the rendered list is [{}] — the visible list disagrees with the keyboard action",
            shown_names.join(", ")
        );
        assert_eq!(
            shown.first().map(|(name, _)| name.as_str()),
            Some("Target"),
            "a matching suggestion must outrank non-matching selected chips"
        );
    }

    #[test]
    fn no_match_falls_back_to_selected_chips_and_a_create_row() {
        // Same library and document, but a query that matches nothing: the
        // picker must still show the selected chips instead of collapsing,
        // and Enter must fall back to creating the typed name — the create row
        // `render_suggestions` appends after the 8-item cut.
        let categories = names(&[
            "Alpha", "Bravo", "Charlie", "Delta", "Echo", "Foxtrot", "Golf", "Hotel", "Target",
        ]);
        let selected = names(&[
            "Alpha", "Bravo", "Charlie", "Delta", "Echo", "Foxtrot", "Golf", "Hotel",
        ]);
        let query = "zzz";

        let shown = rendered(&categories, &selected, query);
        let shown_names: Vec<&str> = shown.iter().map(|(name, _)| name.as_str()).collect();

        assert_eq!(
            shown_names,
            vec![
                "Alpha", "Bravo", "Charlie", "Delta", "Echo", "Foxtrot", "Golf", "Hotel"
            ],
            "with no match the selected chips are still shown"
        );
        assert!(
            shown.iter().all(|(_, is_selected)| *is_selected),
            "nothing matches, so every visible row is a selected chip"
        );
        assert!(
            creates_category(&categories, query),
            "the typed name is new, so render_suggestions still appends the create row"
        );
        assert!(
            enter_target(&categories, &selected, query).is_none(),
            "with no match there is nothing to toggle, so Enter falls back to the typed name"
        );
    }

    /// CR-D-61: the real picker, not just the helper above, must toggle the
    /// matching Target when eight non-matching selected chips sit in front of
    /// it. A fix that merely drops Target from Enter's lookup would fail here.
    #[gpui_kit::test]
    fn enter_toggles_a_matching_suggestion_crowded_by_selected_chips(cx: &mut TestAppContext) {
        let categories = names(&[
            "Alpha", "Bravo", "Charlie", "Delta", "Echo", "Foxtrot", "Golf", "Hotel", "Target",
        ]);
        let selected = names(&[
            "Alpha", "Bravo", "Charlie", "Delta", "Echo", "Foxtrot", "Golf", "Hotel",
        ]);
        let (picker, vcx) = open_picker(cx, categories, selected);

        type_and_press_enter(&picker, "target", vcx);

        let (field, _, selected, to_save) = picker_state(&picker, vcx);
        assert_eq!(field, "", "Enter clears the accepted text");
        assert_eq!(
            selected,
            names(&[
                "Alpha", "Bravo", "Charlie", "Delta", "Echo", "Foxtrot", "Golf", "Hotel", "Target"
            ]),
            "the matching Target joins the eight selected chips"
        );
        assert_eq!(
            to_save, selected,
            "Save persists the existing chips plus the matching Target"
        );
    }
}
