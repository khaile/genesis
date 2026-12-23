//! The page reader.

use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

use rune::{
    Cursor, Drag, El, Key, KeyEvent, Phase, ScrollPos, ScrollSpec, SurfaceFit, TextHighlight, Tx,
    col, el, positioned_text, row, text, text_input,
};

use crate::{
    app::{GenesisApp, ReaderState, SidebarTab},
    components::{self, ButtonKind},
    theme,
};
use genesis_pdf::toc::TocEntry;

fn find_edit(app: &mut GenesisApp) -> &mut rune::TextEdit {
    &mut app
        .reader
        .as_mut()
        .expect("find field outside the reader")
        .find
        .as_mut()
        .expect("find field outside the find bar")
        .input
}

impl GenesisApp {
    pub(crate) fn reader_view_el(&self) -> El {
        let scale = self.text_scale();
        let Some(reader) = self.reader.as_ref() else {
            return el();
        };
        let sidebar = if reader.show_sidebar {
            Some(self.sidebar(reader, scale))
        } else {
            None
        };
        let find_height = if reader.find.is_some() {
            crate::app::READER_FIND_BAR_HEIGHT * scale
        } else {
            0.0
        };
        let body = row()
            .key("reader-body")
            .grow(1.0)
            .min_h(0.0)
            // Leave room for the pinned toolbar and find bar.
            .pt(crate::app::READER_TOOLBAR_HEIGHT * scale + find_height)
            .children(sidebar)
            .child(self.page_scroll(reader, find_height));
        // The toolbar and find bar are painted after the scroll area and
        // pinned over it: Rune paints a scroll viewport's overflowing content
        // above earlier siblings, so putting them first would let a scrolled
        // page cover them. The scroll content pads past them instead.
        col()
            .key("reader")
            .grow(1.0)
            .min_h(0.0)
            .child(body)
            .child(
                self.reader_toolbar(reader, scale)
                    .pin(Some(0.0), Some(0.0), Some(0.0), None)
                    .h(crate::app::READER_TOOLBAR_HEIGHT * scale),
            )
            .child(self.find_bar(reader, scale).pin(
                Some(0.0),
                Some(crate::app::READER_TOOLBAR_HEIGHT * scale),
                Some(0.0),
                None,
            ))
            .child(components::status_bar(
                self,
                "← → pages · f fit · c contents · b bookmark · m bookmarks · e explain · ⌘F find · ⌘C copy · esc library",
                None,
            ))
    }

    fn reader_toolbar(&self, reader: &ReaderState, scale: f32) -> El {
        let page = reader.page;
        let page_count = reader.page_count;
        let zoom = reader.zoom;
        let is_bookmarked = reader
            .bookmarks
            .iter()
            .any(|bookmark| bookmark.page == page);
        let contents_shown = reader.show_sidebar && reader.sidebar_tab == SidebarTab::Contents;

        let nav = |key: &'static str, glyph: &'static str, label: &'static str, enabled: bool| {
            let button = components::icon_button(key, glyph, label, ButtonKind::Ghost, scale);
            if enabled {
                button
            } else {
                button.opacity(0.35)
            }
        };

        let compact = self.window_width < 1000.0;
        row()
            .key("reader-toolbar")
            .center_y()
            .h(theme::rem(scale, 56.0))
            .px(theme::rem(scale, 20.0))
            .border_sides([0.0, 0.0, 1.0, 0.0], theme::border())
            .fill(theme::paper())
            .child(
                row()
                    .center_y()
                    .gap(theme::rem(scale, 12.0))
                    .child(
                        components::button("reader-back", "‹ Library", ButtonKind::Ghost, scale)
                            .on_press(|app: &mut GenesisApp, tx: &mut Tx| app.back_to_library(tx)),
                    )
                    .child(el().h(theme::rem(scale, 22.0)).w(1.0).fill(theme::border()))
                    .child(
                        components::button(
                            "contents-toggle",
                            if compact { "▤" } else { "Contents" },
                            ButtonKind::Ghost,
                            scale,
                        )
                        .fill(if contents_shown {
                            theme::accent_soft(0.14)
                        } else {
                            rune::Color::TRANSPARENT
                        })
                        .on_press(|app: &mut GenesisApp, tx: &mut Tx| {
                            app.toggle_sidebar(SidebarTab::Contents, tx)
                        }),
                    )
                    .child(
                        components::button(
                            "bookmark-toggle",
                            if compact {
                                "⚑"
                            } else if is_bookmarked {
                                "Bookmarked"
                            } else {
                                "Bookmark"
                            },
                            ButtonKind::Ghost,
                            scale,
                        )
                        .fill(if is_bookmarked {
                            theme::accent_soft(0.14)
                        } else {
                            rune::Color::TRANSPARENT
                        })
                        .on_press(|app: &mut GenesisApp, tx: &mut Tx| app.toggle_bookmark(tx)),
                    ),
            )
            .child(
                row()
                    .grow(1.0)
                    .min_w(0.0)
                    .justify_center()
                    .center_y()
                    .px(theme::rem(scale, 16.0))
                    .child(
                        col()
                            .gap(theme::rem(scale, 2.0))
                            .min_w(0.0)
                            .items_center()
                            .child(
                                text(reader.document.title.clone())
                                    .font(theme::serif(scale, 21.0, theme::WEIGHT_REGULAR))
                                    .color(theme::ink())
                                    .truncate(),
                            )
                            .child(components::eyebrow(
                                reader.document.file_name.clone(),
                                scale,
                            )),
                    ),
            )
            .child(
                row()
                    .center_y()
                    .gap(theme::rem(scale, 4.0))
                    .child(
                        nav("zoom-out", "−", "Zoom out", true).on_press(
                            |app: &mut GenesisApp, tx: &mut Tx| app.change_zoom(0.85, tx),
                        ),
                    )
                    .child(
                        text(format!("{}%", (zoom * 100.0).round() as i32))
                            .w(theme::rem(scale, 52.0))
                            .font(theme::body(scale, 12.0, theme::WEIGHT_REGULAR))
                            .color(theme::muted()),
                    )
                    .child(
                        nav("zoom-in", "+", "Zoom in", true).on_press(
                            |app: &mut GenesisApp, tx: &mut Tx| app.change_zoom(1.18, tx),
                        ),
                    )
                    .child(
                        nav("zoom-reset", "⤢", "Fit page", true)
                            .on_press(|app: &mut GenesisApp, tx: &mut Tx| app.reset_zoom(tx)),
                    )
                    .child(
                        el().h(theme::rem(scale, 22.0))
                            .w(1.0)
                            .ml(theme::rem(scale, 4.0))
                            .mr(theme::rem(scale, 4.0))
                            .fill(theme::border()),
                    )
                    .child(
                        nav("page-prev", "‹", "Previous page", page > 0)
                            .on_press(|app: &mut GenesisApp, tx: &mut Tx| app.change_page(-1, tx)),
                    )
                    .child(
                        text(if page_count > 0 {
                            format!("{} / {page_count}", page + 1)
                        } else {
                            format!("{}", page + 1)
                        })
                        .min_w(theme::rem(scale, 72.0))
                        .font(theme::body(scale, 12.0, theme::WEIGHT_REGULAR))
                        .color(theme::muted()),
                    )
                    .child(
                        nav(
                            "page-next",
                            "›",
                            "Next page",
                            page_count > 0 && page + 1 < page_count,
                        )
                        .on_press(|app: &mut GenesisApp, tx: &mut Tx| app.change_page(1, tx)),
                    ),
            )
    }

    fn find_bar(&self, reader: &ReaderState, scale: f32) -> El {
        let Some(find) = reader.find.as_ref() else {
            return el();
        };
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
        let nav = |key: &'static str, glyph: &'static str, label: &'static str, enabled: bool| {
            let button = components::icon_button(key, glyph, label, ButtonKind::Ghost, scale);
            if enabled {
                button
            } else {
                button.opacity(0.35)
            }
        };
        row()
            .key("find-bar")
            .center_y()
            .justify_end()
            .gap(theme::rem(scale, 4.0))
            .px(theme::rem(scale, 20.0))
            .py(theme::rem(scale, 6.0))
            .border_sides([0.0, 0.0, 1.0, 0.0], theme::border())
            .fill(theme::paper())
            .child(
                el().w(theme::rem(scale, 200.0)).child(
                    text_input(&find.input, theme::body(scale, 13.0, theme::WEIGHT_REGULAR))
                        .key("find-input")
                        .w_full()
                        .label("Find in document")
                        .on_escape(|app: &mut GenesisApp, _: &mut Tx| app.close_find())
                        .on_edit(find_edit)
                        .on_input_key(
                            |app: &mut GenesisApp, event: &KeyEvent, tx: &mut Tx| -> bool {
                                if event.key == Key::Enter {
                                    app.step_match(if event.mods.shift { -1 } else { 1 }, tx);
                                    return true;
                                }
                                false
                            },
                        ),
                ),
            )
            .child(
                text(label)
                    .min_w(theme::rem(scale, 64.0))
                    .font(theme::body(scale, 12.0, theme::WEIGHT_REGULAR))
                    .color(theme::muted()),
            )
            .child(
                nav("find-prev", "⌃", "Previous match", has_matches)
                    .on_press(|app: &mut GenesisApp, tx: &mut Tx| app.step_match(-1, tx)),
            )
            .child(
                nav("find-next", "⌄", "Next match", has_matches)
                    .on_press(|app: &mut GenesisApp, tx: &mut Tx| app.step_match(1, tx)),
            )
            .child(
                nav("find-close", "✕", "Close find", true)
                    .on_press(|app: &mut GenesisApp, _: &mut Tx| app.close_find()),
            )
    }

    fn sidebar(&self, reader: &ReaderState, scale: f32) -> El {
        let contents_active = reader.sidebar_tab == SidebarTab::Contents;
        let count = if contents_active {
            reader.toc.len()
        } else {
            reader.bookmarks.len()
        };
        let tab = |key: &'static str, label: &'static str, tab: SidebarTab, active: bool| {
            components::button(key, label, ButtonKind::Ghost, scale)
                .fill(if active {
                    theme::surface()
                } else {
                    rune::Color::TRANSPARENT
                })
                .border(
                    1.0,
                    if active {
                        theme::border()
                    } else {
                        rune::Color::TRANSPARENT
                    },
                )
                .on_press(move |app: &mut GenesisApp, _: &mut Tx| app.switch_sidebar_tab(tab))
        };
        let body = if contents_active {
            self.contents_list(reader, scale)
        } else {
            self.bookmarks_list(reader, scale)
        };
        row()
            .key("reader-sidebar")
            .h_full()
            .w(reader.sidebar_width)
            .border_sides([0.0, 1.0, 0.0, 0.0], theme::border())
            .fill(theme::paper())
            .child(
                col()
                    .grow(1.0)
                    .min_h(0.0)
                    .child(
                        row()
                            .center_y()
                            .justify_between()
                            .h(theme::rem(scale, 40.0))
                            .px(theme::rem(scale, 10.0))
                            .border_sides([0.0, 0.0, 1.0, 0.0], theme::border())
                            .child(
                                row()
                                    .center_y()
                                    .gap(theme::rem(scale, 4.0))
                                    .child(tab(
                                        "sidebar-tab-contents",
                                        "Contents",
                                        SidebarTab::Contents,
                                        contents_active,
                                    ))
                                    .child(tab(
                                        "sidebar-tab-marks",
                                        "Marks",
                                        SidebarTab::Bookmarks,
                                        !contents_active,
                                    )),
                            )
                            .child(
                                text(format!("{count}"))
                                    .font(theme::body(scale, 10.5, theme::WEIGHT_REGULAR))
                                    .color(theme::faint()),
                            ),
                    )
                    .child(
                        col()
                            .key("sidebar-list")
                            .grow(1.0)
                            .min_h(0.0)
                            .scroll(ScrollSpec::default())
                            .padding(theme::rem(scale, 8.0))
                            .child(body),
                    ),
            )
            .child(
                el().key("sidebar-resize")
                    .w(theme::rem(scale, 5.0))
                    .h_full()
                    .ml(-theme::rem(scale, 5.0))
                    .cursor(Cursor::ResizeEw)
                    .on_drag(|app: &mut GenesisApp, drag: &mut Drag, tx: &mut Tx| {
                        if drag.phase == Phase::Down {
                            drag.data = app
                                .reader
                                .as_ref()
                                .map(|reader| reader.sidebar_width)
                                .unwrap_or(0.0);
                        }
                        if drag.phase == Phase::Move {
                            app.set_sidebar_width(drag.data + drag.dx, tx);
                        }
                    }),
            )
    }

    fn contents_list(&self, reader: &ReaderState, scale: f32) -> El {
        if reader.toc.is_empty() {
            return col()
                .items_center()
                .gap(theme::rem(scale, 8.0))
                .px(theme::rem(scale, 16.0))
                .py(theme::rem(scale, 28.0))
                .child(
                    text("This PDF has no table of contents.")
                        .font(theme::body(scale, 12.0, theme::WEIGHT_REGULAR))
                        .color(theme::muted()),
                )
                .child(
                    text("You can still bookmark pages with b.")
                        .wrap()
                        .font(theme::body(scale, 11.0, theme::WEIGHT_REGULAR))
                        .color(theme::faint()),
                );
        }

        let active = active_toc_entry(&reader.toc, reader.page, reader.active_toc);
        let visible = visible_toc_entries(&reader.toc, &reader.collapsed_toc);
        let mut list = col().gap(1.0);
        for (index, entry) in reader.toc.iter().enumerate() {
            if !visible[index] {
                continue;
            }
            let page = entry.page;
            let depth = entry.depth as f32;
            let clickable = page.is_some();
            let current = active == Some(index);
            let has_children = reader
                .toc
                .get(index + 1)
                .is_some_and(|next| next.depth > entry.depth);
            let is_collapsed = reader.collapsed_toc.contains(&index);
            let mut toggle_cell = el()
                .w(theme::rem(scale, 16.0))
                .h(theme::rem(scale, 16.0))
                .center();
            if has_children {
                toggle_cell = toggle_cell.child(
                    el().key(format!("toc-toggle-{index}"))
                        .w_full()
                        .h_full()
                        .center()
                        .radius(theme::rem(scale, 3.0))
                        .hover(theme::canvas())
                        .cursor(Cursor::Pointer)
                        .on_press(move |app: &mut GenesisApp, _: &mut Tx| {
                            app.toggle_toc_entry(index)
                        })
                        .child(
                            text(if is_collapsed { "›" } else { "⌄" })
                                .font(theme::body(scale, 10.0, theme::WEIGHT_REGULAR))
                                .color(theme::faint()),
                        ),
                );
            }
            let mut entry_row = row()
                .key(format!("toc-row-{index}"))
                .center_y()
                .justify_between()
                .gap(theme::rem(scale, 8.0))
                .pl(theme::rem(scale, 8.0) + depth * theme::rem(scale, 12.0))
                .pr(theme::rem(scale, 8.0))
                .py(theme::rem(scale, 5.0))
                .radius(theme::rem(scale, 4.0))
                .hover(theme::surface())
                .on_press(move |app: &mut GenesisApp, tx: &mut Tx| {
                    if let Some(page) = page {
                        app.jump_to_toc_entry(index, page, tx);
                    } else if has_children {
                        app.toggle_toc_entry(index);
                    }
                })
                .child(toggle_cell)
                .child(
                    text(entry.title.clone())
                        .grow(1.0)
                        .max_lines(2)
                        .font(theme::body(
                            scale,
                            11.5,
                            if entry.depth == 0 {
                                theme::WEIGHT_MEDIUM
                            } else {
                                theme::WEIGHT_REGULAR
                            },
                        ))
                        .color(if current {
                            theme::accent()
                        } else if clickable {
                            theme::ink()
                        } else {
                            theme::faint()
                        }),
                );
            if let Some(page) = page {
                entry_row = entry_row.child(
                    text(format!("{}", page + 1))
                        .font(theme::body(scale, 10.0, theme::WEIGHT_REGULAR))
                        .color(if current {
                            theme::accent()
                        } else {
                            theme::faint()
                        }),
                );
            }
            list = list.child(entry_row);
        }
        list
    }

    fn bookmarks_list(&self, reader: &ReaderState, scale: f32) -> El {
        if reader.bookmarks.is_empty() {
            return col()
                .items_center()
                .gap(theme::rem(scale, 8.0))
                .px(theme::rem(scale, 16.0))
                .py(theme::rem(scale, 28.0))
                .child(
                    text("No bookmarks yet.")
                        .font(theme::body(scale, 12.0, theme::WEIGHT_REGULAR))
                        .color(theme::muted()),
                )
                .child(
                    text("Press b or use the Bookmark button to mark a page.")
                        .wrap()
                        .font(theme::body(scale, 11.0, theme::WEIGHT_REGULAR))
                        .color(theme::faint()),
                );
        }
        let mut list = col().gap(1.0);
        for (index, bookmark) in reader.bookmarks.iter().enumerate() {
            let page = bookmark.page;
            list = list.child(
                row()
                    .key(format!("bookmark-row-{index}"))
                    .center_y()
                    .justify_between()
                    .px(theme::rem(scale, 10.0))
                    .py(theme::rem(scale, 8.0))
                    .radius(theme::rem(scale, 4.0))
                    .hover(theme::surface())
                    .cursor(Cursor::Pointer)
                    .on_press(move |app: &mut GenesisApp, tx: &mut Tx| app.jump_to_page(page, tx))
                    .child(
                        row()
                            .center_y()
                            .gap(theme::rem(scale, 8.0))
                            .child(
                                el().w(theme::rem(scale, 3.0))
                                    .h(theme::rem(scale, 14.0))
                                    .radius(theme::rem(scale, 2.0))
                                    .fill(theme::accent()),
                            )
                            .child(
                                text(format!("Page {}", page + 1))
                                    .font(theme::body(scale, 12.0, theme::WEIGHT_REGULAR))
                                    .color(theme::ink()),
                            ),
                    )
                    .child(
                        el().key(format!("bookmark-remove-{index}"))
                            .px(theme::rem(scale, 4.0))
                            .radius(theme::rem(scale, 3.0))
                            .hover(theme::danger())
                            .on_press(move |app: &mut GenesisApp, tx: &mut Tx| {
                                app.remove_bookmark(page, tx)
                            })
                            .child(
                                text("✕")
                                    .font(theme::body(scale, 12.0, theme::WEIGHT_REGULAR))
                                    .color(theme::faint()),
                            ),
                    ),
            );
        }
        list
    }

    /// The scrollable page: rendered tiles under a selectable text layer.
    fn page_scroll(&self, reader: &ReaderState, _find_height: f32) -> El {
        let scale = self.text_scale();
        let top_padding = crate::app::reader_top_padding(scale);
        let placeholder_width = if reader.display_width > 0.0 {
            reader.display_width
        } else {
            (self.window_width - crate::app::READER_PADDING).max(320.0) * reader.zoom
        };
        let placeholder_height = if reader.display_height > 0.0 {
            reader.display_height
        } else {
            placeholder_width * 1.32
        };

        let page_area = if let Some(error) = &reader.error {
            col()
                .items_center()
                .justify_center()
                .gap(theme::rem(scale, 16.0))
                .w_full()
                .py(theme::rem(scale, 80.0))
                .child(
                    text("This page could not be rendered.")
                        .font(theme::serif(scale, 24.0, theme::WEIGHT_REGULAR))
                        .color(theme::ink()),
                )
                .child(
                    text(error.clone())
                        .max_w(theme::rem(scale, 560.0))
                        .wrap()
                        .font(theme::body(scale, 12.5, theme::WEIGHT_REGULAR))
                        .color(theme::muted()),
                )
                .child(
                    components::button("reader-retry", "Try again", ButtonKind::Secondary, scale)
                        .on_press(|app: &mut GenesisApp, tx: &mut Tx| app.retry_page_render(tx)),
                )
        } else if reader.layout.tile_count() > 0 && !reader.tiles.is_empty() {
            self.page_column(reader, scale)
        } else {
            let label = if reader.loading {
                format!("Rendering page {}…", reader.page + 1)
            } else {
                "No page loaded.".to_string()
            };
            row().justify_center().w_full().child(
                col()
                    .center()
                    .w(placeholder_width)
                    .h(placeholder_height)
                    .fill(theme::surface())
                    .border(1.0, theme::border())
                    .child(
                        col().items_center().gap(theme::rem(scale, 12.0)).child(
                            text(label)
                                .font(theme::body(scale, 12.5, theme::WEIGHT_REGULAR))
                                .color(theme::faint()),
                        ),
                    ),
            )
        };

        let signal = reader.scroll.clone();
        let layout = reader.layout;
        let display_height = reader.display_height;
        let viewport_height = if reader.viewport[1] > 1.0 {
            reader.viewport[1]
        } else {
            reader.display_height.min(800.0)
        };

        col()
            .key("reader-scroll")
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .fill(theme::canvas())
            .on_layout_tx(|app: &mut GenesisApp, [_, _, width, height], tx| {
                app.reader_viewport(width, height, tx)
            })
            .on_scroll_offset(move |pos: ScrollPos| {
                let mut signal = signal.borrow_mut();
                let now = Instant::now();
                let paused = signal
                    .last_event
                    .is_none_or(|last| now.duration_since(last) >= Duration::from_millis(220));
                signal.last_event = Some(now);
                let offset = pos.offset[1];
                let max = pos.max[1];
                let delta = offset - signal.last_offset;
                signal.last_offset = offset;
                signal.offset = offset;
                signal.max = max;

                // Arm each edge once the reader has actually moved away from it,
                // so opening a page never turns it by itself. Rune's scroll
                // offset grows downward from the top.
                if offset > 48.0 {
                    signal.armed_top = true;
                }
                if max > 0.0 && offset < max - 48.0 {
                    signal.armed_bottom = true;
                }
                let at_top = offset <= 1.0;
                let at_bottom = max > 96.0 && offset >= max - 1.0;
                let cooling_down = signal
                    .last_turn
                    .is_some_and(|last| now.duration_since(last) < Duration::from_millis(150));
                let wants = if at_bottom && signal.armed_bottom && delta > 0.0 {
                    Some(1)
                } else if at_top && signal.armed_top && delta < 0.0 {
                    Some(-1)
                } else {
                    None
                };
                let continuing = wants == Some(signal.last_turn_direction);
                let left_edge = !continuing || paused;
                if let Some(direction) = wants
                    && left_edge
                    && !cooling_down
                {
                    signal.pending_turn = Some(direction);
                    signal.last_turn = Some(now);
                    signal.last_turn_direction = direction;
                    signal.armed_top = false;
                    signal.armed_bottom = false;
                }
                signal.visible = Some(tile_range(
                    &layout,
                    display_height,
                    offset.max(0.0),
                    viewport_height,
                    top_padding,
                ));
                signal.dirty = true;
            })
            .child(
                col()
                    .w_full()
                    .px(theme::rem(scale, 32.0))
                    .pt(top_padding)
                    .pb(theme::rem(scale, 36.0))
                    .child(page_area),
            )
    }

    fn page_column(&self, reader: &ReaderState, scale: f32) -> El {
        let display_width = reader.display_width;
        let display_height = reader.display_height;
        let mut column = col();
        for (index, (top, bottom)) in reader.layout.spans().enumerate() {
            let tile_height = (display_height * (bottom - top)).max(1.0);
            match reader.tiles.get(index).and_then(|tile| tile.as_ref()) {
                Some(image) => {
                    column = column.child(
                        el().key(format!("tile-{index}"))
                            .w(display_width)
                            .h(tile_height)
                            .pixels_fit(image, SurfaceFit::Stretch),
                    );
                }
                None => {
                    let mut cell = el()
                        .w(display_width)
                        .h(tile_height)
                        .fill(rune::Color::WHITE);
                    if reader.loading && index == 0 {
                        cell = cell.center().child(
                            text("Rendering…")
                                .font(theme::body(scale, 12.0, theme::WEIGHT_REGULAR))
                                .color(theme::faint()),
                        );
                    }
                    column = column.child(cell);
                }
            }
        }

        // A box shadow here would be painted as an isolated layer that
        // escapes the scroll viewport's clip and covers the toolbar, so the
        // page gets a hairline border instead.
        let mut page_column = col()
            .key(format!("page-{}", reader.page))
            .w(display_width)
            .fill(rune::Color::WHITE)
            .border(1.0, theme::border())
            .child(column);

        if let Some(layer) = &reader.layer {
            let highlights = self.page_highlights(reader, layer);
            page_column = page_column.child(
                el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .selection_group(true)
                    .caret_browsing(true)
                    .on_selection_change(
                        |app: &mut GenesisApp,
                         change: &rune::SelectionChange,
                         tx: &mut rune::Tx| {
                            app.selection_changed(change, tx)
                        },
                    )
                    .selection_menu(
                        |_app: &GenesisApp,
                         _ctx: &rune::SelectionMenuContext,
                         menu: rune::PopupMenu| {
                            menu.item(rune::PopupItem::new("explain-selection", "Explain"))
                        },
                        |app: &mut GenesisApp,
                         picked: &str,
                         _ctx: &rune::SelectionMenuContext,
                         tx: &mut rune::Tx| {
                            if picked == "explain-selection" {
                                app.explain_selection(tx);
                            }
                        },
                    )
                    .child(
                        positioned_text(&layer.positioned)
                            .key("page-text-layer")
                            .w_full()
                            .h_full()
                            .selection_color(theme::accent_soft(0.28))
                            .text_highlights(highlights),
                    ),
            );
        }
        // Link annotations become transparent click targets over the page.
        // They sit above the page's text handlers and stop the press, so
        // clicking a link activates it instead of starting a selection.
        for (index, link) in reader.links.iter().enumerate() {
            let target = link.target.clone();
            let label = match &link.target {
                genesis_pdf::links::LinkTarget::Uri(uri) => uri.clone(),
                genesis_pdf::links::LinkTarget::Page(page) => {
                    format!("Go to page {}", page + 1)
                }
            };
            page_column = page_column.child(
                el()
                    .key(format!("page-link-{index}"))
                    .pin(
                        Some(link.rect.top_left_x * display_width),
                        Some(link.rect.top_left_y * display_height),
                        None,
                        None,
                    )
                    .w(link.rect.width() * display_width)
                    .h(link.rect.height() * display_height)
                    .cursor(Cursor::Pointer)
                    .label(label)
                    .on_press(move |app: &mut GenesisApp, tx: &mut Tx| {
                        app.activate_link(target.clone(), tx)
                    }),
            );
        }
        page_column = page_column.child(
            el().key("page-overlay")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .overlay_target("page-overlay"),
        );
        if let Some(selection) = reader.selection.as_ref()
            && !selection.dragging
        {
            page_column = page_column.portal(
                "page-overlay",
                self.selection_popup(reader, selection, scale),
            );
        }
        if let Some(explain) = reader
            .explain
            .as_ref()
            .filter(|explain| explain.page == reader.page)
        {
            page_column =
                page_column.portal("page-overlay", self.explain_card(explain, reader, scale));
        }
        row().justify_center().w_full().child(page_column)
    }

    /// The floating Copy / Explain buttons over a finished selection.
    fn selection_popup(
        &self,
        reader: &ReaderState,
        selection: &crate::app::SelectionState,
        scale: f32,
    ) -> El {
        const WIDTH: f32 = 226.0;
        const HEIGHT: f32 = 32.0;
        const GAP: f32 = 4.0;
        let right = selection.anchor.bottom_right_x * reader.display_width + GAP;
        let left = if right + WIDTH <= reader.display_width - 8.0 {
            right
        } else {
            (selection.anchor.top_left_x * reader.display_width - WIDTH - GAP).max(8.0)
        };
        let above = selection.anchor.top_left_y * reader.display_height - HEIGHT - GAP;
        let top = if above >= 8.0 {
            above
        } else {
            selection.anchor.bottom_right_y * reader.display_height + GAP
        };
        el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).child(
            row()
                .key("selection-popup")
                .ml(left)
                .mt(top)
                .h(theme::rem(scale, 34.0))
                .center_y()
                .gap(theme::rem(scale, 2.0))
                .padding(theme::rem(scale, 2.0))
                .radius(theme::rem(scale, 6.0))
                .fill(theme::surface())
                .border(1.0, theme::border())
                .box_shadow(rune::Shadow::core_animation(
                    0.0,
                    theme::rem(scale, 2.0),
                    theme::rem(scale, 8.0),
                    theme::card_shadow(),
                ))
                .child(
                    components::icon_button(
                        "copy-selection-popup",
                        "⧉",
                        "Copy",
                        ButtonKind::Ghost,
                        scale,
                    )
                    .on_any_press(
                        |app: &mut GenesisApp, _button, p: rune::PointerEvent, tx: &mut Tx| {
                            if p.x >= 0.0 && p.y >= 0.0 && p.x <= p.w && p.y <= p.h {
                                app.copy_selection(tx);
                            }
                        },
                    ),
                )
                .child(
                    components::icon_button(
                        "explain-selection-popup",
                        "✧",
                        "Explain selection",
                        ButtonKind::Ghost,
                        scale,
                    )
                    .on_any_press(
                        |app: &mut GenesisApp, _button, p: rune::PointerEvent, tx: &mut Tx| {
                            if p.x >= 0.0 && p.y >= 0.0 && p.x <= p.w && p.y <= p.h {
                                app.explain_selection(tx);
                            }
                        },
                    ),
                )
                .child({
                    let active = self.selection_cover_colors();
                    let mut swatches = row().center_y().gap(theme::rem(scale, 2.0));
                    for (index, color) in genesis_core::db::HighlightColor::ALL
                        .into_iter()
                        .enumerate()
                    {
                        swatches = swatches.child(self.highlight_swatch(
                            index,
                            color,
                            active.contains(&color),
                            scale,
                        ));
                    }
                    swatches
                }),
        )
    }

    /// One color choice in the selection popup: a colored dot, ringed when
    /// that color already covers the whole selection.
    fn highlight_swatch(
        &self,
        index: usize,
        color: genesis_core::db::HighlightColor,
        active: bool,
        scale: f32,
    ) -> El {
        let dot = theme::rem(scale, 14.0);
        let label = format!("{color:?} highlight");
        el().key(format!("highlight-swatch-{index}"))
            .role("button")
            .label(label)
            .size(theme::rem(scale, 22.0), theme::rem(scale, 22.0))
            .center()
            .radius(theme::rem(scale, 11.0))
            .hover(theme::surface())
            .cursor(Cursor::Pointer)
            .on_any_press(
                move |app: &mut GenesisApp, _button, p: rune::PointerEvent, tx: &mut Tx| {
                    if p.x >= 0.0 && p.y >= 0.0 && p.x <= p.w && p.y <= p.h {
                        app.toggle_highlight(color, tx);
                    }
                },
            )
            .child(
                el().size(dot, dot)
                    .radius(dot / 2.0)
                    .fill(theme::highlight_swatch(color))
                    .border(if active { 1.0 } else { 0.0 }, theme::ink()),
            )
    }

    /// The inline explanation card, anchored next to the passage it explains.
    fn explain_card(
        &self,
        explain: &crate::app::ExplainState,
        reader: &ReaderState,
        scale: f32,
    ) -> El {
        use crate::app::ExplainStatus;
        const MAX_WIDTH: f32 = 440.0;
        /// Room needed before the card goes below the passage.
        const MIN_ROOM: f32 = 150.0;
        const GAP: f32 = 8.0;

        let width = MAX_WIDTH.min((reader.display_width - 16.0).max(160.0));
        let anchor_top = explain.anchor.top_left_y * reader.display_height;
        let anchor_bottom = explain.anchor.bottom_right_y * reader.display_height;
        let left = (explain.anchor.top_left_x * reader.display_width)
            .clamp(8.0, (reader.display_width - width - 8.0).max(8.0));
        let below = anchor_bottom + GAP;
        let space_below = reader.display_height - below - GAP;
        let space_above = anchor_top - 2.0 * GAP;
        let place_below = space_below >= MIN_ROOM || space_above < MIN_ROOM;
        let available = if place_below {
            space_below
        } else {
            space_above
        };
        let answer_height = (available - 116.0).clamp(80.0, 256.0);

        let answer = match &explain.status {
            ExplainStatus::Loading => row().center_y().gap(theme::rem(scale, 8.0)).child(
                text("Explaining…")
                    .font(theme::body(scale, 12.0, theme::WEIGHT_REGULAR))
                    .color(theme::muted()),
            ),
            ExplainStatus::Done(answer) => el()
                .key(format!("explain-answer-{}", explain.request_id))
                .w_full()
                .h(answer_height)
                .scroll(ScrollSpec::default())
                .fill(theme::surface())
                .padding(theme::rem(scale, 8.0))
                .child(
                    col()
                        .w_full()
                        .shrink()
                        // Rune measures a text leaf inside a scroll viewport
                        // against the viewport's own height, so it shrinks
                        // instead of overflowing and there is nothing to
                        // scroll. Reserve the height the wrapped answer will
                        // need (overestimating only leaves blank space at the
                        // end of the scroll).
                        .min_h(theme::rem(scale, answer_height_estimate(answer)))
                        .child(
                            text(answer.clone())
                                .w_full()
                                .max_w(theme::rem(scale, 408.0))
                                .wrap()
                                .font(theme::body(scale, 13.0, theme::WEIGHT_REGULAR))
                                .color(theme::ink()),
                        ),
                ),
            ExplainStatus::Error(error) => col()
                .gap(theme::rem(scale, 8.0))
                .child(
                    text(error.clone())
                        .wrap()
                        .font(theme::body(scale, 12.0, theme::WEIGHT_REGULAR))
                        .color(theme::danger()),
                )
                .child(
                    components::button("explain-retry", "Try again", ButtonKind::Secondary, scale)
                        .on_press(|app: &mut GenesisApp, tx: &mut Tx| app.retry_explanation(tx)),
                ),
        };

        let card = col()
            .key("explain-card")
            .w(width)
            .gap(theme::rem(scale, 8.0))
            .padding(theme::rem(scale, 12.0))
            .radius(theme::rem(scale, 8.0))
            .border(1.0, theme::border())
            .fill(theme::surface())
            .box_shadow(rune::Shadow::core_animation(
                0.0,
                theme::rem(scale, 4.0),
                theme::rem(scale, 12.0),
                theme::card_shadow(),
            ))
            .on_press(|_: &mut GenesisApp, _: &mut Tx| {})
            .child(
                row()
                    .justify_between()
                    .center_y()
                    .gap(theme::rem(scale, 8.0))
                    .child(
                        row()
                            .center_y()
                            .gap(theme::rem(scale, 8.0))
                            .child(
                                text("✧")
                                    .font(theme::body(scale, 12.0, theme::WEIGHT_REGULAR))
                                    .color(theme::accent()),
                            )
                            .child(
                                text("Explain")
                                    .font(theme::body(scale, 11.5, theme::WEIGHT_MEDIUM))
                                    .color(theme::ink()),
                            ),
                    )
                    .child(
                        components::icon_button(
                            "explain-card-close",
                            "✕",
                            "Close explanation",
                            ButtonKind::Ghost,
                            scale,
                        )
                        .on_press(|app: &mut GenesisApp, tx: &mut Tx| app.clear_explanation(tx)),
                    ),
            )
            .child(
                text(explain.text.trim().to_string())
                    .wrap()
                    .max_lines(3)
                    .font(theme::body(scale, 11.0, theme::WEIGHT_REGULAR))
                    .color(theme::muted()),
            )
            .child(answer);

        if place_below {
            card.pin(Some(left), Some(below), None, None)
        } else {
            card.pin(
                Some(left),
                None,
                None,
                Some(reader.display_height - anchor_top + GAP),
            )
        }
    }

    /// Search hits on this page, the active one painted last (on top).
    fn page_highlights(
        &self,
        reader: &ReaderState,
        layer: &crate::app::PageTextLayer,
    ) -> Vec<TextHighlight> {
        let mut inactive = Vec::new();
        let mut active = Vec::new();
        for highlight in reader
            .highlights
            .iter()
            .filter(|highlight| highlight.page == reader.page)
        {
            if let Some(range) = layer.byte_range(highlight.start, highlight.end) {
                inactive.push(TextHighlight::new(range, theme::highlight(highlight.color)));
            }
        }
        let Some(find) = reader.find.as_ref() else {
            return inactive;
        };
        for (index, matched) in find.matches.iter().enumerate() {
            if matched.page != reader.page {
                continue;
            }
            let Some(range) = layer.byte_range(matched.start, matched.end) else {
                continue;
            };
            if find.current == Some(index) {
                active.push(TextHighlight::new(range, theme::accent_soft(0.45)));
            } else {
                inactive.push(TextHighlight::new(range, theme::accent_soft(0.16)));
            }
        }
        inactive.extend(active);
        inactive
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

/// Height a wrapped answer needs, estimated from its length. The card is
/// 440 points wide with 13-point text, so about 44 characters fit on a line.
fn answer_height_estimate(answer: &str) -> f32 {
    const CHARS_PER_LINE: f32 = 44.0;
    const LINE_HEIGHT: f32 = 18.5;
    let lines = (answer.chars().count() as f32 / CHARS_PER_LINE).ceil() + 1.0;
    lines * LINE_HEIGHT + 16.0
}

/// Tiles of a laid-out page that intersect a viewport at `offset` (in points).
fn tile_range(
    layout: &genesis_pdf::page_layout::PageLayout,
    display_height: f32,
    offset: f32,
    viewport_height: f32,
    top_padding: f32,
) -> (u32, u32) {
    let tile_count = layout.tile_count();
    if tile_count == 0 {
        return (0, 0);
    }
    let total = display_height.max(1.0);
    let top = (offset - top_padding).max(0.0);
    let bottom = (top + viewport_height.max(1.0)).min(total);
    let mut first = None;
    let mut last = 0;
    for index in 0..tile_count {
        let Some(span) = layout.tile(index) else {
            continue;
        };
        let tile_top = span.top * total;
        let tile_bottom = span.bottom * total;
        if tile_bottom > top && tile_top < bottom {
            first.get_or_insert(index);
            last = index;
        }
    }
    let Some(first) = first else {
        return (0, tile_count.saturating_sub(1).min(1));
    };
    (first.min(tile_count - 1), last.min(tile_count - 1))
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
