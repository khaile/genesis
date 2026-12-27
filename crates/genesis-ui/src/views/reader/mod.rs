//! The page reader.

use gpui_kit::{
    ClickEvent, Context, Div, DragMoveEvent, MouseButton, SharedString, Window,
    assets::IconName,
    component::{
        Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::Input,
        scroll::ScrollableElement as _,
        spinner::Spinner,
        tooltip::Tooltip,
    },
    div,
    prelude::*,
    px,
};
use rust_i18n::t;

use genesis_core::db::{AnnotationStyle, HighlightColor, ranges_cover};
use genesis_pdf::links::LinkTarget;
use genesis_pdf::text_flow::TextFlow;

use crate::{
    app::GenesisApp,
    components::{ButtonCursorExt, ClickableExt, button, icon_button, serif_heading},
    theme,
};

mod a11y;
mod explain;
mod header;
mod outline;
mod page;
#[cfg(test)]
mod selection_tests;
mod sidebar;

use a11y::SelectionA11y;
use page::{GlyphRange, HighlightMark, MatchMark, PageMarks, TileSpan, selectable_page};
use sidebar::SidebarResize;

/// Horizontal padding around the page (32px on each side).
const PAGE_PADDING_X: f32 = 32.0;
/// Vertical padding around the page.
const PAGE_PADDING_Y: f32 = 36.0;

/// Selection popup button box, a little larger than the stock small icon
/// button (24px).
const POPUP_BUTTON: f32 = 26.0;
/// Icon inside a popup button, a little larger than the stock small icon (14px).
const POPUP_ICON: f32 = 15.0;
/// Vertical padding that keeps the popup button square around its icon.
const POPUP_BUTTON_PAD: f32 = 5.5;
/// Padding between the popup buttons and the wrapper behind them.
const POPUP_PAD: f32 = 4.0;
/// Estimated popup width, for placing it on the page.
const POPUP_WIDTH: f32 = 260.0 + POPUP_PAD * 2.0;
/// Estimated popup height, for placing it on the page.
const POPUP_HEIGHT: f32 = 26.0 + POPUP_PAD * 2.0;
/// Hit box of one highlight color in the selection popup.
const POPUP_SWATCH: f32 = 22.0;
/// The colored dot drawn inside a swatch.
const POPUP_DOT: f32 = 14.0;

impl GenesisApp {
    pub(crate) fn render_reader(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let Some(reader) = self.reader.as_ref() else {
            return div();
        };
        let page = reader.page;
        let zoom = reader.zoom;
        let tiles = reader.tiles.clone();
        let links = reader.links.clone();
        let spans: Vec<(f32, f32)> = reader.layout.spans().collect();
        let text = reader.text.clone();
        let selection_bounds = reader.selection.map(|selection| selection.range());
        let selection = selection_bounds.map(|(start, end)| GlyphRange::new(start, end));
        let selecting = reader.selecting;
        let selection_a11y = if window.is_a11y_active() && self.settings.is_none() {
            selection_bounds
                .map(|(start, end)| TextFlow::new(&text).text(start, end))
                .and_then(|selected| SelectionA11y::new(&selected))
        } else {
            None
        };
        let last_color = reader.last_color;
        let highlight_marks: Vec<HighlightMark> = reader
            .highlights
            .iter()
            .filter(|highlight| highlight.page == page)
            .map(|highlight| HighlightMark {
                range: GlyphRange::new(highlight.start, highlight.end),
                color: highlight.color,
                style: highlight.style,
            })
            .collect();
        // A swatch is ringed only when this color already covers the whole
        // selection as a highlight, which is the click that removes it. A mere
        // overlap recolors or extends, so it must not offer removal.
        let active_colors: Vec<HighlightColor> = HighlightColor::ALL
            .into_iter()
            .filter(|color| {
                selection_bounds.is_some_and(|(start, end)| {
                    let ranges: Vec<(usize, usize)> = reader
                        .highlights
                        .iter()
                        .filter(|highlight| {
                            highlight.page == page
                                && highlight.color == *color
                                && highlight.style == AnnotationStyle::Highlight
                        })
                        .map(|highlight| (highlight.start, highlight.end))
                        .collect();
                    ranges_cover(&ranges, start, end)
                })
            })
            .collect();
        // The underline button is ringed when its own annotation covers the
        // selection, so it is the click that removes it.
        let underline_active = selection_bounds.is_some_and(|(start, end)| {
            let ranges: Vec<(usize, usize)> = reader
                .highlights
                .iter()
                .filter(|highlight| {
                    highlight.page == page
                        && highlight.color == last_color
                        && highlight.style == AnnotationStyle::Underline
                })
                .map(|highlight| (highlight.start, highlight.end))
                .collect();
            ranges_cover(&ranges, start, end)
        });
        let marks = PageMarks {
            highlights: highlight_marks,
            selection,
            matches: reader
                .find
                .as_ref()
                .map(|find| {
                    find.matches
                        .iter()
                        .enumerate()
                        .filter(|(_, matched)| matched.page == page)
                        .map(|(index, matched)| MatchMark {
                            range: GlyphRange::new(matched.start, matched.end),
                            active: Some(index) == find.current,
                        })
                        .collect()
                })
                .unwrap_or_default(),
        };
        let display = reader.display;
        let loading = reader.loading;
        let error = reader.error.clone();
        let bookmarks = reader.bookmarks.clone();
        let toc = reader.toc.clone();
        let explain = reader.explain.clone();
        let sidebar_tab = reader.sidebar_tab;
        let show_sidebar = reader.show_sidebar;
        let stored_sidebar_width = reader.sidebar_width;
        let scroll_id = format!("reader-scroll-{page}");

        let viewport = f32::from(window.bounds().size.width);
        let page_area_width = self.page_area_width(viewport);
        // The scroll area itself is the window minus the sidebar (without the
        // page padding); the padded page box below is laid out inside it.
        let page_viewport_width = self.page_viewport_width(viewport);
        let placeholder_width = if display.width > 0.0 {
            display.width
        } else {
            page_area_width * zoom
        };
        let placeholder_height = if display.height > 0.0 {
            display.height
        } else {
            placeholder_width * 1.32
        };
        // The page is padded inside the scroll area, so the padded box itself
        // must cover the whole width: at fit it matches the viewport exactly,
        // and a zoomed page makes it wider so the scroll area can reach both
        // edges. Letting the padding live on the scroll area instead would add
        // its width to the scrollable extent even at fit, because the overlaid
        // scrollbar already spans the full viewport.
        let page_box_width = page_area_width.max(placeholder_width) + PAGE_PADDING_X * 2.0;

        let page_area = if let Some(error) = error {
            div()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_4()
                .w_full()
                .py(px(80.))
                .child(serif_heading(t!("reader.render_failed"), 24., 28.).text_color(theme::ink()))
                .child(
                    div()
                        .max_w(px(560.))
                        .text_center()
                        .text_size(theme::rem(12.5))
                        .line_height(theme::rem(19.))
                        .text_color(theme::muted())
                        .child(error),
                )
                .child(
                    button("reader-retry")
                        .icon(IconName::RefreshCw)
                        .label(t!("common.try_again"))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.retry_page_render(window, cx);
                        })),
                )
                .into_any_element()
        } else if !spans.is_empty() {
            let mut column = div().flex().flex_col();
            for (index, (top, bottom)) in spans.iter().enumerate() {
                let tile_height = (display.height * (bottom - top)).max(1.0);
                match tiles.get(index).and_then(|tile| tile.clone()) {
                    Some(image) => {
                        column = column.child(selectable_page(
                            image,
                            display.width,
                            tile_height,
                            text.clone(),
                            marks.clone(),
                            TileSpan::new(*top, *bottom),
                            cx.entity(),
                        ));
                    }
                    None => {
                        let mut cell = div()
                            .w(px(display.width))
                            .h(px(tile_height))
                            .bg(theme::page_background());
                        if loading && index == 0 {
                            cell = cell
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(Spinner::new());
                        }
                        column = column.child(cell);
                    }
                }
            }
            let mut page_column = div()
                .relative()
                .shadow_lg()
                .bg(theme::page_background())
                .child(column);
            if let Some(selection_a11y) = selection_a11y {
                page_column = page_column.child(
                    div()
                        .id("reader-selection-a11y")
                        .role(gpui_kit::Role::Label)
                        .absolute()
                        .left(px(0.))
                        .top(px(0.))
                        .w(px(display.width))
                        .h(px(display.height))
                        .aria_active_descendant()
                        .a11y_synthetic_children(move |builder| selection_a11y.push(builder)),
                );
            }
            // Link annotations become transparent click targets over the
            // page. They sit above the page's text handlers and stop the
            // press, so clicking a link activates it instead of starting a
            // selection.
            for (index, link) in links.iter().enumerate() {
                let target = link.target.clone();
                let label: SharedString = match &link.target {
                    LinkTarget::Uri(uri) => uri.clone().into(),
                    LinkTarget::Page(page) => {
                        t!("reader.link_page_tooltip", page = page.saturating_add(1))
                            .into_owned()
                            .into()
                    }
                };
                page_column = page_column.child(
                    div()
                        .id(("pdf-link", index))
                        .absolute()
                        .left(px(link.rect.top_left_x * display.width))
                        .top(px(link.rect.top_left_y * display.height))
                        .w(px(link.rect.width() * display.width))
                        .h(px(link.rect.height() * display.height))
                        .clickable()
                        .aria_label(label.clone())
                        .tooltip({
                            let label = label.clone();
                            move |window, cx| Tooltip::new(label.clone()).build(window, cx)
                        })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.activate_link(target.clone(), window, cx);
                        })),
                );
            }
            if !selecting
                && let Some((start, end)) = selection_bounds
                && end > start
                && let Some(glyphs) = text.get(start..=end)
            {
                const GAP: f32 = 20.0;
                // Span of the selection, in page fractions.
                let mut span = glyphs[0].rect;
                for glyph in &glyphs[1..] {
                    span = span.union(glyph.rect);
                }
                // Centered above the selection, clamped to the page.
                let center = (span.top_left_x + span.bottom_right_x) / 2.0 * display.width;
                let left = (center - POPUP_WIDTH / 2.0)
                    .clamp(8.0, (display.width - POPUP_WIDTH - 8.0).max(8.0));
                // Sit 20px above the selection, or just below it when it
                // starts at the top of the page.
                let above = span.top_left_y * display.height - POPUP_HEIGHT - GAP;
                let top = if above >= 8.0 {
                    above
                } else {
                    (span.bottom_right_y * display.height + GAP)
                        .min((display.height - POPUP_HEIGHT - 8.0).max(8.0))
                };
                let mut swatches = Vec::new();
                for (index, color) in HighlightColor::ALL.into_iter().enumerate() {
                    swatches.push(self.highlight_swatch(
                        index,
                        color,
                        active_colors.contains(&color),
                        cx,
                    ));
                }
                page_column = page_column.child(
                    div()
                        .absolute()
                        .left(px(left))
                        .top(px(top))
                        // Keep the page's own mouse handlers from replacing the
                        // selection under the popup.
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .p(px(POPUP_PAD))
                                .rounded(px(8.))
                                .border_1()
                                .border_color(theme::border())
                                .bg(theme::surface())
                                .shadow_lg()
                                .child(div().flex().items_center().gap_0p5().children(swatches))
                                .child(self.underline_button(last_color, underline_active, cx))
                                .child(div().w(px(1.)).h(px(16.)).mx(px(2.)).bg(theme::border()))
                                .child(self.popup_button(
                                    "copy-selection-popup",
                                    IconName::Copy,
                                    t!("reader.copy"),
                                    Self::on_copy_popup_click,
                                    cx,
                                ))
                                .child(self.popup_button(
                                    "explain-selection-popup",
                                    IconName::Sparkles,
                                    t!("reader.explain_selection"),
                                    Self::on_explain_popup_click,
                                    cx,
                                )),
                        ),
                );
            }
            if let Some(explain) = explain.filter(|explain| explain.page == page) {
                page_column = page_column.child(self.explain_card(explain, display, cx));
            }
            div()
                .flex()
                .justify_center()
                .child(page_column)
                .into_any_element()
        } else {
            let label = if loading {
                t!("reader.rendering_page", page = page + 1).into_owned()
            } else {
                t!("reader.no_page").into_owned()
            };
            div()
                .flex()
                .justify_center()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(px(placeholder_width))
                        .h(px(placeholder_height))
                        .bg(theme::surface())
                        .border_1()
                        .border_color(theme::border())
                        .text_size(theme::rem(12.5))
                        .text_color(theme::faint())
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap_3()
                                .when(loading, |this| this.child(Spinner::new()))
                                .child(label),
                        ),
                )
                .into_any_element()
        };

        let scroll_handle = reader.scroll_handle.clone();
        // Compare the padded page box with the scroll viewport: when the
        // viewport minus the sidebar is below 384px the page area floors at
        // 320px, so the 384px box overflows even though `display.width`
        // equals the floored area.
        let needs_h_scroll = Self::page_needs_h_scroll(page_box_width, page_viewport_width);
        let page_scroll = div()
            .id(scroll_id)
            .flex_1()
            .min_h_0()
            .track_scroll(&scroll_handle)
            .on_scroll(cx.listener(Self::handle_scroll))
            .overflow_scroll()
            .bg(theme::canvas())
            .child(
                div()
                    .w(px(page_box_width))
                    .px(px(PAGE_PADDING_X))
                    .py(px(PAGE_PADDING_Y))
                    .child(page_area),
            )
            .vertical_scrollbar(&scroll_handle);
        let page_scroll = if needs_h_scroll {
            page_scroll.horizontal_scrollbar(&scroll_handle)
        } else {
            page_scroll
        };

        let sidebar = show_sidebar.then(|| {
            self.sidebar(
                &toc,
                &bookmarks,
                sidebar_tab,
                page,
                stored_sidebar_width,
                cx,
            )
        });

        div()
            .key_context("Reader")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(self.reader_header(viewport, cx))
            .child(self.find_bar(cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .on_drag_move::<SidebarResize>(cx.listener(
                        |this, event: &DragMoveEvent<SidebarResize>, window, cx| {
                            this.resize_sidebar(f32::from(event.event.position.x), window, cx);
                        },
                    ))
                    .children(sidebar)
                    .child(page_scroll),
            )
            .child(self.status_bar(t!("reader.status_hint"), None))
    }
    /// One button of the selection popup: a 10%-larger box around a
    /// 10%-larger icon than the stock small icon button.
    fn popup_button(
        &self,
        id: &'static str,
        icon: IconName,
        label: impl Into<SharedString>,
        handler: fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> Button {
        let label: SharedString = label.into();
        button(id)
            .cursor_pointer()
            .tooltip(label.clone())
            .accessibility_label(label)
            .with_size(px(POPUP_BUTTON))
            .py(px(POPUP_BUTTON_PAD))
            .child(Icon::new(icon).with_size(px(POPUP_ICON)).cursor_pointer())
            .on_click(cx.listener(handler))
    }

    /// One color choice in the selection popup: a colored dot, ringed when
    /// that color already covers the whole selection as a highlight.
    fn highlight_swatch(
        &self,
        index: usize,
        color: HighlightColor,
        active: bool,
        cx: &mut Context<Self>,
    ) -> Button {
        let name = highlight_label(color);
        let label: SharedString = if active {
            t!("reader.highlight_remove", color = name)
        } else {
            t!("reader.highlight_apply", color = name)
        }
        .into_owned()
        .into();
        let dot = div()
            .flex()
            .items_center()
            .justify_center()
            .size(px(POPUP_DOT + 4.0))
            .rounded_full()
            .cursor_pointer()
            .when(active, |this| this.border_1().border_color(theme::ink()))
            .child(
                div()
                    .size(px(POPUP_DOT))
                    .rounded_full()
                    .cursor_pointer()
                    .bg(theme::highlight_swatch(color)),
            );
        button(("highlight-swatch", index))
            .ghost()
            .cursor_pointer()
            .tooltip(label.clone())
            .accessibility_label(label)
            .with_size(px(POPUP_SWATCH))
            .p_0()
            .rounded_full()
            .child(dot)
            .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                this.toggle_highlight(color, cx);
            }))
    }

    /// The popup's underline action: underlines the selection in the
    /// last-used color, ringed when that underline already covers it.
    fn underline_button(
        &self,
        color: HighlightColor,
        active: bool,
        cx: &mut Context<Self>,
    ) -> Button {
        let name = highlight_label(color);
        let label: SharedString = if active {
            t!("reader.underline_remove", color = name)
        } else {
            t!("reader.underline_apply", color = name)
        }
        .into_owned()
        .into();
        let glyph = div()
            .flex()
            .items_center()
            .justify_center()
            .size(px(POPUP_DOT + 4.0))
            .rounded_full()
            .when(active, |this| this.border_1().border_color(theme::ink()))
            .child(
                div()
                    .text_size(theme::rem(12.))
                    .font_weight(theme::WEIGHT_SEMIBOLD)
                    .text_color(theme::ink())
                    .border_b(px(1.5))
                    // The bar previews the color the underline will use.
                    .border_color(theme::underline(color))
                    .child("U"),
            );
        button("annotation-underline")
            .ghost()
            .cursor_pointer()
            .tooltip(label.clone())
            .accessibility_label(label)
            // The ring shows whether the click removes; assistive tech gets
            // the pressed state too.
            .toggled(active)
            .with_size(px(POPUP_SWATCH))
            .p_0()
            .rounded_full()
            .child(glyph)
            .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                this.toggle_underline(cx);
            }))
    }

    fn find_bar(&mut self, cx: &mut Context<Self>) -> Div {
        let Some(find) = self.reader.as_ref().and_then(|reader| reader.find.as_ref()) else {
            return div();
        };
        let input = find.input.clone();
        let total = find.matches.len();
        let current = find.current.map(|current| current + 1).unwrap_or(0);
        let searching = find.searching;
        let query = find.query.clone();
        let label = if query.is_empty() {
            String::new()
        } else if total == 0 {
            if searching {
                t!("reader.find_searching").into_owned()
            } else {
                t!("reader.find_no_matches").into_owned()
            }
        } else if searching {
            t!(
                "reader.find_count_searching",
                current = current,
                total = total
            )
            .into_owned()
        } else {
            t!("reader.find_count", current = current, total = total).into_owned()
        };
        let has_matches = total > 0;
        div()
            .flex()
            .items_center()
            .justify_end()
            .gap_1()
            .px(px(20.))
            .py(px(6.))
            .child(Input::new(&input).cleanable(true).w(px(200.)))
            .child(
                div()
                    .min_w(px(64.))
                    .text_center()
                    .text_size(theme::rem(12.))
                    .text_color(theme::muted())
                    .child(label),
            )
            .child(
                icon_button(
                    "find-prev",
                    IconName::ChevronUp,
                    t!("reader.previous_match"),
                )
                .ghost()
                .disabled(!has_matches)
                .cursor_if_enabled(has_matches)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.step_match(-1, window, cx);
                })),
            )
            .child(
                icon_button("find-next", IconName::ChevronDown, t!("reader.next_match"))
                    .ghost()
                    .disabled(!has_matches)
                    .cursor_if_enabled(has_matches)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.step_match(1, window, cx);
                    })),
            )
            .child(
                icon_button("find-close", IconName::Close, t!("reader.close_find"))
                    .ghost()
                    .on_click(cx.listener(|this, _, _, cx| this.close_find(cx))),
            )
    }
}

/// The name of a highlight color, for tooltips and accessibility labels.
fn highlight_label(color: HighlightColor) -> SharedString {
    match color {
        HighlightColor::Red => t!("reader.color_red"),
        HighlightColor::Orange => t!("reader.color_orange"),
        HighlightColor::Yellow => t!("reader.color_yellow"),
        HighlightColor::Green => t!("reader.color_green"),
        HighlightColor::Blue => t!("reader.color_blue"),
        HighlightColor::Purple => t!("reader.color_purple"),
        HighlightColor::Gray => t!("reader.color_gray"),
    }
    .into_owned()
    .into()
}

#[cfg(test)]
mod tests {
    use super::{GenesisApp, PAGE_PADDING_X};

    /// Horizontal page-column geometry the reader renders for a window
    /// `viewport` px wide, a visible sidebar `sidebar` px wide, and a page at
    /// `zoom`: (page area, scroll viewport, padded page box, needs h-scroll).
    fn horizontal_layout(viewport: f32, sidebar: f32, zoom: f32) -> (f32, f32, f32, bool) {
        let page_area = GenesisApp::page_area_width_for(viewport, sidebar);
        let page_width = page_area * zoom;
        let page_viewport = GenesisApp::page_viewport_width_for(viewport, sidebar);
        let page_box = page_area.max(page_width) + PAGE_PADDING_X * 2.0;
        let needs_h_scroll = GenesisApp::page_needs_h_scroll(page_box, page_viewport);
        (page_area, page_viewport, page_box, needs_h_scroll)
    }

    #[test]
    fn narrow_window_with_sidebar_needs_horizontal_scroll() {
        // CR-D-58: a 500px window with the 180px minimum sidebar leaves a
        // 320px scroll viewport (500 - 180), below the 384px page-box
        // threshold. The page area floors at 320px, so the padded box is
        // 384px wide and overflows the viewport by 64px.
        assert_eq!(
            horizontal_layout(500.0, 180.0, 1.0),
            (320.0, 320.0, 384.0, true)
        );

        // The default 288px sidebar reaches the same threshold at a 672px
        // window: the 384px box exactly fills the 384px viewport, so nothing
        // is clipped and no horizontal scrollbar is needed.
        assert_eq!(
            horizontal_layout(672.0, 288.0, 1.0),
            (320.0, 384.0, 384.0, false)
        );

        // Just below the threshold (383px of scroll viewport) the box
        // overflows by 1px; just above it (385px) the page area grows with
        // the viewport and the box fits again.
        assert!(horizontal_layout(671.0, 288.0, 1.0).3);
        assert!(!horizontal_layout(673.0, 288.0, 1.0).3);
        assert!(horizontal_layout(563.0, 180.0, 1.0).3);
        assert!(!horizontal_layout(565.0, 180.0, 1.0).3);

        // Narrowing the window with the default sidebar: the page fits at
        // 673px and overflows once the 384px box no longer fits the 383px
        // viewport. Widening the sidebar at a fixed 600px window crosses from
        // fit into overflow and never reverses while the sidebar grows.
        assert!(!horizontal_layout(700.0, 288.0, 1.0).3);
        assert!(!horizontal_layout(600.0, 180.0, 1.0).3);
        assert!(horizontal_layout(600.0, 288.0, 1.0).3);
        let mut overflowed = false;
        for sidebar in [180.0, 200.0, 240.0, 288.0] {
            let (_, page_viewport, page_box, needs_h_scroll) =
                horizontal_layout(600.0, sidebar, 1.0);
            assert_eq!(needs_h_scroll, page_box > page_viewport + 0.5);
            assert!(
                needs_h_scroll || !overflowed,
                "overflow can't reverse while dragging wider"
            );
            overflowed = needs_h_scroll;
        }
    }

    #[test]
    fn horizontal_scroll_tracks_the_actual_page_box() {
        // At fit zoom on a wide window the padded box matches the viewport.
        assert_eq!(
            horizontal_layout(1200.0, 288.0, 1.0),
            (848.0, 912.0, 912.0, false)
        );

        // Zooming in widens the page box past the viewport.
        assert!(horizontal_layout(1200.0, 288.0, 1.5).3);

        // Zooming out never shrinks the box below the floored page area, so
        // it still fits a wide window...
        assert_eq!(
            horizontal_layout(1200.0, 288.0, 0.5),
            (848.0, 912.0, 912.0, false)
        );
        // ...but a narrow window still overflows at any zoom, because the
        // 384px box is wider than the 320px scroll viewport.
        assert!(horizontal_layout(500.0, 180.0, 0.5).3);

        // With no sidebar the window itself is the viewport: 384px fits a
        // 384px window exactly and 383px overflows at the 320px page floor.
        assert_eq!(
            horizontal_layout(384.0, 0.0, 1.0),
            (320.0, 384.0, 384.0, false)
        );
        assert!(horizontal_layout(383.0, 0.0, 1.0).3);
        assert!(!horizontal_layout(500.0, 0.0, 1.0).3);
    }

    #[test]
    fn horizontal_scroll_has_a_half_pixel_tolerance() {
        assert!(!GenesisApp::page_needs_h_scroll(384.0, 384.0));
        assert!(!GenesisApp::page_needs_h_scroll(384.4, 384.0));
        assert!(GenesisApp::page_needs_h_scroll(384.6, 384.0));
        assert!(GenesisApp::page_needs_h_scroll(384.0, 320.0));
    }
}
