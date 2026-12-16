//! The page reader.

use std::{collections::HashSet, rc::Rc, sync::Arc};

use gpui_kit::{
    Axis, Bounds, Canvas, ClickEvent, Context, Corners, CursorStyle, DispatchPhase, Div,
    DragMoveEvent, Entity, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Point, RenderImage, Window,
    assets::IconName,
    base::{HandleEdge, ResizeHandleState, resize_handle},
    canvas,
    component::{
        Disableable as _, Icon, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::Input,
        scroll::ScrollableElement as _,
        spinner::Spinner,
        tab::{Tab, TabBar},
        tooltip::Tooltip,
    },
    div, fill, point,
    prelude::*,
    px, size, white,
};

use crate::{
    app::{GenesisApp, SidebarTab},
    components::eyebrow,
    theme,
};
use genesis_core::db::Bookmark;
use genesis_pdf::{text_layer::TextGlyph, toc::TocEntry};

impl GenesisApp {
    pub(crate) fn render_reader(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let Some(reader) = self.reader.as_ref() else {
            return div();
        };
        let title = reader.document.title.clone();
        let file_name = reader.document.file_name.clone();
        let page = reader.page;
        let page_count = reader.page_count;
        let zoom = reader.zoom;
        let tiles = reader.tiles.clone();
        let spans: Vec<(f32, f32)> = reader.layout.spans().collect();
        let text = reader.text.clone();
        let selection = reader.selection.map(|selection| selection.range());
        let selection_head = reader.selection.map(|selection| selection.head);
        let selecting = reader.selecting;
        let marks = PageMarks {
            selection,
            matches: reader
                .find
                .as_ref()
                .map(|find| {
                    find.matches
                        .iter()
                        .enumerate()
                        .filter(|(_, matched)| matched.page == page)
                        .map(|(index, matched)| {
                            (matched.start, matched.end, Some(index) == find.current)
                        })
                        .collect()
                })
                .unwrap_or_default(),
        };
        let display_width = reader.display_width;
        let display_height = reader.display_height;
        let loading = reader.loading;
        let error = reader.error.clone();
        let bookmarks = reader.bookmarks.clone();
        let toc = reader.toc.clone();
        let sidebar_tab = reader.sidebar_tab;
        let show_sidebar = reader.show_sidebar;
        let stored_sidebar_width = reader.sidebar_width;
        let scroll_id = format!("reader-scroll-{page}");
        let is_bookmarked = bookmarks.iter().any(|bookmark| bookmark.page == page);

        let viewport = f32::from(window.bounds().size.width);
        let page_area_width = self.page_area_width(viewport);
        let placeholder_width = if display_width > 0.0 {
            display_width
        } else {
            page_area_width * zoom
        };
        let placeholder_height = if display_height > 0.0 {
            display_height
        } else {
            placeholder_width * 1.32
        };

        let page_area = if let Some(error) = error {
            div()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_4()
                .w_full()
                .py(px(80.))
                .child(
                    div()
                        .font_family(theme::SERIF)
                        .text_size(theme::rem(24.))
                        .text_color(theme::ink())
                        .child("This page could not be rendered."),
                )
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
                    Button::new("reader-retry")
                        .cursor_pointer()
                        .icon(IconName::RefreshCw)
                        .label("Try again")
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.retry_page_render(window, cx);
                        })),
                )
                .into_any_element()
        } else if !spans.is_empty() {
            let mut column = div().flex().flex_col();
            for (index, (top, bottom)) in spans.iter().enumerate() {
                let tile_height = (display_height * (bottom - top)).max(1.0);
                match tiles.get(index).and_then(|tile| tile.clone()) {
                    Some(image) => {
                        column = column.child(selectable_page(
                            image,
                            display_width,
                            tile_height,
                            text.clone(),
                            marks.clone(),
                            (*top, *bottom),
                            cx.entity(),
                        ));
                    }
                    None => {
                        let mut cell = div().w(px(display_width)).h(px(tile_height)).bg(white());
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
            let mut page_column = div().relative().shadow_lg().bg(white()).child(column);
            if !selecting
                && selection.is_some_and(|(start, end)| end > start)
                && let Some(glyph) = selection_head.and_then(|head| text.get(head))
            {
                const POPUP: f32 = 30.0;
                // Sit next to the end of the selection: to the right of the
                // cursor when there is room, otherwise to its left.
                let right = glyph.rect[2] * display_width + 6.0;
                let left = if right + POPUP <= display_width - 8.0 {
                    right
                } else {
                    (glyph.rect[0] * display_width - POPUP - 6.0)
                        .clamp(8.0, (display_width - POPUP - 8.0).max(8.0))
                };
                let above = glyph.rect[1] * display_height - POPUP - 4.0;
                let top = if above >= 8.0 {
                    above
                } else {
                    (glyph.rect[3] * display_height + 4.0)
                        .min((display_height - POPUP - 8.0).max(8.0))
                };
                page_column = page_column.child(
                    div()
                        .absolute()
                        .left(px(left))
                        .top(px(top))
                        // Keep the page's own mouse handlers from replacing the
                        // selection under the popup.
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            Button::new("copy-selection-popup")
                                .cursor_pointer()
                                .icon(IconName::Copy)
                                .tooltip("Copy")
                                .small()
                                .on_click(cx.listener(Self::on_copy_popup_click)),
                        ),
                );
            }
            div()
                .flex()
                .justify_center()
                .min_w_full()
                .child(page_column)
                .into_any_element()
        } else {
            let label = if loading {
                format!("Rendering page {}…", page + 1)
            } else {
                "No page loaded.".to_string()
            };
            div()
                .flex()
                .justify_center()
                .min_w_full()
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
        let needs_h_scroll = display_width > page_area_width + 0.5;
        let page_scroll = div()
            .id(scroll_id)
            .flex_1()
            .min_h_0()
            .track_scroll(&scroll_handle)
            .on_scroll(cx.listener(Self::handle_scroll))
            .overflow_scroll()
            .bg(theme::canvas())
            .px(px(32.))
            .py(px(36.))
            .child(page_area)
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
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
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
                            .child(
                                Button::new("reader-back")
                                    .ghost()
                                    .cursor_pointer()
                                    .icon(IconName::ArrowLeft)
                                    .label("Library")
                                    .on_click(cx.listener(Self::on_back_click)),
                            )
                            .child(div().h(px(22.)).w(px(1.)).bg(theme::border()))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .min_w_0()
                                    .max_w(px(300.))
                                    .child(
                                        div()
                                            .font_family(theme::SERIF)
                                            .text_size(theme::rem(21.))
                                            .line_height(theme::rem(23.))
                                            .truncate()
                                            .child(title),
                                    )
                                    .child(eyebrow(file_name).truncate()),
                            )
                            .child(div().h(px(22.)).w(px(1.)).bg(theme::border()))
                            .child(
                                Button::new("contents-toggle")
                                    .ghost()
                                    .cursor_pointer()
                                    .icon(IconName::PanelLeft)
                                    .label("Contents")
                                    .selected(show_sidebar && sidebar_tab == SidebarTab::Contents)
                                    .tooltip("Toggle contents (c)")
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.toggle_sidebar(SidebarTab::Contents, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("bookmark-toggle")
                                    .ghost()
                                    .cursor_pointer()
                                    .icon(IconName::Bookmark)
                                    .label(if is_bookmarked {
                                        "Bookmarked"
                                    } else {
                                        "Bookmark"
                                    })
                                    .selected(is_bookmarked)
                                    .tooltip("Bookmark this page (b)")
                                    .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                        this.toggle_bookmark(cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new("zoom-out")
                                    .ghost()
                                    .cursor_pointer()
                                    .icon(IconName::Minus)
                                    .tooltip("Zoom out")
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
                                Button::new("zoom-in")
                                    .ghost()
                                    .cursor_pointer()
                                    .icon(IconName::Plus)
                                    .tooltip("Zoom in")
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.change_zoom(1.18, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("zoom-reset")
                                    .ghost()
                                    .icon(IconName::Maximize)
                                    .cursor_pointer()
                                    .tooltip("Fit page (f)")
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.reset_zoom(window, cx);
                                    })),
                            )
                            .child(div().h(px(22.)).w(px(1.)).mx_1().bg(theme::border()))
                            .child(
                                Button::new("page-prev")
                                    .ghost()
                                    .icon(IconName::ChevronLeft)
                                    .tooltip("Previous page")
                                    .disabled(page == 0)
                                    .when(page > 0, |this| this.cursor_pointer())
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.change_page(-1, window, cx);
                                    })),
                            )
                            .child(
                                div()
                                    .min_w(px(72.))
                                    .text_center()
                                    .text_size(theme::rem(12.))
                                    .text_color(theme::muted())
                                    .child(if page_count > 0 {
                                        format!("{} / {page_count}", page + 1)
                                    } else {
                                        format!("{}", page + 1)
                                    }),
                            )
                            .child(
                                Button::new("page-next")
                                    .ghost()
                                    .icon(IconName::ChevronRight)
                                    .tooltip("Next page")
                                    .disabled(page_count == 0 || page + 1 >= page_count)
                                    .when(page_count > 0 && page + 1 < page_count, |this| {
                                        this.cursor_pointer()
                                    })
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.change_page(1, window, cx);
                                    })),
                            ),
                    ),
            )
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
            .child(self.status_bar(
                "← → pages · f fit · c contents · b bookmark · m marks · ⌘F find · ⌘C copy · esc library",
            ))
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
                "Searching…".to_string()
            } else {
                "No matches".to_string()
            }
        } else if searching {
            format!("{current} of {total}+")
        } else {
            format!("{current} of {total}")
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
                Button::new("find-prev")
                    .ghost()
                    .icon(IconName::ChevronUp)
                    .tooltip("Previous match (⇧Enter)")
                    .disabled(!has_matches)
                    .when(has_matches, |this| this.cursor_pointer())
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.step_match(-1, window, cx);
                    })),
            )
            .child(
                Button::new("find-next")
                    .ghost()
                    .icon(IconName::ChevronDown)
                    .tooltip("Next match (Enter)")
                    .disabled(!has_matches)
                    .when(has_matches, |this| this.cursor_pointer())
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.step_match(1, window, cx);
                    })),
            )
            .child(
                Button::new("find-close")
                    .ghost()
                    .cursor_pointer()
                    .icon(IconName::Close)
                    .tooltip("Close find")
                    .on_click(cx.listener(|this, _, _, cx| this.close_find(cx))),
            )
    }

    fn sidebar(
        &self,
        toc: &[TocEntry],
        bookmarks: &[Bookmark],
        tab: SidebarTab,
        current_page: u32,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let contents_active = tab == SidebarTab::Contents;
        let count = if contents_active {
            toc.len()
        } else {
            bookmarks.len()
        };

        let tabs = TabBar::new("sidebar-tabs")
            .segmented()
            .small()
            .selected_index(if contents_active { 0 } else { 1 })
            .child(
                Tab::new()
                    .label("Contents")
                    .cursor_pointer()
                    .tooltip(|window, cx| Tooltip::new("Document outline").build(window, cx)),
            )
            .child(
                Tab::new()
                    .label("Marks")
                    .cursor_pointer()
                    .tooltip(|window, cx| Tooltip::new("Bookmarked pages").build(window, cx)),
            )
            .on_click(cx.listener(|this, index: &usize, window, cx| {
                let tab = if *index == 0 {
                    SidebarTab::Contents
                } else {
                    SidebarTab::Bookmarks
                };
                this.switch_sidebar_tab(tab, window, cx);
            }));

        let body = if contents_active {
            self.contents_list(toc, current_page, cx)
        } else {
            self.bookmarks_list(bookmarks, cx)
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
            return div()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .px(px(16.))
                .py(px(28.))
                .text_center()
                .child(
                    div()
                        .text_size(theme::rem(12.))
                        .text_color(theme::muted())
                        .child("This PDF has no table of contents."),
                )
                .child(
                    div()
                        .text_size(theme::rem(11.))
                        .line_height(theme::rem(17.))
                        .text_color(theme::faint())
                        .child("You can still bookmark pages with b."),
                );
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
                        .when(clickable || has_children, |element| {
                            element.cursor_pointer()
                        })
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
                                            .cursor_pointer()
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
                                .child(format!("{}", page + 1))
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
            return div()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .px(px(16.))
                .py(px(28.))
                .text_center()
                .child(
                    div()
                        .text_size(theme::rem(12.))
                        .text_color(theme::muted())
                        .child("No bookmarks yet."),
                )
                .child(
                    div()
                        .text_size(theme::rem(11.))
                        .line_height(theme::rem(17.))
                        .text_color(theme::faint())
                        .child("Press b or use the Bookmark button to mark a page."),
                );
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
                    .cursor_pointer()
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
                                    .child(format!("Page {}", page + 1)),
                            ),
                    )
                    .child(
                        div()
                            .id(format!("bookmark-remove-{index}"))
                            .px(px(4.))
                            .rounded(px(3.))
                            .text_size(theme::rem(14.))
                            .text_color(theme::faint())
                            .cursor_pointer()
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

/// Paint one inclusive glyph range, merging neighbours into line runs so the
/// highlight has no seams between glyphs.
#[allow(clippy::too_many_arguments)]
fn paint_glyph_range(
    window: &mut Window,
    glyphs: &[TextGlyph],
    (start, end): (usize, usize),
    (tile_top, tile_bottom): (f32, f32),
    span: f32,
    bounds: Bounds<Pixels>,
    color: gpui_kit::Hsla,
) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let mut runs: Vec<[f32; 4]> = Vec::new();
    for glyph in glyphs.iter().take(end + 1).skip(start) {
        let center = (glyph.rect[1] + glyph.rect[3]) / 2.0;
        if center < tile_top || center >= tile_bottom {
            continue;
        }
        let [x0, y0, x1, y1] = glyph.rect;
        if let Some(run) = runs.last_mut() {
            let same_line = y0 < run[3] && y1 > run[1];
            let gap = x0 - run[2];
            // Bridge spaces inside a line, but not a column gutter.
            let bridge = (run[3] - run[1]).max(y1 - y0);
            if same_line && gap <= bridge {
                run[0] = run[0].min(x0);
                run[1] = run[1].min(y0);
                run[2] = run[2].max(x1);
                run[3] = run[3].max(y1);
                continue;
            }
        }
        runs.push([x0, y0, x1, y1]);
    }
    for [x0, y0, x1, y1] in runs {
        let top = (y0 - tile_top) / span;
        let bottom = (y1 - tile_top) / span;
        let origin = point(
            bounds.left() + px(x0 * width),
            bounds.top() + px(top * height),
        );
        let quad_size = size(px((x1 - x0) * width), px((bottom - top) * height));
        window.paint_quad(fill(Bounds::new(origin, quad_size), color));
    }
}

/// Text ranges painted over a page tile: the user's selection and search hits.
#[derive(Clone, Default)]
struct PageMarks {
    selection: Option<(usize, usize)>,
    /// Inclusive glyph ranges, with whether each match is the active one.
    matches: Vec<(usize, usize, bool)>,
}

/// A rendered page with an invisible text layer: drag to select, ⌘C to copy.
fn selectable_page(
    image: Arc<RenderImage>,
    display_width: f32,
    display_height: f32,
    glyphs: Arc<Vec<TextGlyph>>,
    marks: PageMarks,
    (tile_top, tile_bottom): (f32, f32),
    entity: Entity<GenesisApp>,
) -> Canvas<Bounds<Pixels>> {
    let span = (tile_bottom - tile_top).max(f32::EPSILON);
    canvas(
        move |bounds, _window, _cx| bounds,
        move |bounds, _prepaint, window, _cx| {
            if let Err(error) =
                window.paint_image(bounds, bounds, Corners::default(), image, 0, false)
            {
                tracing::error!(%error, "could not paint the PDF page");
            }

            // Search hits first, the active one on top, then the selection.
            for active in [false, true] {
                for (start, end, is_active) in marks.matches.iter() {
                    if *is_active != active {
                        continue;
                    }
                    let color = if active {
                        theme::accent_soft(0.45)
                    } else {
                        theme::accent_soft(0.16)
                    };
                    paint_glyph_range(
                        window,
                        &glyphs,
                        (*start, *end),
                        (tile_top, tile_bottom),
                        span,
                        bounds,
                        color,
                    );
                }
            }
            if let Some(selection) = marks.selection {
                paint_glyph_range(
                    window,
                    &glyphs,
                    selection,
                    (tile_top, tile_bottom),
                    span,
                    bounds,
                    theme::accent_soft(0.28),
                );
            }

            if glyphs.is_empty() {
                return;
            }

            let down_entity = entity.clone();
            let down_glyphs = glyphs.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, _window, cx| {
                if phase != DispatchPhase::Bubble
                    || event.button != MouseButton::Left
                    || !bounds.contains(&event.position)
                {
                    return;
                }
                let index = hit_test(&down_glyphs, bounds, event.position, tile_top, span);
                down_entity.update(cx, |app, cx| app.begin_selection(index, cx));
            });

            let move_entity = entity.clone();
            let move_glyphs = glyphs.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _window, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                // Every tile registers this handler, so only the tile that
                // owns the selection anchor may extend it.
                let anchor_here = move_entity.read_with(cx, |app: &GenesisApp, _| {
                    let Some(reader) = app.reader.as_ref() else {
                        return false;
                    };
                    reader.selecting
                        && reader.selection.is_some_and(|selection| {
                            move_glyphs.get(selection.anchor).is_none_or(|glyph| {
                                let center = (glyph.rect[1] + glyph.rect[3]) / 2.0;
                                center >= tile_top && center < tile_bottom
                            })
                        })
                });
                if !anchor_here {
                    return;
                }
                let position = point(
                    event.position.x.clamp(bounds.left(), bounds.right()),
                    event.position.y.clamp(bounds.top(), bounds.bottom()),
                );
                let index = hit_test(&move_glyphs, bounds, position, tile_top, span);
                move_entity.update(cx, |app, cx| app.extend_selection(index, cx));
            });

            let up_entity = entity;
            window.on_mouse_event(move |_: &MouseUpEvent, phase, _window, cx| {
                if phase == DispatchPhase::Bubble {
                    up_entity.update(cx, |app, cx| app.end_selection(cx));
                }
            });
        },
    )
    .w(px(display_width))
    .h(px(display_height))
    .cursor(CursorStyle::IBeam)
}

/// Find the glyph under a point, falling back to the closest one so dragging
/// into whitespace still extends the selection sensibly.
fn hit_test(
    glyphs: &[TextGlyph],
    bounds: Bounds<Pixels>,
    position: Point<Pixels>,
    tile_top: f32,
    span: f32,
) -> usize {
    if glyphs.is_empty() {
        return 0;
    }
    let width = f32::from(bounds.size.width).max(1.0);
    let height = f32::from(bounds.size.height).max(1.0);
    let x = (f32::from(position.x - bounds.left()) / width).clamp(0.0, 1.0);
    let local_y = (f32::from(position.y - bounds.top()) / height).clamp(0.0, 1.0);
    let y = tile_top + local_y * span;

    let mut best: Option<(usize, f32)> = None;
    for (index, glyph) in glyphs.iter().enumerate() {
        if glyph.contains(x, y) {
            let area = (glyph.rect[2] - glyph.rect[0]) * (glyph.rect[3] - glyph.rect[1]);
            if best.is_none_or(|(_, best_area)| area < best_area) {
                best = Some((index, area));
            }
        }
    }
    if let Some((index, _)) = best {
        return index;
    }

    glyphs
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| {
            glyph_distance(a, x, y)
                .partial_cmp(&glyph_distance(b, x, y))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|(index, _)| index)
        .unwrap_or(0)
}

fn glyph_distance(glyph: &TextGlyph, x: f32, y: f32) -> f32 {
    let (center_x, center_y) = glyph.center();
    let horizontal = if x < glyph.rect[0] {
        glyph.rect[0] - x
    } else if x > glyph.rect[2] {
        x - glyph.rect[2]
    } else {
        0.0
    };
    (center_y - y).abs() * 4.0 + horizontal + (center_x - x).abs() * 0.05
}

/// Drag payload for the sidebar's resize handle.
#[derive(Clone, Copy)]
struct SidebarResize;

impl Render for SidebarResize {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Which outline entries are visible with the given entries collapsed.
///
/// A collapsed entry hides the entries that follow it at a greater depth,
/// until one at its depth or shallower starts the next branch.
fn visible_toc_entries(toc: &[TocEntry], collapsed: &HashSet<usize>) -> Vec<bool> {
    let mut visible = Vec::with_capacity(toc.len());
    let mut hidden_below: Option<u16> = None;
    for (index, entry) in toc.iter().enumerate() {
        if hidden_below.is_some_and(|depth| entry.depth <= depth) {
            hidden_below = None;
        }
        let hidden = hidden_below.is_some();
        visible.push(!hidden);
        if !hidden
            && collapsed.contains(&index)
            && toc
                .get(index + 1)
                .is_some_and(|next| next.depth > entry.depth)
        {
            hidden_below = Some(entry.depth);
        }
    }
    visible
}

/// The single outline entry that represents `current_page`.
///
/// Several entries can start on one page (short sections often do). The entry
/// the reader arrived through wins; otherwise the last entry that started at or
/// before the page is the section being read.
fn active_toc_entry(toc: &[TocEntry], current_page: u32, selected: Option<usize>) -> Option<usize> {
    if let Some(index) = selected
        && toc
            .get(index)
            .is_some_and(|entry| entry.page == Some(current_page))
    {
        return Some(index);
    }
    toc.iter()
        .enumerate()
        .filter(|(_, entry)| entry.page.is_some_and(|page| page <= current_page))
        .map(|(index, _)| index)
        .next_back()
}

#[cfg(test)]
mod tests {
    use super::{active_toc_entry, visible_toc_entries};
    use genesis_pdf::toc::TocEntry;
    use std::collections::HashSet;

    fn entry(title: &str, depth: u16) -> TocEntry {
        TocEntry {
            title: title.to_string(),
            page: None,
            depth,
        }
    }

    fn page_entry(title: &str, page: u32) -> TocEntry {
        TocEntry {
            title: title.to_string(),
            page: Some(page),
            depth: 1,
        }
    }

    #[test]
    fn one_entry_is_active_per_page() {
        let toc = vec![
            page_entry("One", 0),
            page_entry("Two", 2),
            page_entry("Three", 2),
            page_entry("Four", 4),
        ];
        assert_eq!(active_toc_entry(&toc, 0, None), Some(0));
        assert_eq!(active_toc_entry(&toc, 1, None), Some(0));
        // Entries sharing a page collapse to the last one that started there.
        assert_eq!(active_toc_entry(&toc, 2, None), Some(2));
        assert_eq!(active_toc_entry(&toc, 3, None), Some(2));
    }

    #[test]
    fn the_entry_clicked_wins_over_its_page_neighbours() {
        let toc = vec![
            page_entry("Two", 2),
            page_entry("Three", 2),
            page_entry("Four", 4),
        ];
        assert_eq!(active_toc_entry(&toc, 2, Some(0)), Some(0));
        assert_eq!(active_toc_entry(&toc, 2, Some(1)), Some(1));
        // A stale selection from another page is ignored.
        assert_eq!(active_toc_entry(&toc, 4, Some(0)), Some(2));
    }

    #[test]
    fn collapsing_an_entry_hides_its_descendants() {
        let toc = vec![
            entry("One", 0),
            entry("One A", 1),
            entry("One A i", 2),
            entry("One B", 1),
            entry("Two", 0),
        ];
        let mut collapsed = HashSet::new();
        assert_eq!(visible_toc_entries(&toc, &collapsed), vec![true; 5]);

        collapsed.insert(0);
        assert_eq!(
            visible_toc_entries(&toc, &collapsed),
            vec![true, false, false, false, true]
        );

        collapsed.insert(3);
        collapsed.remove(&0);
        assert_eq!(
            visible_toc_entries(&toc, &collapsed),
            vec![true, true, true, true, true]
        );
    }

    #[test]
    fn collapsing_a_leaf_changes_nothing() {
        let toc = vec![entry("One", 0), entry("Two", 0)];
        let collapsed = HashSet::from([0]);
        assert_eq!(visible_toc_entries(&toc, &collapsed), vec![true, true]);
    }
}
