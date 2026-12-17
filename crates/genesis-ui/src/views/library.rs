//! The library: every PDF this reader knows about.

use std::cell::Cell;

use gpui_kit::{
    ClickEvent, Context, Div, Focusable as _, ImageSource, ObjectFit, Stateful, Window,
    assets::IconName,
    component::{
        Disableable as _, Icon, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        dialog::DialogFooter,
        input::{Input, InputEvent, InputState},
        scroll::ScrollableElement as _,
    },
    div, img,
    prelude::*,
    px, relative,
};

use genesis_core::brand;

use crate::{
    app::{GenesisApp, View},
    components::eyebrow,
    theme,
};

impl GenesisApp {
    pub(crate) fn render_library(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> Div {
        let syncing = self.sync_running;
        let has_bucket = self.bucket_config.has_target();

        let mut page = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(self.library_header(syncing, has_bucket, cx));

        if self.library_view.has_entries() || !self.library_view.query().is_empty() {
            page = page.child(self.library_search_bar());
        }

        if self.library_view.rows().is_empty() {
            page = page.child(self.empty_library(cx));
        } else {
            let (start, end) = self.library_view.page_bounds();
            let mut list = div()
                .id(format!("library-list-{}", self.library_view.page()))
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .px(px(48.))
                .pb(px(40.));
            for index in start..end {
                list = list.child(self.library_row(index, cx));
            }
            page = page.child(list).child(self.library_pagination(cx));
        }

        page.child(self.status_bar("⌘O open · ⌘S sync · ⌘, settings · drop a PDF anywhere"))
    }

    /// Previous/next controls for the library, ten documents at a time.
    fn library_pagination(&mut self, cx: &mut Context<Self>) -> Div {
        let pages = self.library_view.page_count();
        if pages <= 1 {
            return div();
        }
        let (start, end) = self.library_view.page_bounds();
        let page = self.library_view.page();

        div()
            .flex()
            .items_center()
            .justify_between()
            .px(px(48.))
            .py(px(12.))
            .border_t_1()
            .border_color(theme::border())
            .child(
                div()
                    .text_size(theme::rem(11.5))
                    .text_color(theme::faint())
                    .child(format!(
                        "Showing {}–{} of {}",
                        start + 1,
                        end,
                        self.library_view.rows().len()
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        Button::new("library-previous-page")
                            .ghost()
                            .cursor_pointer()
                            .icon(IconName::ChevronLeft)
                            .label("Previous")
                            .disabled(page == 0)
                            .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                this.change_library_page(-1, cx);
                            })),
                    )
                    .child(
                        div()
                            .text_size(theme::rem(11.5))
                            .text_color(theme::muted())
                            .child(format!("Page {} of {pages}", page + 1)),
                    )
                    .child(
                        Button::new("library-next-page")
                            .ghost()
                            .cursor_pointer()
                            .label("Next")
                            .disabled(page + 1 >= pages)
                            .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                this.change_library_page(1, cx);
                            }))
                            .icon(IconName::ChevronRight),
                    ),
            )
    }

    fn library_header(&mut self, syncing: bool, has_bucket: bool, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .items_end()
            .justify_between()
            .px(px(48.))
            .pt(px(38.))
            .pb(px(22.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .font_family(theme::SERIF)
                            .text_size(theme::rem(42.))
                            .line_height(theme::rem(44.))
                            .child(brand::DISPLAY_NAME),
                    )
                    .child(eyebrow("A quiet place to read PDFs")),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("library-open")
                                    .ghost()
                                    .cursor_pointer()
                                    .icon(IconName::FolderOpen)
                                    .label("Open PDF")
                                    .on_click(cx.listener(Self::on_open_click)),
                            )
                            .child(
                                Button::new("library-sync")
                                    .ghost()
                                    .when(!syncing, |this| this.cursor_pointer())
                                    .icon(IconName::RefreshCw)
                                    .label(if syncing { "Syncing…" } else { "Sync bucket" })
                                    .loading(syncing)
                                    .disabled(syncing)
                                    .on_click(cx.listener(Self::on_sync_click)),
                            )
                            .child(
                                Button::new("library-settings")
                                    .ghost()
                                    .cursor_pointer()
                                    .icon(IconName::Settings)
                                    .label("Settings")
                                    .on_click(cx.listener(Self::on_settings_click)),
                            )
                            // The menu bar is macOS-only, so Linux keeps a button.
                            .when(!cfg!(target_os = "macos"), |this| {
                                this.child(
                                    Button::new("library-about")
                                        .ghost()
                                        .cursor_pointer()
                                        .icon(IconName::Info)
                                        .tooltip(format!("About {}", brand::DISPLAY_NAME))
                                        .accessibility_label(format!(
                                            "About {}",
                                            brand::DISPLAY_NAME
                                        ))
                                        .on_click(cx.listener(Self::on_about_click)),
                                )
                            }),
                    )
                    .child(
                        div()
                            .text_size(theme::rem(11.))
                            .text_color(theme::faint())
                            .child(if has_bucket {
                                self.bucket_config.location_label()
                            } else {
                                "No bucket connected".to_string()
                            }),
                    ),
            )
    }

    fn library_row(&self, index: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let entry = &self.library_view.rows()[index];
        let document = &entry.document;
        let reading = entry.reading;
        let page_count = document.page_count.unwrap_or(0);
        let document_id = document.id.clone();
        let open_id = document.id.clone();
        let rename_id = document.id.clone();
        let reveal_id = document.id.clone();
        // A document shared with another bucket (same PDF, synced there too)
        // is shown here but belongs to its home bucket; renaming or removing
        // it must happen from that bucket's view. With no bucket configured the
        // library is unscoped, so every document is managed from here.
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
            (count, true) if count > 0 => {
                format!("Page {} of {count}", reading.page + 1)
            }
            (count, _) if count > 0 => format!("{count} pages"),
            _ => "Not opened yet".to_string(),
        };
        let meta = if document.remote_key.is_some() {
            format!("{meta} · synced")
        } else {
            meta
        };
        div()
            .id(document.id.clone())
            .flex()
            .items_center()
            .gap(px(20.))
            .py(px(18.))
            .px(px(4.))
            .border_b_1()
            .border_color(theme::border())
            .cursor_pointer()
            .hover(|style| style.bg(theme::surface()))
            .on_click(cx.listener(
                move |this: &mut GenesisApp,
                      _: &ClickEvent,
                      window: &mut Window,
                      cx: &mut Context<GenesisApp>| {
                    this.open_document_by_id(&open_id, window, cx);
                },
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(48.))
                    .h(px(64.))
                    .rounded(px(3.))
                    .overflow_hidden()
                    .border_1()
                    .border_color(theme::border())
                    .bg(theme::surface())
                    .child(match self.library_view.cover(&document.id) {
                        Some(image) => img(ImageSource::Render(image.clone()))
                            .object_fit(ObjectFit::Contain)
                            .w_full()
                            .h_full()
                            .into_any_element(),
                        None => pdf_file_icon().into_any_element(),
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .gap_1()
                    .child(
                        div()
                            .font_family(theme::SERIF)
                            .text_size(theme::rem(23.))
                            .line_height(theme::rem(26.))
                            .child(document.title.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .text_size(theme::rem(12.))
                            .text_color(theme::muted())
                            .child(meta),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .child(
                        div()
                            .w(px(84.))
                            .h(px(3.))
                            .rounded_full()
                            .bg(theme::border())
                            .child(
                                div()
                                    .h_full()
                                    .rounded_full()
                                    .w(relative(progress))
                                    .bg(theme::accent()),
                            ),
                    )
                    .when(belongs_here, |this| {
                        this.child(
                            Button::new(format!("rename-{rename_id}"))
                                .ghost()
                                .small()
                                .cursor_pointer()
                                .icon(IconName::Pencil)
                                .tooltip("Rename File")
                                .accessibility_label("Rename File")
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    cx.stop_propagation();
                                    this.confirm_rename_document(rename_id.clone(), window, cx);
                                })),
                        )
                        .child(
                            Button::new(format!("remove-{document_id}"))
                                .ghost()
                                .small()
                                .cursor_pointer()
                                .icon(IconName::Trash)
                                .tooltip("Remove from library")
                                .accessibility_label("Remove from library")
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    cx.stop_propagation();
                                    this.confirm_remove_document(document_id.clone(), window, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new(format!("reveal-{reveal_id}"))
                            .ghost()
                            .small()
                            .cursor_pointer()
                            .icon(IconName::LocateFixed)
                            .tooltip("Show file on this device")
                            .accessibility_label("Show file on this device")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                                cx.stop_propagation();
                                this.show_document_on_disk(&reveal_id, cx);
                            })),
                    )
                    .child(
                        Icon::new(IconName::ChevronRight)
                            .small()
                            .text_color(theme::faint()),
                    ),
            )
    }

    /// Title search shown above the document list.
    fn library_search_bar(&mut self) -> Div {
        div().px(px(48.)).pb(px(14.)).child(
            Input::new(&self.library_search)
                .cleanable(true)
                .prefix(
                    Icon::new(IconName::Search)
                        .small()
                        .text_color(theme::faint()),
                )
                .w(px(360.)),
        )
    }

    fn empty_library(&mut self, cx: &mut Context<Self>) -> Div {
        if !self.library_view.query().trim().is_empty() {
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_3()
                .px(px(48.))
                .child(
                    div()
                        .font_family(theme::SERIF)
                        .text_size(theme::rem(30.))
                        .line_height(theme::rem(34.))
                        .text_color(theme::ink())
                        .child(format!(
                            "No titles match “{}”.",
                            self.library_view.query().trim()
                        )),
                )
                .child(
                    div()
                        .text_size(theme::rem(13.5))
                        .text_color(theme::muted())
                        .child("Try a shorter search or clear the field."),
                );
        }
        div()
            .flex()
            .flex_col()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_5()
            .px(px(48.))
            .child(
                div()
                    .font_family(theme::SERIF)
                    .text_size(theme::rem(34.))
                    .line_height(theme::rem(38.))
                    .text_color(theme::ink())
                    .child("Your reading room is empty."),
            )
            .child(
                div()
                    .max_w(px(420.))
                    .text_center()
                    .text_size(theme::rem(13.5))
                    .line_height(theme::rem(21.))
                    .text_color(theme::muted())
                    .child(
                        "Open a PDF from your computer, or connect a Hugging Face bucket to \
                         bring your library along.",
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        Button::new("empty-open")
                            .primary()
                            .cursor_pointer()
                            .icon(IconName::FolderOpen)
                            .label("Open a PDF")
                            .on_click(cx.listener(Self::on_open_click)),
                    )
                    .child(
                        Button::new("empty-settings")
                            .cursor_pointer()
                            .icon(IconName::Cloud)
                            .label("Connect a bucket")
                            .on_click(cx.listener(Self::on_settings_click)),
                    ),
            )
    }

    pub(crate) fn open_document_by_id(
        &mut self,
        document_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self
            .library_view
            .rows()
            .iter()
            .find(|entry| entry.document.id == document_id)
        else {
            return;
        };
        let document = entry.document.clone();
        self.open_document(document, window, cx);
    }

    pub(crate) fn on_open_click(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pick_pdf(window, cx);
    }

    pub(crate) fn on_sync_click(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_sync(window, cx);
    }

    pub(crate) fn on_settings_click(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings(window, cx);
    }

    pub(crate) fn on_about_click(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_about(window, cx);
    }

    /// Ask before deleting a document's local copy.
    pub(crate) fn confirm_rename_document(
        &mut self,
        document_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self
            .library_view
            .rows()
            .iter()
            .find(|entry| entry.document.id == document_id)
        else {
            return;
        };
        let document = entry.document.clone();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(document.title.clone()));
        let initial_focus = Cell::new(true);
        let app = cx.entity();

        let enter_document = document.clone();
        cx.subscribe_in(
            &input,
            window,
            move |this, input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    let value = input.read(cx).value().to_string();
                    this.rename_document_now(&enter_document, &value, cx);
                    window.close_dialog(cx);
                }
            },
        )
        .detach();

        window.open_dialog(cx, move |dialog, window, cx| {
            if initial_focus.replace(false) {
                input.focus_handle(cx).focus(window, cx);
                input.update(cx, |input, cx| input.select_all(window, cx));
            }
            let ok_input = input.clone();
            let ok_document = document.clone();
            let ok_app = app.clone();
            let save_input = input.clone();
            let save_document = document.clone();
            let save_app = app.clone();
            dialog
                .title("Rename File")
                .close_button(false)
                .child(Input::new(&input))
                .footer(
                    DialogFooter::new().child(
                        Button::new("rename-save")
                            .label("Save")
                            .icon(IconName::Check)
                            .primary()
                            .on_click(move |_, window, cx| {
                                let value = save_input.read(cx).value().to_string();
                                save_app.update(cx, |this, cx| {
                                    this.rename_document_now(&save_document, &value, cx)
                                });
                                window.close_dialog(cx);
                            }),
                    ),
                )
                .on_ok(move |_, _, cx| {
                    let value = ok_input.read(cx).value().to_string();
                    ok_app.update(cx, |this, cx| {
                        this.rename_document_now(&ok_document, &value, cx)
                    });
                    true
                })
        });
    }

    pub(crate) fn confirm_remove_document(
        &mut self,
        document_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self
            .library_view
            .rows()
            .iter()
            .find(|entry| entry.document.id == document_id)
        else {
            return;
        };
        let document = entry.document.clone();
        let title = document.title.clone();
        let synced = document.remote_key.is_some();
        let app = cx.entity();

        window.open_alert_dialog(cx, move |alert, _, _| {
            let app = app.clone();
            let document = document.clone();
            let title = title.clone();
            let description = if synced {
                format!("“{title}” will be deleted from this device and from your bucket.")
            } else {
                format!("“{title}” will be permanently deleted from this device.")
            };
            alert
                .title("Remove from library?")
                .description(description)
                .confirm()
                .ok_text("Remove")
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    let document = document.clone();
                    app.update(cx, |this, cx| this.remove_document_now(&document, cx));
                    true
                })
        });
    }

    pub(crate) fn on_back_click(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.back_to_library(window, cx);
    }

    #[allow(dead_code)]
    pub(crate) fn go_library(&mut self, cx: &mut Context<Self>) {
        self.view = View::Library;
        self.reader = None;
        self.reload_library();
        cx.notify();
    }
}

/// A tiny document icon: a page with a bookmark ribbon and a few text lines.
fn pdf_file_icon() -> Div {
    div()
        .relative()
        .w(px(19.))
        .h(px(24.))
        .rounded(px(2.))
        .bg(theme::surface())
        .border_1()
        .border_color(theme::ink().opacity(0.35))
        .child(
            div()
                .absolute()
                .top(px(0.))
                .right(px(3.))
                .w(px(5.))
                .h(px(10.))
                .bg(theme::accent()),
        )
        .child(
            div()
                .absolute()
                .top(px(11.))
                .left(px(3.))
                .w(px(8.))
                .h(px(1.5))
                .bg(theme::ink().opacity(0.45)),
        )
        .child(
            div()
                .absolute()
                .top(px(15.))
                .left(px(3.))
                .w(px(11.))
                .h(px(1.5))
                .bg(theme::ink().opacity(0.3)),
        )
        .child(
            div()
                .absolute()
                .top(px(19.))
                .left(px(3.))
                .w(px(6.))
                .h(px(1.5))
                .bg(theme::ink().opacity(0.2)),
        )
}
