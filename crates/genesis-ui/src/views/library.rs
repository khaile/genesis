//! The library: every PDF this reader knows about.

use std::cell::Cell;

use gpui_kit::{
    ClickEvent, Context, Div, Focusable as _, ImageSource, ObjectFit, Stateful, Window,
    assets::IconName,
    component::{
        Disableable as _, Icon, Sizable as _, WindowExt as _,
        button::{ButtonVariant, ButtonVariants as _},
        dialog::DialogFooter,
        input::{Input, InputEvent, InputState},
        progress::ProgressCircle,
        scroll::ScrollableElement as _,
    },
    div, img,
    prelude::*,
    px, relative,
};
use rust_i18n::t;

use genesis_core::brand;

use crate::{
    app::{GenesisApp, View},
    components::{ButtonCursorExt, ClickableExt, button, eyebrow, icon_button, serif_heading},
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

        page.child(self.status_bar(t!("library.status_hint")))
    }

    /// Previous/next controls for the library, one page of documents at a time.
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
                    .child(t!(
                        "library.showing",
                        start = start + 1,
                        end = end,
                        total = self.library_view.rows().len()
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        button("library-previous-page")
                            .ghost()
                            .icon(IconName::ChevronLeft)
                            .label(t!("common.previous"))
                            .disabled(page == 0)
                            .cursor_if_enabled(page > 0)
                            .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                this.change_library_page(-1, cx);
                            })),
                    )
                    .child(
                        div()
                            .text_size(theme::rem(11.5))
                            .text_color(theme::muted())
                            .child(t!("library.page_of", page = page + 1, pages = pages)),
                    )
                    .child(
                        button("library-next-page")
                            .ghost()
                            .label(t!("common.next"))
                            .disabled(page + 1 >= pages)
                            .cursor_if_enabled(page + 1 < pages)
                            .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                this.change_library_page(1, cx);
                            }))
                            .icon(IconName::ChevronRight),
                    ),
            )
    }

    fn library_header(&mut self, syncing: bool, has_bucket: bool, cx: &mut Context<Self>) -> Div {
        let has_update = self.update.read(cx).has_update();
        let updating = self.update.read(cx).is_updating();
        let ready_to_restart = self.update.read(cx).is_ready_to_restart();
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
                    .child(serif_heading(brand::DISPLAY_NAME, 42., 44.))
                    .child(eyebrow(t!("library.tagline"))),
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
                                button("library-open")
                                    .ghost()
                                    .icon(IconName::FolderOpen)
                                    .label(t!("library.open_pdf"))
                                    .on_click(cx.listener(Self::on_open_click)),
                            )
                            .child(
                                button("library-sync")
                                    .ghost()
                                    .cursor_if_enabled(!syncing)
                                    .icon(IconName::RefreshCw)
                                    .label(if syncing {
                                        t!("common.syncing")
                                    } else {
                                        t!("library.sync_bucket")
                                    })
                                    .loading(syncing)
                                    .disabled(syncing)
                                    .on_click(cx.listener(Self::on_sync_click)),
                            )
                            .child(
                                button("library-settings")
                                    .ghost()
                                    .icon(IconName::Settings)
                                    .label(t!("library.settings"))
                                    .on_click(cx.listener(Self::on_settings_click)),
                            )
                            // Rightmost: a newer release is ready to download,
                            // or already installed and waiting for a restart.
                            .when(updating, |this| {
                                let percent = self.update.read(cx).progress_percent();
                                let label = match percent {
                                    Some(value) => format!(
                                        "{} {}%",
                                        t!("update.downloading"),
                                        value.round() as u32
                                    ),
                                    None => t!("update.downloading").into_owned(),
                                };
                                let button =
                                    icon_button("library-updating", IconName::Download, label)
                                        .ghost()
                                        .loading(true);
                                let button = match percent {
                                    Some(value) => button.icon(
                                        ProgressCircle::new("library-update-progress")
                                            .value(value)
                                            .color(theme::accent()),
                                    ),
                                    None => button,
                                };
                                this.child(button)
                            })
                            .when(has_update, |this| {
                                this.child(
                                    icon_button(
                                        "library-update",
                                        IconName::Download,
                                        t!("library.update_available"),
                                    )
                                    .ghost()
                                    .on_click(cx.listener(Self::on_update_click)),
                                )
                            })
                            .when(ready_to_restart, |this| {
                                this.child(
                                    icon_button(
                                        "library-restart",
                                        IconName::RefreshCw,
                                        t!("update.restart_available"),
                                    )
                                    .ghost()
                                    .on_click(cx.listener(Self::on_restart_click)),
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
                                t!("library.no_bucket").into_owned()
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
                t!("library.meta_page", page = reading.page + 1, count = count).into_owned()
            }
            (count, _) if count > 0 => t!("library.meta_pages", count = count).into_owned(),
            _ => t!("library.meta_not_opened").into_owned(),
        };
        let meta = if document.remote_key.is_some() {
            t!("library.meta_synced", meta = meta).into_owned()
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
            .clickable()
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
                            icon_button(
                                format!("rename-{rename_id}"),
                                IconName::Pencil,
                                t!("library.rename_file"),
                            )
                            .ghost()
                            .small()
                            .on_click(cx.listener(
                                move |this, _: &ClickEvent, window, cx| {
                                    cx.stop_propagation();
                                    this.confirm_rename_document(rename_id.clone(), window, cx);
                                },
                            )),
                        )
                        .child(
                            icon_button(
                                format!("remove-{document_id}"),
                                IconName::Trash,
                                t!("library.remove_from_library"),
                            )
                            .ghost()
                            .small()
                            .on_click(cx.listener(
                                move |this, _: &ClickEvent, window, cx| {
                                    cx.stop_propagation();
                                    this.confirm_remove_document(document_id.clone(), window, cx);
                                },
                            )),
                        )
                    })
                    .child(
                        icon_button(
                            format!("reveal-{reveal_id}"),
                            IconName::LocateFixed,
                            t!("library.show_on_device"),
                        )
                        .ghost()
                        .small()
                        .on_click(cx.listener(
                            move |this, _: &ClickEvent, _window, cx| {
                                cx.stop_propagation();
                                this.show_document_on_disk(&reveal_id, cx);
                            },
                        )),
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
                    serif_heading(
                        t!(
                            "library.no_match_title",
                            query = self.library_view.query().trim()
                        ),
                        30.,
                        34.,
                    )
                    .text_color(theme::ink()),
                )
                .child(
                    div()
                        .text_size(theme::rem(13.5))
                        .text_color(theme::muted())
                        .child(t!("library.no_match_hint")),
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
            .child(serif_heading(t!("library.empty_title"), 34., 38.).text_color(theme::ink()))
            .child(
                div()
                    .max_w(px(420.))
                    .text_center()
                    .text_size(theme::rem(13.5))
                    .line_height(theme::rem(21.))
                    .text_color(theme::muted())
                    .child(t!("library.empty_body")),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        button("empty-open")
                            .primary()
                            .icon(IconName::FolderOpen)
                            .label(t!("library.open_a_pdf"))
                            .on_click(cx.listener(Self::on_open_click)),
                    )
                    .child(
                        button("empty-settings")
                            .icon(IconName::Cloud)
                            .label(t!("library.connect_bucket"))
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
                .title(t!("library.rename_file"))
                .close_button(false)
                .child(Input::new(&input))
                .footer(
                    DialogFooter::new().child(
                        button("rename-save")
                            .label(t!("common.save"))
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
                t!("library.remove_synced_body", title = title.clone()).into_owned()
            } else {
                t!("library.remove_local_body", title = title.clone()).into_owned()
            };
            alert
                .title(t!("library.remove_title"))
                .description(description)
                .confirm()
                .ok_text(t!("common.remove"))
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
