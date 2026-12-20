//! The library: every PDF this reader knows about.

use rune::{Cursor, El, SurfaceFit, col, el, row, text};

use genesis_core::brand;

use crate::{
    app::GenesisApp,
    components::{self, ButtonKind},
    i18n::{t, tr},
    theme,
};

impl GenesisApp {
    pub(crate) fn library_view_el(&self) -> El {
        let scale = self.text_scale();
        let syncing = self.sync_running;
        let has_bucket = self.bucket_config.has_target();

        let mut page = col()
            .key("library")
            .grow(1.0)
            .min_h(0.0)
            .child(self.library_header(syncing, has_bucket));

        if self.library_view.has_entries() || !self.library_view.query().is_empty() {
            page = page.child(self.library_search_bar());
        }

        if self.library_view.rows().is_empty() {
            page = page.child(self.empty_library());
        } else {
            let (start, end) = self.library_view.page_bounds();
            let mut list =
                components::scroll_column(format!("library-list-{}", self.library_view.page()))
                    .px(theme::rem(scale, 48.0))
                    .pb(theme::rem(scale, 40.0));
            for index in start..end {
                list = list.child(self.library_row(index));
            }
            page = page.child(list).child(self.library_pagination());
        }

        page.child(components::status_bar(
            self,
            "⌘O open · ⌘S sync · ⌘, settings · drop a PDF anywhere",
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

    fn library_header(&self, syncing: bool, has_bucket: bool) -> El {
        let scale = self.text_scale();
        let title_row = row().center_y().gap(theme::rem(scale, 12.0)).child(
            text(brand::DISPLAY_NAME)
                .font(theme::serif(scale, 42.0, theme::WEIGHT_REGULAR))
                .color(theme::ink()),
        );

        let mut actions = row()
            .center_y()
            .gap(theme::rem(scale, 8.0))
            .child(
                components::button("library-open", "Open PDF", ButtonKind::Ghost, scale)
                    .on_press(|app: &mut GenesisApp, tx: &mut rune::Tx| app.pick_pdf(tx)),
            )
            .child(
                components::button(
                    "library-sync",
                    if syncing { "Syncing…" } else { "Sync bucket" },
                    ButtonKind::Ghost,
                    scale,
                )
                .opacity(if syncing { 0.5 } else { 1.0 })
                .on_press(|app: &mut GenesisApp, tx: &mut rune::Tx| app.start_sync(tx)),
            )
            .child(
                components::button("library-settings", "Settings", ButtonKind::Ghost, scale)
                    .on_press(|app: &mut GenesisApp, tx: &mut rune::Tx| app.open_settings(tx)),
            );
        // The menu bar is macOS-only, so other platforms keep a button.
        if !cfg!(target_os = "macos") {
            actions = actions.child(
                components::icon_button(
                    "library-about",
                    "ⓘ",
                    format!("About {}", brand::DISPLAY_NAME),
                    ButtonKind::Ghost,
                    scale,
                )
                .on_press(|app: &mut GenesisApp, _: &mut rune::Tx| app.show_about()),
            );
        }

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
            .child(
                col()
                    .items_end()
                    .gap(theme::rem(scale, 8.0))
                    .child(actions)
                    .child(
                        text(if has_bucket {
                            self.bucket_config.location_label()
                        } else {
                            t("library.no_bucket")
                        })
                        .font(theme::body(scale, 11.0, theme::WEIGHT_REGULAR))
                        .color(theme::faint()),
                    ),
            )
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
                        row().center_y().gap(theme::rem(scale, 12.0)).child(
                            text(meta)
                                .font(theme::body(scale, 12.0, theme::WEIGHT_REGULAR))
                                .color(theme::muted()),
                        ),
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
                    )
                    .child(
                        text("›")
                            .font(theme::body(scale, 14.0, theme::WEIGHT_REGULAR))
                            .color(theme::faint()),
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

    fn empty_library(&self) -> El {
        let scale = self.text_scale();
        if !self.library_view.query().trim().is_empty() {
            return col()
                .grow(1.0)
                .items_center()
                .justify_center()
                .gap(theme::rem(scale, 12.0))
                .px(theme::rem(scale, 48.0))
                .child(
                    text(format!(
                        "No titles match “{}”.",
                        self.library_view.query().trim()
                    ))
                    .font(theme::serif(scale, 30.0, theme::WEIGHT_REGULAR))
                    .color(theme::ink()),
                )
                .child(
                    text("Try a shorter search or clear the field.")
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
