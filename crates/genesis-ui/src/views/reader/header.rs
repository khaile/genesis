//! The reader toolbar.

use gpui_kit::{
    ClickEvent, Context, Div,
    assets::IconName,
    component::{Disableable as _, Selectable as _, button::ButtonVariants as _},
    div,
    prelude::*,
    px,
};
use rust_i18n::t;

use crate::{
    app::{GenesisApp, SidebarTab},
    components::{ButtonCursorExt, button, eyebrow, icon_button, serif_heading, v_divider},
    library_view::reading_percent,
    theme,
};

/// Below this width the toolbar toggle labels no longer fit beside the title,
/// so the header collapses them to icons.
const COMPACT_HEADER_WIDTH: f32 = 1000.;

impl GenesisApp {
    /// The reader toolbar: document identity, panel toggles, and zoom/paging.
    pub(super) fn reader_header(&mut self, width: f32, cx: &mut Context<Self>) -> Div {
        let Some(reader) = self.reader.as_ref() else {
            return div();
        };
        let compact = width < COMPACT_HEADER_WIDTH;
        let title = reader.document.title.clone();
        let file_name = reader.document.file_name.clone();
        let page = reader.page;
        let page_count = reader.page_count;
        let zoom = reader.zoom;
        let sidebar_tab = reader.sidebar_tab;
        let show_sidebar = reader.show_sidebar;
        let is_bookmarked = reader
            .bookmarks
            .iter()
            .any(|bookmark| bookmark.page == page);

        div()
            .flex()
            .items_center()
            .h(px(56.))
            .px(px(20.))
            .border_b_1()
            .border_color(theme::border())
            .bg(theme::paper())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(self.back_button("reader-back", cx))
                    .child(v_divider())
                    .child({
                        let mut contents =
                            button("contents-toggle").ghost().icon(IconName::PanelLeft);
                        if !compact {
                            contents = contents.label(t!("reader.contents"));
                        }
                        contents
                            .selected(show_sidebar && sidebar_tab == SidebarTab::Contents)
                            .tooltip(t!("reader.contents_tooltip"))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.toggle_sidebar(SidebarTab::Contents, window, cx);
                            }))
                    })
                    .child({
                        let mut bookmark =
                            button("bookmark-toggle").ghost().icon(IconName::Bookmark);
                        if !compact {
                            bookmark = bookmark.label(if is_bookmarked {
                                t!("reader.bookmarked")
                            } else {
                                t!("reader.bookmark")
                            });
                        }
                        bookmark
                            .selected(is_bookmarked)
                            .tooltip(t!("reader.bookmark_tooltip"))
                            .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                this.toggle_bookmark(cx);
                            }))
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .min_w_0()
                    .px_4()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .min_w_0()
                            .text_center()
                            .child(serif_heading(title, 21., 23.).truncate())
                            .child(eyebrow(file_name).truncate()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        icon_button("zoom-out", IconName::Minus, t!("reader.zoom_out"))
                            .ghost()
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.change_zoom(0.85, window, cx);
                            })),
                    )
                    .child(
                        div()
                            .w(px(52.))
                            .text_center()
                            .text_size(theme::rem(12.))
                            .text_color(theme::muted())
                            .child(format!("{}%", (zoom * 100.0).round() as i32)),
                    )
                    .child(
                        icon_button("zoom-in", IconName::Plus, t!("reader.zoom_in"))
                            .ghost()
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.change_zoom(1.18, window, cx);
                            })),
                    )
                    .child(
                        icon_button("zoom-reset", IconName::Maximize, t!("reader.fit_page"))
                            .ghost()
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.reset_zoom(window, cx);
                            })),
                    )
                    .child(v_divider().mx_1())
                    .child(
                        icon_button(
                            "page-prev",
                            IconName::ChevronLeft,
                            t!("reader.previous_page"),
                        )
                        .ghost()
                        .disabled(page == 0)
                        .cursor_if_enabled(page > 0)
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| {
                                this.change_page(-1, window, cx);
                            },
                        )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .min_w(px(72.))
                            .text_center()
                            .child(
                                div()
                                    .text_size(theme::rem(12.))
                                    .text_color(theme::muted())
                                    .child(if page_count > 0 {
                                        format!("{} / {page_count}", page + 1)
                                    } else {
                                        format!("{}", page + 1)
                                    }),
                            )
                            .when_some(reading_percent(page, page_count), |this, percent| {
                                this.child(
                                    div()
                                        .text_size(theme::rem(10.5))
                                        .line_height(theme::rem(13.))
                                        .text_color(theme::faint())
                                        .child(format!("{percent}%")),
                                )
                            }),
                    )
                    .child(
                        icon_button("page-next", IconName::ChevronRight, t!("reader.next_page"))
                            .ghost()
                            .disabled(page_count == 0 || page + 1 >= page_count)
                            .cursor_if_enabled(page_count > 0 && page + 1 < page_count)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.change_page(1, window, cx);
                            })),
                    ),
            )
    }
}
