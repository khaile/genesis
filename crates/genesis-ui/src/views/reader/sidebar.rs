//! The reader sidebar: contents, bookmarks, and its resize handle.

use std::rc::Rc;

use gpui_kit::{
    Axis, ClickEvent, Context, Div, Window,
    assets::IconName,
    base::{HandleEdge, ResizeHandleState, resize_handle},
    component::{
        Icon, Sizable as _,
        scroll::ScrollableElement as _,
        tab::{Tab, TabBar},
        tooltip::Tooltip,
    },
    div,
    prelude::*,
    px,
};
use rust_i18n::t;

use genesis_core::db::Bookmark;
use genesis_pdf::toc::TocEntry;

use crate::{
    app::{GenesisApp, SidebarTab},
    components::{ClickableExt, sidebar_placeholder},
    theme,
};

use super::outline::{active_toc_entry, visible_toc_entries};

impl GenesisApp {
    pub(super) fn sidebar(
        &self,
        toc: &[TocEntry],
        bookmarks: &[Bookmark],
        tab: SidebarTab,
        current_page: u32,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let count = match tab {
            SidebarTab::Contents => toc.len(),
            SidebarTab::Bookmarks => bookmarks.len(),
        };

        let tabs = TabBar::new("sidebar-tabs")
            .segmented()
            .small()
            .selected_index(match tab {
                SidebarTab::Contents => 0,
                SidebarTab::Bookmarks => 1,
            })
            .child(
                Tab::new()
                    .label(t!("reader.contents"))
                    .clickable()
                    .tooltip(|window, cx| {
                        Tooltip::new(t!("reader.contents_outline_tooltip").into_owned())
                            .build(window, cx)
                    }),
            )
            .child(
                Tab::new()
                    .label(t!("reader.marks"))
                    .clickable()
                    .tooltip(|window, cx| {
                        Tooltip::new(t!("reader.marks_tooltip").into_owned()).build(window, cx)
                    }),
            )
            .on_click(cx.listener(|this, index: &usize, window, cx| {
                let tab = if *index == 0 {
                    SidebarTab::Contents
                } else {
                    SidebarTab::Bookmarks
                };
                this.switch_sidebar_tab(tab, window, cx);
            }));

        let body = match tab {
            SidebarTab::Contents => self.contents_list(toc, current_page, cx),
            SidebarTab::Bookmarks => self.bookmarks_list(bookmarks, cx),
        };

        div()
            .relative()
            .w(px(width))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .bg(theme::paper())
            .border_r_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .h(px(40.))
                    .px(px(10.))
                    .border_b_1()
                    .border_color(theme::border())
                    .child(tabs)
                    .child(
                        div()
                            .text_size(theme::rem(10.5))
                            .text_color(theme::faint())
                            .child(format!("{count}")),
                    ),
            )
            .child(
                div()
                    .id("sidebar-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .p(px(8.))
                    .child(body),
            )
            // Last child so the handle paints above the list and its
            // scrollbar; otherwise the scrollbar owns the hover and the
            // resize cursor never appears on the sidebar edge.
            .child(
                resize_handle("sidebar-resize", Axis::Horizontal)
                    .inside(HandleEdge::Trailing)
                    .with_appearance(Rc::new(|handle, _, _| {
                        let color = match handle.state() {
                            ResizeHandleState::Idle => theme::border(),
                            ResizeHandleState::Hovered => theme::accent_soft(0.55),
                            _ => theme::accent_soft(0.9),
                        };
                        Some(div().h_full().w(px(1.)).bg(color).into_any_element())
                    }))
                    .on_drag(SidebarResize, |drag, _, _, cx| cx.new(|_| *drag)),
            )
    }
    fn contents_list(&self, toc: &[TocEntry], current_page: u32, cx: &mut Context<Self>) -> Div {
        if toc.is_empty() {
            return sidebar_placeholder(t!("reader.no_toc"), t!("reader.no_toc_hint"));
        }

        let selected = self.reader.as_ref().and_then(|reader| reader.active_toc);
        let active = active_toc_entry(toc, current_page, selected);
        let collapsed = self
            .reader
            .as_ref()
            .map(|reader| reader.collapsed_toc.clone())
            .unwrap_or_default();
        let visible = visible_toc_entries(toc, &collapsed);

        div().flex().flex_col().gap(px(1.)).children(
            toc.iter()
                .enumerate()
                .filter(|(index, _)| visible[*index])
                .map(|(index, entry)| {
                    let page = entry.page;
                    let depth = entry.depth as f32;
                    let title = entry.title.clone();
                    let clickable = page.is_some();
                    let current = active == Some(index);
                    let has_children = toc
                        .get(index + 1)
                        .is_some_and(|next| next.depth > entry.depth);
                    let is_collapsed = collapsed.contains(&index);
                    div()
                        .id(format!("toc-row-{index}"))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .pl(px(8. + depth * 12.))
                        .pr(px(8.))
                        .py(px(5.))
                        .rounded(px(4.))
                        .when(clickable || has_children, |element| element.clickable())
                        .hover(|style| style.bg(theme::surface()))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            if let Some(page) = page {
                                this.jump_to_toc_entry(index, page, window, cx);
                            } else if has_children {
                                this.toggle_toc_entry(index, cx);
                            }
                        }))
                        .child(
                            div()
                                .flex_none()
                                .w(px(16.))
                                .h(px(16.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(has_children, |this| {
                                    this.child(
                                        div()
                                            .id(format!("toc-toggle-{index}"))
                                            .size_full()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded(px(3.))
                                            .clickable()
                                            .hover(|style| style.bg(theme::canvas()))
                                            .on_click(cx.listener(
                                                move |this, _: &ClickEvent, _window, cx| {
                                                    cx.stop_propagation();
                                                    this.toggle_toc_entry(index, cx);
                                                },
                                            ))
                                            .child(
                                                Icon::new(if is_collapsed {
                                                    IconName::ChevronRight
                                                } else {
                                                    IconName::ChevronDown
                                                })
                                                .small()
                                                .text_color(theme::faint()),
                                            ),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .line_clamp(2)
                                .text_size(theme::rem(11.5))
                                .font_weight(if entry.depth == 0 {
                                    theme::WEIGHT_MEDIUM
                                } else {
                                    theme::WEIGHT_REGULAR
                                })
                                .text_color(if current {
                                    theme::accent().into()
                                } else if clickable {
                                    theme::ink().into()
                                } else {
                                    theme::faint()
                                })
                                .child(title),
                        )
                        .children(page.map(|page| {
                            div()
                                .text_size(theme::rem(10.))
                                .text_color(if current {
                                    theme::accent().into()
                                } else {
                                    theme::faint()
                                })
                                .child(format!("{}", page.saturating_add(1)))
                        }))
                }),
        )
    }
    fn toggle_toc_entry(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        if !reader.collapsed_toc.remove(&index) {
            reader.collapsed_toc.insert(index);
        }
        cx.notify();
    }
    fn bookmarks_list(&self, bookmarks: &[Bookmark], cx: &mut Context<Self>) -> Div {
        if bookmarks.is_empty() {
            return sidebar_placeholder(t!("reader.no_bookmarks"), t!("reader.no_bookmarks_hint"));
        }

        div()
            .flex()
            .flex_col()
            .gap(px(1.))
            .children(bookmarks.iter().enumerate().map(|(index, bookmark)| {
                let page = bookmark.page;
                div()
                    .id(format!("bookmark-row-{index}"))
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(4.))
                    .clickable()
                    .hover(|style| style.bg(theme::surface()))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.jump_to_page(page, window, cx);
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .w(px(3.))
                                    .h(px(14.))
                                    .rounded_full()
                                    .bg(theme::accent()),
                            )
                            .child(
                                div()
                                    .text_size(theme::rem(12.))
                                    .text_color(theme::ink())
                                    .child(t!("reader.bookmark_page", page = page + 1)),
                            ),
                    )
                    .child(
                        div()
                            .id(format!("bookmark-remove-{index}"))
                            .px(px(4.))
                            .rounded(px(3.))
                            .text_size(theme::rem(14.))
                            .text_color(theme::faint())
                            .clickable()
                            .hover(|style| style.text_color(theme::danger()))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                                cx.stop_propagation();
                                this.remove_bookmark(page, cx);
                            }))
                            .child(Icon::new(IconName::Close).small()),
                    )
            }))
    }
}

/// Drag payload for the sidebar's resize handle.
#[derive(Clone, Copy)]
pub(super) struct SidebarResize;

impl Render for SidebarResize {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}
