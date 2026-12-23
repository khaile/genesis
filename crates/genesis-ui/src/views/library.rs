//! The library: every PDF this reader knows about.

use rune::{Cursor, El, SurfaceFit, col, el, row, text};

use genesis_core::brand;

use crate::{
    app::GenesisApp,
    components::{self, ButtonKind},
    i18n::{t, tr},
    library_view::{LibraryLayout, PAGE_SIZE},
    theme,
};

impl GenesisApp {
    pub(crate) fn library_view_el(&self) -> El {
        let scale = self.text_scale();
        let has_bucket = self.bucket_config.has_target();

        let mut page = col()
            .key("library")
            .grow(1.0)
            .min_h(0.0)
            .child(self.library_header());

        if self.library_view.has_entries() || !self.library_view.query().is_empty() {
            page = page.child(self.library_search_bar());
        }
        if !self.library_view.categories().is_empty() {
            page = page.child(self.library_category_filters());
        }

        if self.library_view.rows().is_empty() {
            page = page.child(self.empty_library());
        } else {
            let (start, end) = self.library_view.page_bounds();
            if self.library_view.layout() == LibraryLayout::Gallery {
                let (_, card_width, _) = gallery_metrics(self.window_width - GALLERY_SIDE_PADDING);
                page = page.child(self.library_gallery(start, end, card_width));
            } else {
                let mut list =
                    components::scroll_column(format!("library-list-{}", self.library_view.page()))
                        .px(theme::rem(scale, 48.0))
                        .pb(theme::rem(scale, 40.0));
                for index in start..end {
                    list = list.child(self.library_row(index));
                }
                page = page.child(list);
            }
            page = page.child(self.library_pagination());
        }

        let location = has_bucket.then(|| self.bucket_config.location_label());
        page.child(components::status_bar(
            self,
            "⌘O open · ⌘S sync · ⌘, settings · drop a PDF anywhere",
            location,
        ))
    }

    /// Previous/next controls for the library, ten documents at a time.
    fn library_pagination(&self) -> El {
        let scale = self.text_scale();
        let pages = self.library_view.page_count();
        if pages <= 1 {
            return el();
        }
        let (start, end) = self.library_view.page_bounds();
        let page = self.library_view.page();
        let previous = components::button(
            "library-previous-page",
            "‹ Previous",
            ButtonKind::Ghost,
            scale,
        )
        .opacity(if page == 0 { 0.35 } else { 1.0 })
        .on_press(|app: &mut GenesisApp, tx: &mut rune::Tx| {
            app.change_library_page(-1);
            app.reload_library();
            tx.request_poll();
        });
        let next = components::button("library-next-page", "Next ›", ButtonKind::Ghost, scale)
            .opacity(if page + 1 >= pages { 0.35 } else { 1.0 })
            .on_press(|app: &mut GenesisApp, tx: &mut rune::Tx| {
                app.change_library_page(1);
                app.reload_library();
                tx.request_poll();
            });
        row()
            .key("library-pagination")
            .w_full()
            .px(theme::rem(scale, 48.0))
            .py(theme::rem(scale, 12.0))
            .justify_between()
            .center_y()
            .border_sides([1.0, 0.0, 0.0, 0.0], theme::border())
            .child(
                text(format!(
                    "Showing {}–{} of {}",
                    start + 1,
                    end,
                    self.library_view.rows().len()
                ))
                .font(theme::body(scale, 11.5, theme::WEIGHT_REGULAR))
                .color(theme::faint()),
            )
            .child(
                row()
                    .center_y()
                    .gap(theme::rem(scale, 12.0))
                    .child(previous)
                    .child(
                        text(format!("Page {} of {pages}", page + 1))
                            .font(theme::body(scale, 11.5, theme::WEIGHT_REGULAR))
                            .color(theme::muted()),
                    )
                    .child(next),
            )
    }

    fn library_header(&self) -> El {
        let scale = self.text_scale();
        let title_row = row().center_y().gap(theme::rem(scale, 12.0)).child(
            text(brand::DISPLAY_NAME)
                .font(theme::serif(scale, 42.0, theme::WEIGHT_REGULAR))
                .color(theme::ink()),
        );

        let layout = self.library_view.layout();
        let layout_button = |key: &'static str,
                             glyph: &'static str,
                             label: &'static str,
                             chosen: bool,
                             layout: LibraryLayout| {
            components::icon_button(key, glyph, label, ButtonKind::Ghost, scale)
                .fill(if chosen {
                    theme::accent_soft(0.14)
                } else {
                    rune::Color::TRANSPARENT
                })
                .on_press(move |app: &mut GenesisApp, tx: &mut rune::Tx| {
                    app.set_library_layout(layout, tx)
                })
        };

        let actions = row()
            .center_y()
            .gap(theme::rem(scale, 8.0))
            .child(layout_button(
                "library-list",
                "☰",
                "List view",
                layout == LibraryLayout::List,
                LibraryLayout::List,
            ))
            .child(layout_button(
                "library-gallery",
                "▦",
                "Gallery view",
                layout == LibraryLayout::Gallery,
                LibraryLayout::Gallery,
            ));

        row()
            .key("library-header")
            .w_full()
            .px(theme::rem(scale, 48.0))
            .pt(theme::rem(scale, 38.0))
            .pb(theme::rem(scale, 22.0))
            .justify_between()
            .items_end()
            .child(
                col()
                    .gap(theme::rem(scale, 4.0))
                    .child(title_row)
                    .child(components::eyebrow("A quiet place to read PDFs", scale)),
            )
            .child(col().items_end().gap(theme::rem(scale, 8.0)).child(actions))
    }

    fn library_row(&self, index: usize) -> El {
        let scale = self.text_scale();
        let entry = &self.library_view.rows()[index];
        let document = &entry.document;
        let reading = entry.reading;
        let page_count = document.page_count.unwrap_or(0);
        let document_id = document.id.clone();
        let open_id = document.id.clone();
        let rename_id = document.id.clone();
        let reveal_id = document.id.clone();
        let categorize_id = document.id.clone();
        // A document shared with another bucket is shown here but belongs to
        // its home bucket; renaming or removing it happens from that view.
        let belongs_here = !self.bucket_config.has_target()
            || document
                .bucket
                .as_deref()
                .is_none_or(|bucket| bucket == self.bucket_config.scope_id());
        let opened = reading.updated_at > 0;
        let progress = if page_count > 0 && opened {
            ((reading.page as f32 + 1.0) / page_count as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let meta = match (page_count, opened) {
            (count, true) if count > 0 => tr(
                "library.meta_page",
                &[
                    ("page".to_string(), (reading.page + 1).to_string()),
                    ("count".to_string(), count.to_string()),
                ],
            ),
            (count, _) if count > 0 => tr(
                "library.meta_pages",
                &[("count".to_string(), count.to_string())],
            ),
            _ => t("library.meta_not_opened"),
        };
        let meta = if document.remote_key.is_some() {
            tr("library.meta_synced", &[("meta".to_string(), meta)])
        } else {
            meta
        };
        let categories = entry.categories.clone();
        let meta = categories_suffix(meta, &categories);
        let cover = match self.library_view.cover(&document.id) {
            Some(image) => el().w_full().h_full().pixels_fit(image, SurfaceFit::Fit),
            None => pdf_file_icon(),
        };
        row()
            .key(document.id.clone())
            .items_center()
            .gap(theme::rem(scale, 20.0))
            .py(theme::rem(scale, 18.0))
            .px(theme::rem(scale, 4.0))
            .border_sides([0.0, 0.0, 1.0, 0.0], theme::border())
            .cursor(Cursor::Pointer)
            .hover(theme::surface())
            .on_press(move |app: &mut GenesisApp, tx: &mut rune::Tx| {
                app.open_document_by_id(&open_id, tx);
            })
            .child(
                el().w(theme::rem(scale, 48.0))
                    .h(theme::rem(scale, 64.0))
                    .radius(theme::rem(scale, 3.0))
                    .clip_soft(0.0)
                    .border(1.0, theme::border())
                    .fill(theme::surface())
                    .child(cover),
            )
            .child(
                col()
                    .grow(1.0)
                    .gap(theme::rem(scale, 4.0))
                    .child(
                        text(document.title.clone())
                            .font(theme::serif(scale, 23.0, theme::WEIGHT_REGULAR))
                            .color(theme::ink())
                            .truncate(),
                    )
                    .child(
                        row()
                            .center_y()
                            .gap(theme::rem(scale, 12.0))
                            .child(
                                text(meta)
                                    .font(theme::body(scale, 12.0, theme::WEIGHT_REGULAR))
                                    .color(theme::muted()),
                            )
                            .children(categories.iter().map(|name| {
                                components::chip(
                                    format!("badge-{document_id}-{name}"),
                                    name.clone(),
                                    Some(theme::category_color(self.library_view.hue(name))),
                                    true,
                                    scale,
                                )
                            })),
                    ),
            )
            .child(
                row()
                    .center_y()
                    .gap(theme::rem(scale, 16.0))
                    .child(
                        el().w(theme::rem(scale, 84.0))
                            .h(theme::rem(scale, 3.0))
                            .radius(theme::rem(scale, 2.0))
                            .fill(theme::border())
                            .child(
                                el().h_full()
                                    .radius(theme::rem(scale, 2.0))
                                    .w(theme::rem(scale, 84.0) * progress)
                                    .fill(theme::accent()),
                            ),
                    )
                    .children(belongs_here.then(|| {
                        row()
                            .center_y()
                            .gap(theme::rem(scale, 16.0))
                            .child(
                                components::icon_button(
                                    format!("rename-{rename_id}"),
                                    "✎",
                                    "Rename File",
                                    ButtonKind::Ghost,
                                    scale,
                                )
                                .on_press(
                                    move |app: &mut GenesisApp, _: &mut rune::Tx| {
                                        app.confirm_rename_document(&rename_id)
                                    },
                                ),
                            )
                            .child(
                                components::icon_button(
                                    format!("remove-{document_id}"),
                                    "✕",
                                    "Remove from library",
                                    ButtonKind::Ghost,
                                    scale,
                                )
                                .on_press(
                                    move |app: &mut GenesisApp, _: &mut rune::Tx| {
                                        app.confirm_remove_document(&document_id)
                                    },
                                ),
                            )
                    }))
                    .child(
                        components::icon_button(
                            format!("categorize-{categorize_id}"),
                            "🏷",
                            t("library.categorize"),
                            ButtonKind::Ghost,
                            scale,
                        )
                        .on_press(
                            move |app: &mut GenesisApp, _: &mut rune::Tx| {
                                app.confirm_categorize_document(&categorize_id)
                            },
                        ),
                    )
                    .child(
                        components::icon_button(
                            format!("reveal-{reveal_id}"),
                            "⌖",
                            "Show file on this device",
                            ButtonKind::Ghost,
                            scale,
                        )
                        .on_press(
                            move |app: &mut GenesisApp, _: &mut rune::Tx| {
                                app.show_document_on_disk(&reveal_id)
                            },
                        ),
                    ),
            )
    }

    /// One page of documents as cover cards, each `card_width` wide.
    fn library_gallery(&self, start: usize, end: usize, card_width: f32) -> El {
        let scale = self.text_scale();
        let mut grid = row()
            .flex_wrap()
            .items_start()
            .gap(theme::rem(scale, GALLERY_GAP));
        for index in start..end {
            grid = grid.child(self.library_card(index, card_width));
        }
        components::scroll_column("library-gallery")
            .px(theme::rem(scale, GALLERY_SIDE_PADDING / 2.0))
            .pb(theme::rem(scale, 40.0))
            .child(grid)
    }

    /// A document as a cover card: the cover, its progress, and a menu of
    /// file actions.
    fn library_card(&self, index: usize, card_width: f32) -> El {
        let scale = self.text_scale();
        let entry = &self.library_view.rows()[index];
        let document = &entry.document;
        let reading = entry.reading;
        let open_id = document.id.clone();
        let menu_id = document.id.clone();
        let page_count = document.page_count.unwrap_or(0);
        let opened = reading.updated_at > 0;
        let progress = if page_count > 0 && opened {
            ((reading.page as f32 + 1.0) / page_count as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let meta = match (page_count, opened) {
            (count, true) if count > 0 => tr(
                "library.meta_page",
                &[
                    ("page".to_string(), (reading.page + 1).to_string()),
                    ("count".to_string(), count.to_string()),
                ],
            ),
            (count, _) if count > 0 => tr(
                "library.meta_pages",
                &[("count".to_string(), count.to_string())],
            ),
            _ => t("library.meta_not_opened"),
        };
        let cover = match self.library_view.cover(&document.id) {
            Some(image) => el().w_full().h_full().pixels_fit(image, SurfaceFit::Fit),
            None => pdf_file_icon(),
        };
        col()
            .key(document.id.clone())
            .w(card_width)
            .gap(theme::rem(scale, 8.0))
            .padding(theme::rem(scale, 8.0))
            .radius(theme::rem(scale, 6.0))
            .hover(theme::surface())
            .child(
                el().w_full()
                    .h(card_width * COVER_ASPECT)
                    .radius(theme::rem(scale, 3.0))
                    .clip_soft(0.0)
                    .border(1.0, theme::border())
                    .fill(theme::surface())
                    .cursor(Cursor::Pointer)
                    .label(document.title.clone())
                    .on_press(move |app: &mut GenesisApp, tx: &mut rune::Tx| {
                        app.open_document_by_id(&open_id, tx)
                    })
                    .child(cover),
            )
            .child(
                row()
                    .center_y()
                    .justify_between()
                    .gap(theme::rem(scale, 8.0))
                    .child(
                        text(meta)
                            .grow(1.0)
                            .truncate()
                            .font(theme::body(scale, 11.0, theme::WEIGHT_REGULAR))
                            .color(theme::muted()),
                    )
                    .child(
                        components::icon_button(
                            format!("menu-{menu_id}"),
                            "⋯",
                            "More actions",
                            ButtonKind::Ghost,
                            scale,
                        )
                        .on_press(
                            move |app: &mut GenesisApp, tx: &mut rune::Tx| {
                                app.open_document_menu(&menu_id, tx)
                            },
                        ),
                    ),
            )
            .child(
                el().w_full()
                    .h(theme::rem(scale, 3.0))
                    .radius(theme::rem(scale, 2.0))
                    .fill(theme::border())
                    .child(
                        el().h_full()
                            .radius(theme::rem(scale, 2.0))
                            .w(theme::rem(scale, card_width) * progress)
                            .fill(theme::accent()),
                    ),
            )
    }

    /// Title search shown above the document list.
    fn library_search_bar(&self) -> El {
        let scale = self.text_scale();
        row()
            .px(theme::rem(scale, 48.0))
            .pb(theme::rem(scale, 14.0))
            .child(
                el().w(theme::rem(scale, 360.0))
                    .child(components::text_field(
                        "library-search",
                        "Search titles",
                        &self.library_search,
                        scale,
                        |app: &mut GenesisApp| &mut app.library_search,
                    )),
            )
    }

    /// One chip per category, plus "All", filtering the library.
    fn library_category_filters(&self) -> El {
        let scale = self.text_scale();
        let selected = self.library_view.category().map(str::to_string);
        let mut filters = row()
            .flex_wrap()
            .items_center()
            .gap(theme::rem(scale, 6.0))
            .px(theme::rem(scale, 48.0))
            .pb(theme::rem(scale, 14.0))
            .child(
                components::chip(
                    "category-all",
                    t("library.all_categories"),
                    None,
                    selected.is_none(),
                    scale,
                )
                .on_press(|app: &mut GenesisApp, tx: &mut rune::Tx| {
                    app.filter_library_category(None, tx);
                }),
            );
        for category in self.library_view.categories() {
            let is_selected = selected
                .as_deref()
                .is_some_and(|selected| selected.eq_ignore_ascii_case(&category));
            let filter = category.clone();
            let rename = category.clone();
            filters = filters.child(
                components::chip(
                    format!("category-filter-{category}"),
                    category.clone(),
                    Some(theme::category_color(self.library_view.hue(&category))),
                    is_selected,
                    scale,
                )
                .on_press(move |app: &mut GenesisApp, tx: &mut rune::Tx| {
                    app.filter_library_category(Some(filter.clone()), tx);
                })
                .child(
                    el().key(format!("category-rename-{category}"))
                        .cursor(Cursor::Pointer)
                        .on_press(move |app: &mut GenesisApp, _: &mut rune::Tx| {
                            app.confirm_rename_category(&rename);
                        })
                        .child(
                            text("✎")
                                .font(theme::body(scale, 9.5, theme::WEIGHT_REGULAR))
                                .color(theme::faint()),
                        ),
                ),
            );
        }
        filters
    }

    fn empty_library(&self) -> El {
        let scale = self.text_scale();
        let query = self.library_view.query().trim().to_string();
        let category = self.library_view.category().map(str::to_string);
        if !query.is_empty() || category.is_some() {
            let (title, hint) = if query.is_empty() {
                (
                    tr(
                        "library.no_category_match_title",
                        &[("category".to_string(), category.unwrap_or_default())],
                    ),
                    t("library.no_category_match_hint"),
                )
            } else {
                (
                    tr("library.no_match_title", &[("query".to_string(), query)]),
                    t("library.no_match_hint"),
                )
            };
            return col()
                .grow(1.0)
                .items_center()
                .justify_center()
                .gap(theme::rem(scale, 12.0))
                .px(theme::rem(scale, 48.0))
                .child(
                    text(title)
                        .font(theme::serif(scale, 30.0, theme::WEIGHT_REGULAR))
                        .color(theme::ink()),
                )
                .child(
                    text(hint)
                        .font(theme::body(scale, 13.5, theme::WEIGHT_REGULAR))
                        .color(theme::muted()),
                );
        }
        col()
            .grow(1.0)
            .items_center()
            .justify_center()
            .gap(theme::rem(scale, 20.0))
            .px(theme::rem(scale, 48.0))
            .child(
                text("Your reading room is empty.")
                    .font(theme::serif(scale, 34.0, theme::WEIGHT_REGULAR))
                    .color(theme::ink()),
            )
            .child(
                text(
                    "Open a PDF from your computer, or connect a Hugging Face bucket to \
                     bring your library along.",
                )
                .max_w(theme::rem(scale, 420.0))
                .wrap()
                .font(theme::body(scale, 13.5, theme::WEIGHT_REGULAR))
                .color(theme::muted()),
            )
            .child(
                row()
                    .center_y()
                    .gap(theme::rem(scale, 12.0))
                    .child(
                        components::button("empty-open", "Open a PDF", ButtonKind::Primary, scale)
                            .on_press(|app: &mut GenesisApp, tx: &mut rune::Tx| app.pick_pdf(tx)),
                    )
                    .child(
                        components::button(
                            "empty-settings",
                            "☁ Connect a bucket",
                            ButtonKind::Secondary,
                            scale,
                        )
                        .on_press(|app: &mut GenesisApp, tx: &mut rune::Tx| app.open_settings(tx)),
                    ),
            )
    }
}

/// A card's meta line with its categories after it, kept to one line:
/// `"Page 3 of 120 · Physics +2"`.
fn categories_suffix(meta: String, categories: &[String]) -> String {
    let Some(first) = categories.first() else {
        return meta;
    };
    match categories.len() {
        1 => format!("{meta} · {first}"),
        count => format!("{meta} · {first} +{}", count - 1),
    }
}

/// A tiny document icon: a page with a bookmark ribbon and a few text lines.
fn pdf_file_icon() -> El {
    el().w(19.0)
        .h(24.0)
        .radius(2.0)
        .fill(theme::surface())
        .border(1.0, theme::ink().alpha(0.35))
        .child(
            el().pin(Some(0.0), None, Some(3.0), None)
                .w(5.0)
                .h(10.0)
                .fill(theme::accent()),
        )
        .child(
            el().pin(None, Some(11.0), None, None)
                .w(8.0)
                .h(1.5)
                .fill(theme::ink().alpha(0.45)),
        )
        .child(
            el().pin(None, Some(15.0), None, None)
                .w(11.0)
                .h(1.5)
                .fill(theme::ink().alpha(0.3)),
        )
        .child(
            el().pin(None, Some(19.0), None, None)
                .w(6.0)
                .h(1.5)
                .fill(theme::ink().alpha(0.2)),
        )
}

/// Horizontal padding on each side of the gallery grid.
const GALLERY_SIDE_PADDING: f32 = 96.0;
/// Space between gallery cards.
const GALLERY_GAP: f32 = 20.0;
/// Narrowest gallery card; the grid fits as many columns of this as it can.
const MIN_CARD_WIDTH: f32 = 176.0;
/// Height of a card's cover per pixel of card width, from the original
/// 176 x 226 cover box, so a stretched card keeps its proportions.
const COVER_ASPECT: f32 = 226.0 / 176.0;
/// Height of everything below the cover in a card: padding, the progress row,
/// its gaps and the progress bar.
const CARD_CHROME_HEIGHT: f32 = 94.0;

/// Cover cards per row and each card's (width, cover height) for a gallery
/// `available` pixels wide: as many columns as fit at the narrowest card,
/// then the leftover width shared between them so the row fills the window.
fn gallery_metrics(available: f32) -> (usize, f32, f32) {
    let columns = (((available + GALLERY_GAP) / (MIN_CARD_WIDTH + GALLERY_GAP))
        .floor()
        .max(1.0)) as usize;
    // A pixel of slack keeps layout rounding from wrapping the last card.
    let width = ((available - 1.0 - GALLERY_GAP * (columns - 1) as f32) / columns as f32).max(1.0);
    (columns, width, width * COVER_ASPECT)
}

/// Cover cards that fit in a window of `width` x `height` logical pixels,
/// used as the gallery's page size.
pub(crate) fn gallery_page_size(width: f32, height: f32) -> usize {
    // The header, search bar, pagination and status bar around the grid.
    const CHROME_HEIGHT: f32 = 250.0;

    let (columns, _, cover_height) = gallery_metrics(width - GALLERY_SIDE_PADDING);
    // A partly visible row is still usable: the gallery scrolls.
    let rows = ((height - CHROME_HEIGHT + GALLERY_GAP)
        / (cover_height + CARD_CHROME_HEIGHT + GALLERY_GAP))
        .ceil()
        .max(1.0);
    ((columns as f32 * rows) as usize).clamp(PAGE_SIZE, 60)
}

#[cfg(test)]
mod gallery_tests {
    use super::{GALLERY_GAP, gallery_metrics, gallery_page_size};

    #[test]
    fn gallery_page_grows_with_the_window() {
        // The default window fits two rows of five covers.
        assert_eq!(gallery_page_size(1121.0, 813.0), 10);
        // A taller window fits more rows.
        assert!(gallery_page_size(1121.0, 1400.0) > 10);
        // A narrow window never drops below a list page.
        assert_eq!(gallery_page_size(400.0, 400.0), 10);
    }

    #[test]
    fn gallery_cards_fill_their_row() {
        // Five columns at the default window, stretched across all of it.
        let (columns, width, _) = gallery_metrics(1025.0);
        assert_eq!(columns, 5);
        let used = width * columns as f32 + GALLERY_GAP * (columns - 1) as f32;
        assert!((used - 1025.0).abs() <= 1.5, "used {used} of 1025");

        // A wider window fits more columns instead of leaving a gap.
        assert!(gallery_metrics(1600.0).0 > columns);
    }
}
