//! The library: every PDF this reader knows about.

use std::cell::Cell;

use gpui_kit::{
    AnyElement, App, ClickEvent, Context, Div, Focusable as _, ImageSource, ObjectFit,
    SharedString, Stateful, Window,
    assets::IconName,
    component::{
        Disableable as _, Icon, Selectable as _, Sizable as _, WindowExt as _,
        button::{ButtonVariant, ButtonVariants as _},
        dialog::DialogFooter,
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu, PopupMenu, PopupMenuItem},
        scroll::ScrollableElement as _,
        tooltip::Tooltip,
    },
    div, img,
    prelude::*,
    px, relative, rems,
};
use rust_i18n::t;

use genesis_core::brand;

use crate::{
    app::{GenesisApp, View},
    components::{
        ButtonCursorExt, ClickableExt, button, chip, eyebrow, icon_button, serif_heading,
    },
    library_view::{LibraryLayout, PAGE_SIZE, reading_percent},
    theme,
};

use super::category_picker::CategoryPicker;

impl GenesisApp {
    pub(crate) fn render_library(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let has_bucket = self.bucket_config.has_target();
        let viewport_width = f32::from(window.bounds().size.width);
        // The gallery fills the window with as many covers as fit; the list
        // keeps its fixed page of rows.
        let page_size = match self.library_view.layout() {
            LibraryLayout::List => PAGE_SIZE,
            LibraryLayout::Gallery => {
                gallery_page_size(viewport_width, f32::from(window.bounds().size.height))
            }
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
        if !self.library_view.categories().is_empty() {
            page = page.child(self.library_category_filters(cx));
        }

        if self.library_view.rows().is_empty() {
            page = page.child(self.empty_library(cx));
        } else {
            let (start, end) = self.library_view.page_bounds();
            if self.library_view.layout() == LibraryLayout::Gallery {
                let (_, card_width, _) = gallery_metrics(viewport_width - GALLERY_SIDE_PADDING);
                page = page.child(self.library_gallery(start, end, card_width, cx));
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

    /// One page of documents as cover cards, each `card_width` wide.
    fn library_gallery(
        &mut self,
        start: usize,
        end: usize,
        card_width: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut gallery = div()
            .flex()
            .flex_wrap()
            .items_start()
            .gap(px(GALLERY_GAP))
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .px(px(GALLERY_SIDE_PADDING / 2.0))
            .pb(px(40.));
        for index in start..end {
            gallery = gallery.child(self.library_card(index, card_width, cx));
        }
        gallery
    }

    /// File actions for one document, shared by the gallery cards and list
    /// rows behind a single ellipsis menu.
    fn library_actions_menu(
        &self,
        document_id: String,
        belongs_here: bool,
        cx: &Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        let app = cx.entity();
        move |mut menu: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
            // Categories are local metadata, so any document can be
            // categorized from here, also one shared from another bucket.
            let categorize_app = app.clone();
            let id = document_id.clone();
            let label = t!("library.categorize").into_owned();
            menu = menu.item(
                PopupMenuItem::element(menu_row(IconName::Tag, label.clone(), false))
                    .accessibility_label(label)
                    .on_click(move |_, window, cx| {
                        categorize_app.update(cx, |this, cx| {
                            this.confirm_categorize_document(id.clone(), window, cx);
                        });
                    }),
            );
            if belongs_here {
                let rename_app = app.clone();
                let id = document_id.clone();
                let label = t!("library.rename_file").into_owned();
                menu = menu.item(
                    PopupMenuItem::element(menu_row(IconName::Pencil, label.clone(), false))
                        .accessibility_label(label)
                        .on_click(move |_, window, cx| {
                            rename_app.update(cx, |this, cx| {
                                this.confirm_rename_document(id.clone(), window, cx);
                            });
                        }),
                );
            }
            let reveal_app = app.clone();
            let id = document_id.clone();
            let label = t!("library.show_on_device").into_owned();
            menu = menu.item(
                PopupMenuItem::element(menu_row(IconName::LocateFixed, label.clone(), false))
                    .accessibility_label(label)
                    .on_click(move |_, _, cx| {
                        reveal_app.update(cx, |this, cx| this.show_document_on_disk(&id, cx));
                    }),
            );
            if belongs_here {
                let remove_app = app.clone();
                let id = document_id.clone();
                let label = t!("library.remove_from_library").into_owned();
                menu = menu.item(
                    PopupMenuItem::element(menu_row(IconName::Trash, label.clone(), true))
                        .accessibility_label(label)
                        .on_click(move |_, window, cx| {
                            remove_app.update(cx, |this, cx| {
                                this.confirm_remove_document(id.clone(), window, cx);
                            });
                        }),
                );
            }
            menu
        }
    }

    /// A document as a cover card: the cover, its progress, and a menu of
    /// file actions.
    fn library_card(&self, index: usize, card_width: f32, cx: &mut Context<Self>) -> Stateful<Div> {
        let entry = &self.library_view.rows()[index];
        let document = &entry.document;
        let reading = entry.reading;
        let open_id = document.id.clone();
        let title = document.title.clone();
        let categories = entry.categories.clone();
        let page_count = document.page_count.unwrap_or(0);
        let opened = reading.updated_at > 0;
        let percent = reading_percent(reading.page, page_count).filter(|_| opened);
        let progress = if page_count > 0 && opened {
            ((reading.page as f32 + 1.0) / page_count as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let meta = match (page_count, opened) {
            (count, true) if count > 0 => {
                t!("library.page_of", page = reading.page + 1, pages = count).into_owned()
            }
            (count, _) if count > 0 => crate::i18n::plural("library.meta_pages", count),
            _ => t!("library.meta_not_opened").into_owned(),
        };
        let meta = categories_suffix(meta, &categories);
        // Renaming or removing a document shared from another bucket happens
        // from that bucket's view, as in the list.
        let belongs_here = !self.bucket_config.has_target()
            || document
                .bucket
                .as_deref()
                .is_none_or(|bucket| bucket == self.bucket_config.scope_id());

        let menu = self.library_actions_menu(document.id.clone(), belongs_here, cx);

        div()
            .id(document.id.clone())
            .w(px(card_width))
            .flex()
            .flex_col()
            .gap_2()
            .p(px(8.))
            .rounded(px(6.))
            .hover(|style| style.bg(theme::surface()))
            .child(
                div()
                    .id(format!("open-{}", document.id))
                    .w_full()
                    .h(px(card_width * COVER_ASPECT))
                    .rounded(px(3.))
                    .overflow_hidden()
                    .border_1()
                    .border_color(theme::border())
                    .bg(theme::surface())
                    .clickable()
                    .aria_label(document.title.clone())
                    .tooltip(move |window, cx| Tooltip::new(title.clone()).build(window, cx))
                    .on_click(cx.listener(
                        move |this: &mut GenesisApp,
                              _: &ClickEvent,
                              window: &mut Window,
                              cx: &mut Context<GenesisApp>| {
                            this.open_document_by_id(&open_id, window, cx);
                        },
                    ))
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
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_size(theme::rem(11.))
                            .text_color(theme::muted())
                            .truncate()
                            .child(meta),
                    )
                    .child(
                        icon_button(
                            format!("menu-{}", document.id),
                            IconName::Ellipsis,
                            t!("library.more_actions"),
                        )
                        .ghost()
                        .small()
                        .dropdown_menu(menu),
                    ),
            )
            .child(reading_progress(progress, percent))
    }

    fn library_row(&self, index: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let entry = &self.library_view.rows()[index];
        let document = &entry.document;
        let reading = entry.reading;
        let page_count = document.page_count.unwrap_or(0);
        let categories = entry.categories.clone();
        let document_id = document.id.clone();
        let open_id = document.id.clone();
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
        let percent = reading_percent(reading.page, page_count).filter(|_| opened);
        let progress = if page_count > 0 && opened {
            ((reading.page as f32 + 1.0) / page_count as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let meta = match (page_count, opened) {
            (count, true) if count > 0 => {
                t!("library.page_of", page = reading.page + 1, pages = count).into_owned()
            }
            (count, _) if count > 0 => crate::i18n::plural("library.meta_pages", count),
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
                            .child(meta)
                            .children(categories.iter().map(|name| {
                                chip(
                                    format!("badge-{document_id}-{name}"),
                                    name.clone(),
                                    Some(theme::category_color(self.library_view.hue(name))),
                                    true,
                                )
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .child(div().w(px(126.)).child(reading_progress(progress, percent)))
                    .child(
                        icon_button(
                            format!("menu-{document_id}"),
                            IconName::Ellipsis,
                            t!("library.more_actions"),
                        )
                        .ghost()
                        .small()
                        .dropdown_menu(self.library_actions_menu(
                            document.id.clone(),
                            belongs_here,
                            cx,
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

    /// One chip per category, plus "All", filtering the library.
    fn library_category_filters(&mut self, cx: &mut Context<Self>) -> Div {
        let selected = self.library_view.category().map(str::to_string);
        let categories = self.library_view.categories();

        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .px(px(48.))
            .pb(px(14.))
            .child(
                chip(
                    "category-all",
                    t!("library.all_categories"),
                    None,
                    selected.is_none(),
                )
                .clickable()
                .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                    this.filter_library_category(None, cx);
                })),
            );
        for category in categories {
            let is_selected = selected
                .as_deref()
                .is_some_and(|selected| selected.eq_ignore_ascii_case(&category));
            let filter = category.clone();
            let rename = category.clone();
            row = row.child(
                chip(
                    format!("category-filter-{category}"),
                    category.clone(),
                    Some(theme::category_color(self.library_view.hue(&category))),
                    is_selected,
                )
                .clickable()
                .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                    this.filter_library_category(Some(filter.clone()), cx);
                }))
                .child(
                    div()
                        .id(format!("category-rename-{category}"))
                        .clickable()
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            this.confirm_rename_category(rename.clone(), window, cx);
                        }))
                        .child(
                            Icon::new(IconName::Pencil)
                                .xsmall()
                                .text_color(theme::faint()),
                        ),
                ),
            );
        }
        row
    }

    fn empty_library(&mut self, cx: &mut Context<Self>) -> Div {
        let query = self.library_view.query().trim().to_string();
        let category = self.library_view.category().map(str::to_string);
        if !query.is_empty() || category.is_some() {
            let (title, hint) = if query.is_empty() {
                (
                    t!(
                        "library.no_category_match_title",
                        category = category.unwrap_or_default()
                    )
                    .into_owned(),
                    t!("library.no_category_match_hint").into_owned(),
                )
            } else {
                (
                    t!("library.no_match_title", query = query).into_owned(),
                    t!("library.no_match_hint").into_owned(),
                )
            };
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_3()
                .px(px(48.))
                .child(serif_heading(title, 30., 34.).text_color(theme::ink()))
                .child(
                    div()
                        .text_size(theme::rem(13.5))
                        .text_color(theme::muted())
                        .child(hint),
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

    /// Ask for a document's categories and save them when confirmed.
    pub(crate) fn confirm_categorize_document(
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
        let categories = self.library_view.categories();
        let colors = self.library.category_colors().unwrap_or_default();
        let selected = entry.categories.clone();
        let picker = cx.new(|cx| CategoryPicker::new(categories, selected, colors, window, cx));
        let input = picker.read(cx).input().clone();
        let initial_focus = Cell::new(true);
        let app = cx.entity();

        let enter_picker = picker.clone();
        cx.subscribe_in(
            &input,
            window,
            move |_this, _input, event: &InputEvent, window, cx| {
                if !matches!(event, InputEvent::PressEnter { .. }) {
                    return;
                }
                // Enter commits the typed names into chips (splitting on
                // commas exactly like Save) and clears the field; an empty
                // field is a no-op, so saving stays an explicit Save/OK.
                enter_picker.update(cx, |picker, cx| picker.accept_typed(window, cx));
            },
        )
        .detach();

        window.open_dialog(cx, move |dialog, window, cx| {
            if initial_focus.replace(false) {
                input.focus_handle(cx).focus(window, cx);
                input.update(cx, |input, cx| input.select_all(window, cx));
            }
            let ok_picker = picker.clone();
            let ok_document = document.clone();
            let ok_app = app.clone();
            let save_picker = picker.clone();
            let save_document = document.clone();
            let save_app = app.clone();
            dialog
                .title(t!(
                    "library.categorize_title",
                    title = document.title.clone()
                ))
                .close_button(false)
                .child(picker.clone())
                .footer(
                    DialogFooter::new().child(
                        button("categorize-save")
                            .label(t!("common.save"))
                            .icon(IconName::Check)
                            .primary()
                            .on_click(move |_, window, cx| {
                                let categories = save_picker.read(cx).categories_to_save(cx);
                                save_app.update(cx, |this, cx| {
                                    this.categorize_document_now(&save_document, &categories, cx)
                                });
                                window.close_dialog(cx);
                            }),
                    ),
                )
                .on_ok(move |_, _, cx| {
                    let categories = ok_picker.read(cx).categories_to_save(cx);
                    ok_app.update(cx, |this, cx| {
                        this.categorize_document_now(&ok_document, &categories, cx)
                    });
                    true
                })
        });
    }

    /// Ask for a category's new name and apply it to every document.
    pub(crate) fn confirm_rename_category(
        &mut self,
        category: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(category.clone()));
        let initial_focus = Cell::new(true);
        let app = cx.entity();

        let enter_category = category.clone();
        cx.subscribe_in(
            &input,
            window,
            move |this, input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    let value = input.read(cx).value().to_string();
                    this.rename_category_now(&enter_category, &value, cx);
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
            let ok_category = category.clone();
            let ok_app = app.clone();
            let save_input = input.clone();
            let save_category = category.clone();
            let save_app = app.clone();
            dialog
                .title(t!(
                    "library.rename_category_title",
                    category = category.clone()
                ))
                .close_button(false)
                .child(Input::new(&input))
                .child(
                    div()
                        .text_size(theme::rem(11.5))
                        .text_color(theme::muted())
                        .child(t!("library.rename_category_hint")),
                )
                .footer(
                    DialogFooter::new().child(
                        button("rename-category-save")
                            .label(t!("common.save"))
                            .icon(IconName::Check)
                            .primary()
                            .on_click(move |_, window, cx| {
                                let value = save_input.read(cx).value().to_string();
                                save_app.update(cx, |this, cx| {
                                    this.rename_category_now(&save_category, &value, cx)
                                });
                                window.close_dialog(cx);
                            }),
                    ),
                )
                .on_ok(move |_, _, cx| {
                    let value = ok_input.read(cx).value().to_string();
                    ok_app.update(cx, |this, cx| {
                        this.rename_category_now(&ok_category, &value, cx)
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
        self.renderer.close();
        self.reload_library();
        self.library_view.set_visible(true);
        cx.notify();
    }
}

/// Reading progress shared by the gallery cards and list rows: a thin bar with
/// its percentage on the right.
fn reading_progress(progress: f32, percent: Option<u32>) -> Div {
    div()
        .w_full()
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .flex_1()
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
        .when_some(percent, |this, percent| {
            this.child(
                div()
                    .w(px(34.))
                    .text_right()
                    .text_size(theme::rem(11.))
                    .text_color(theme::muted())
                    .child(format!("{percent}%")),
            )
        })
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

/// A menu row: its icon, its label, and a pointer over the whole row.
///
/// GPUI Component's menu items set no cursor of their own. The icon is drawn
/// here, and the pointer surface extends by the row's padding (`0.5rem`) so
/// it covers the icon, the label, and the padding around them. It does not
/// block the click, which the menu item still handles.
fn menu_row(
    icon: IconName,
    label: impl Into<SharedString>,
    danger: bool,
) -> impl Fn(&mut Window, &mut App) -> AnyElement + 'static {
    let label: SharedString = label.into();
    move |_, _| {
        div()
            .flex()
            .flex_1()
            .items_center()
            .gap_1()
            .min_w(px(0.))
            .when(danger, |this| this.text_color(theme::danger()))
            .child(Icon::new(icon).xsmall().cursor_pointer())
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .cursor_pointer()
                    .child(label.clone()),
            )
            .child(
                div()
                    .id(SharedString::from(format!("menu-row-pointer-{label}")))
                    .absolute()
                    .top(rems(-0.5))
                    .bottom(rems(-0.5))
                    .left(rems(-0.5))
                    .right(rems(-0.5))
                    .cursor_pointer(),
            )
            .into_any_element()
    }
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
fn gallery_page_size(width: f32, height: f32) -> usize {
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
mod tests {
    use std::path::Path;

    use genesis_core::{
        config::BucketConfig,
        db::Db,
        library::{Library, LibraryPaths},
        preferences::Preferences,
    };
    use gpui_kit::{AnyWindowHandle, AppContext, Entity, TestAppContext, test::TestWindowExt};

    use super::{GALLERY_GAP, gallery_metrics, gallery_page_size};
    use crate::app::{AppServices, BuildInfo, GenesisApp};

    /// A minimal single-page PDF the import path accepts.
    fn tiny_pdf(label: &str) -> Vec<u8> {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>",
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", index + 1, object).as_bytes());
        }
        let xref_offset = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        out.extend_from_slice(label.as_bytes());
        out
    }

    /// Build the real app in a headless window wrapped in its Base Root so
    /// dialogs open, over a library that holds one imported document.
    fn open_app_with_book(
        cx: &mut TestAppContext,
        dir: &Path,
    ) -> (Entity<GenesisApp>, Db, String, AnyWindowHandle) {
        cx.update(gpui_kit::init);
        cx.update(crate::theme::init);
        let db = Db::open_in_memory().unwrap();
        let prefs = Preferences::new(db.clone());
        let (library, library_events) = Library::open(
            db.clone(),
            LibraryPaths::new(dir.join("library"), dir.join("covers")),
            BucketConfig::default(),
        )
        .unwrap();
        let book_path = dir.join("book.pdf");
        std::fs::write(&book_path, tiny_pdf("book")).unwrap();
        let book = library.import_file(&book_path).unwrap();

        let (_open_tx, open_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app_slot = None;
        let window = cx.add_window(|window, cx| {
            let app = cx.new(|cx| {
                GenesisApp::new(
                    AppServices {
                        library,
                        prefs,
                        library_events,
                        build: BuildInfo {
                            version: "test",
                            commit: "test",
                        },
                    },
                    None,
                    open_rx,
                    window,
                    cx,
                )
            });
            app_slot = Some(app.clone());
            gpui_kit::base::Root::new(app, window, cx)
        });
        let app = app_slot.take().unwrap();
        (app, db, book.id, window.into())
    }

    /// Open the real Categorize dialog in `window`.
    fn open_categorize_dialog(
        cx: &mut TestAppContext,
        window: AnyWindowHandle,
        app: &Entity<GenesisApp>,
        document_id: &str,
    ) {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            app.update(cx, |app, cx| {
                app.confirm_categorize_document(document_id.to_string(), window, cx);
            });
            window.render_frame(cx);
        })
        .unwrap();
    }

    /// CR-D-57: Enter on comma-separated names splits them into chips exactly
    /// like Save; an empty-field Enter is a no-op; Save persists both names.
    #[gpui_kit::test]
    fn categorize_dialog_enter_splits_comma_separated_names(cx: &mut TestAppContext) {
        // The app's thumbnail worker is a real thread whose channel wakeups
        // are cross-thread; let the test scheduler tolerate them.
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("library")).unwrap();
        std::fs::create_dir_all(dir.path().join("covers")).unwrap();
        let (app, db, document_id, window) = open_app_with_book(cx, dir.path());
        open_categorize_dialog(cx, window, &app, &document_id);

        cx.update_window(window, |_, window, cx| {
            window.input("Physics, Math", cx);
            window.press("enter", cx);
            app.update(cx, |app, _| {
                assert!(
                    app.status.is_none(),
                    "Enter commits chips and must not confirm the dialog"
                );
            });
            // The field is cleared; Enter again must be a no-op.
            window.press("enter", cx);
            app.update(cx, |app, _| {
                assert!(
                    app.status.is_none(),
                    "Enter on the empty field must not confirm the dialog"
                );
            });
            // Save is explicit and persists the two chips shown.
            window.click("categorize-save", cx);
            window.render_frame(cx);
        })
        .unwrap();

        assert_eq!(
            db.document_categories(&document_id).unwrap(),
            vec!["Math".to_string(), "Physics".to_string()],
            "saved document stores two separate categories"
        );
    }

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
