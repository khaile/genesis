//! The library: every PDF this reader knows about.

use std::cell::Cell;

use gpui_kit::{
    ClickEvent, Context, Div, Focusable as _, ImageSource, ObjectFit, Stateful, Window,
    assets::IconName,
    component::{
        Disableable as _, Icon, Selectable as _, Sizable as _, WindowExt as _,
        button::{ButtonVariant, ButtonVariants as _},
        dialog::DialogFooter,
        input::{Input, InputEvent, InputState},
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
    library_view::{LibraryLayout, PAGE_SIZE},
    theme,
};

impl GenesisApp {
    pub(crate) fn render_library(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let has_bucket = self.bucket_config.has_target();
        // The gallery fills the window with as many covers as fit; the list
        // keeps its fixed page of rows.
        let page_size = match self.library_view.layout() {
            LibraryLayout::List => PAGE_SIZE,
            LibraryLayout::Gallery => gallery_page_size(
                f32::from(window.bounds().size.width),
                f32::from(window.bounds().size.height),
            ),
        };
        self.library_view.set_page_size(page_size);

        let mut page = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(self.library_header(cx));

        if self.library_view.has_entries() || !self.library_view.query().is_empty() {
            page = page.child(self.library_search_bar());
        }

        if self.library_view.rows().is_empty() {
            page = page.child(self.empty_library(cx));
        } else {
            let (start, end) = self.library_view.page_bounds();
            if self.library_view.layout() == LibraryLayout::Gallery {
                page = page.child(self.library_gallery(start, end, cx));
            } else {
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
                page = page.child(list);
            }
            page = page.child(self.library_pagination(cx));
        }

        // The bucket location sits in the footer, before the status, and
        // only when a bucket is configured.
        let location = has_bucket.then(|| self.bucket_config.location_label());
        page.child(self.status_bar(t!("library.status_hint"), location.map(Into::into)))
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

    fn library_header(&mut self, cx: &mut Context<Self>) -> Div {
        let layout = self.library_view.layout();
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
                    .items_center()
                    .gap_1()
                    .child(
                        icon_button("library-list", IconName::List, t!("library.list_view"))
                            .ghost()
                            .selected(layout == LibraryLayout::List)
                            .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                this.set_library_layout(LibraryLayout::List, cx);
                            })),
                    )
                    .child(
                        icon_button(
                            "library-gallery",
                            IconName::LayoutGrid,
                            t!("library.gallery_view"),
                        )
                        .ghost()
                        .selected(layout == LibraryLayout::Gallery)
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, _window, cx| {
                                this.set_library_layout(LibraryLayout::Gallery, cx);
                            },
                        )),
                    ),
            )
    }

    /// Switch the library between the list and the cover gallery.
    pub(crate) fn set_library_layout(&mut self, layout: LibraryLayout, cx: &mut Context<Self>) {
        if self.library_view.layout() == layout {
            return;
        }
        self.library_view.set_layout(layout);
        self.save_library_layout(layout);
        cx.notify();
    }

    /// One page of documents as cover cards.
    fn library_gallery(
        &mut self,
        start: usize,
        end: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut gallery = div()
            .flex()
            .flex_wrap()
            .items_start()
            .gap(px(20.))
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .px(px(48.))
            .pb(px(40.));
        for index in start..end {
            gallery = gallery.child(self.library_card(index, cx));
        }
        gallery
    }

    /// A document as a cover card: the cover, its title, and progress.
    fn library_card(&self, index: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let entry = &self.library_view.rows()[index];
        let document = &entry.document;
        let reading = entry.reading;
        let open_id = document.id.clone();
        let page_count = document.page_count.unwrap_or(0);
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
        div()
            .id(document.id.clone())
            .w(px(176.))
            .flex()
            .flex_col()
            .gap_2()
            .p(px(8.))
            .rounded(px(6.))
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
                    .w_full()
                    .h(px(226.))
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
                    .font_family(theme::SERIF)
                    .text_size(theme::rem(15.))
                    .line_height(theme::rem(19.))
                    .line_clamp(2)
                    .text_ellipsis()
                    .child(document.title.clone()),
            )
            .child(
                div()
                    .text_size(theme::rem(11.))
                    .text_color(theme::muted())
                    .truncate()
                    .child(meta),
            )
            .child(
                div()
                    .w_full()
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

/// Cover cards that fit in a window of `width` x `height` logical pixels,
/// used as the gallery's page size.
fn gallery_page_size(width: f32, height: f32) -> usize {
    // One card and its gap (see `library_card` and `library_gallery`), the
    // grid's side padding, and the header, search bar, pagination and status
    // bar around it.
    const CARD_WIDTH: f32 = 176.0;
    const CARD_HEIGHT: f32 = 320.0;
    const GAP: f32 = 20.0;
    const SIDE_PADDING: f32 = 96.0;
    const CHROME_HEIGHT: f32 = 250.0;

    let columns = ((width - SIDE_PADDING + GAP) / (CARD_WIDTH + GAP))
        .floor()
        .max(1.0);
    // A partly visible row is still usable: the gallery scrolls.
    let rows = ((height - CHROME_HEIGHT + GAP) / (CARD_HEIGHT + GAP))
        .ceil()
        .max(1.0);
    ((columns * rows) as usize).clamp(PAGE_SIZE, 60)
}

#[cfg(test)]
mod tests {
    use super::gallery_page_size;

    #[test]
    fn gallery_page_grows_with_the_window() {
        // The default window fits two rows of five covers.
        assert_eq!(gallery_page_size(1121.0, 813.0), 10);
        // A taller window fits more rows.
        assert!(gallery_page_size(1121.0, 1400.0) > 10);
        // A narrow window never drops below a list page.
        assert_eq!(gallery_page_size(400.0, 400.0), 10);
    }
}
