//! Shared view chrome: the root view and its modal cards.

pub mod library;
pub mod reader;
pub mod settings;

use rune::{Cursor, Cx, El, SurfaceFit, col, el, row, text};

use crate::{
    app::{CategorizePicker, Dialog, GenesisApp},
    components::{self, ButtonKind},
    i18n::{t, tr},
    theme,
};

/// Most category suggestions shown under the field at once.
const MAX_SUGGESTIONS: usize = 8;

/// The root view of the Genesis window.
pub fn view(app: &GenesisApp, _cx: &mut Cx<GenesisApp>) -> El {
    let content = match app.view {
        crate::app::View::Library => app.library_view_el(),
        crate::app::View::Reader => app.reader_view_el(),
    };
    let mut root = col()
        .key("root")
        .w_full()
        .h_full()
        .fill(theme::paper())
        .on_layout_tx(|app: &mut GenesisApp, [_, _, width, height], tx| {
            app.set_window_height(height);
            app.set_window_width(width, tx)
        })
        .on_drop_files(|app: &mut GenesisApp, paths, tx| app.import_paths(paths.to_vec(), tx))
        .child(content);
    if let Some(settings) = app.settings_modal_el() {
        root = root.child(settings);
    }
    if let Some(toast) = app.toast_el() {
        root = root.child(toast);
    }
    if let Some(dialog) = app.dialog_el() {
        root = root.child(dialog);
    }
    root
}

impl GenesisApp {
    /// The floating toast in the bottom-right corner, above the status bar.
    pub(crate) fn toast_el(&self) -> Option<El> {
        let toast = self.toast.as_ref()?;
        let scale = self.text_scale();
        let (glyph, color) = match toast.kind {
            crate::app::StatusKind::Info => ("ⓘ", theme::info()),
            crate::app::StatusKind::Success => ("✓", theme::success()),
            crate::app::StatusKind::Error => ("✕", theme::danger()),
        };
        let action = toast.action.map(|action| {
            let (key, label) = match action {
                crate::app::ToastAction::Install => ("toast-action", "Update"),
                crate::app::ToastAction::Restart => ("toast-action", "Restart now"),
            };
            components::button(key, label, ButtonKind::Primary, scale).on_press(
                move |app: &mut GenesisApp, tx: &mut rune::Tx| app.handle_toast_action(action, tx),
            )
        });
        let dismiss = toast.action.map(|_| {
            components::icon_button("toast-dismiss", "✕", "Dismiss", ButtonKind::Ghost, scale)
                .on_press(|app: &mut GenesisApp, tx: &mut rune::Tx| app.dismiss_toast(tx))
        });
        Some(
            row()
                .key("toast")
                .pin(None, None, Some(5.0), Some(34.0))
                .w(theme::rem(scale, 420.0))
                .center_y()
                .gap(theme::rem(scale, 8.0))
                .padding(theme::rem(scale, 12.0))
                .radius(theme::rem(scale, 4.0))
                .border(1.0, theme::border())
                .fill(theme::surface())
                .on_press(|_: &mut GenesisApp, _: &mut rune::Tx| {})
                .child(
                    text(glyph)
                        .font(theme::body(scale, 12.0, theme::WEIGHT_REGULAR))
                        .color(color),
                )
                .child(
                    text(toast.message.clone())
                        .grow(1.0)
                        .wrap()
                        .font(theme::body(scale, 12.5, theme::WEIGHT_REGULAR))
                        .color(theme::ink()),
                )
                .children(action)
                .children(dismiss),
        )
    }
}

impl GenesisApp {
    /// The modal card over the current view, if one is open.
    pub(crate) fn dialog_el(&self) -> Option<El> {
        let scale = self.text_scale();
        let card = match self.dialog.as_ref()? {
            Dialog::About => self.about_card(scale),
            Dialog::Rename { document, input } => self.rename_card(document, input, scale),
            Dialog::Categorize { document, picker } => {
                self.categorize_card(document, picker, scale)
            }
            Dialog::RenameCategory { category, input } => {
                self.rename_category_card(category, input, scale)
            }
            Dialog::Remove { document } => self.remove_card(document, scale),
        };
        Some(
            el().key("dialog-scrim")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .fill(theme::overlay())
                .justify_center()
                .center_y()
                .on_press(|_: &mut GenesisApp, _: &mut rune::Tx| {})
                .child(card),
        )
    }

    fn about_card(&self, scale: f32) -> El {
        let mut body = col()
            .w(theme::rem(scale, 380.0))
            .padding(theme::rem(scale, 20.0))
            .gap(theme::rem(scale, 12.0))
            .items_center()
            .radius(theme::rem(scale, 10.0))
            .fill(theme::surface())
            .border(1.0, theme::border())
            .on_press(|_: &mut GenesisApp, _: &mut rune::Tx| {});
        if let Some(icon) = &self.app_icon {
            body = body.child(
                el().w(theme::rem(scale, 96.0))
                    .h(theme::rem(scale, 96.0))
                    .pixels_fit(icon, SurfaceFit::Fit),
            );
        }
        body = body
            .child(
                text(genesis_core::brand::DISPLAY_NAME)
                    .font(theme::serif(scale, 30.0, theme::WEIGHT_REGULAR))
                    .color(theme::ink()),
            )
            .child(
                text(format!(
                    "Version {} ({})",
                    self.update.version, self.update.commit
                ))
                .font(theme::body(scale, 12.5, theme::WEIGHT_REGULAR))
                .color(theme::muted()),
            )
            .child(
                text("A quiet, local-first PDF reader.")
                    .font(theme::body(scale, 12.5, theme::WEIGHT_REGULAR))
                    .color(theme::faint()),
            );

        fn status_text(message: String, color: rune::Color, scale: f32) -> El {
            text(message)
                .wrap()
                .max_w(theme::rem(scale, 300.0))
                .font(theme::body(scale, 12.5, theme::WEIGHT_REGULAR))
                .color(color)
        }

        use crate::update::UpdateStatus;
        let update_controls: Vec<El> = match &self.update.status {
            UpdateStatus::Idle => vec![
                components::button(
                    "update-check",
                    "Check for Updates",
                    ButtonKind::Secondary,
                    scale,
                )
                .on_press(|app: &mut GenesisApp, tx: &mut rune::Tx| app.check_for_updates(tx)),
            ],
            UpdateStatus::Checking => vec![
                components::button(
                    "update-checking",
                    "Checking for updates…",
                    ButtonKind::Secondary,
                    scale,
                )
                .opacity(0.5),
            ],
            UpdateStatus::UpToDate => vec![
                status_text(
                    format!("{} is up to date.", genesis_core::brand::DISPLAY_NAME),
                    theme::muted(),
                    scale,
                ),
                components::button(
                    "update-check-again",
                    "Check Again",
                    ButtonKind::Secondary,
                    scale,
                )
                .on_press(|app: &mut GenesisApp, tx: &mut rune::Tx| app.check_for_updates(tx)),
            ],
            UpdateStatus::Available(info) => vec![
                status_text(
                    format!("Version {} is available.", info.version),
                    theme::ink(),
                    scale,
                ),
                components::button(
                    "update-install",
                    format!("Update to {}", info.version),
                    ButtonKind::Primary,
                    scale,
                )
                .on_press(|app: &mut GenesisApp, tx: &mut rune::Tx| app.install_update(tx)),
            ],
            UpdateStatus::Updating(version) => vec![
                status_text(
                    format!("Downloading and installing {version}…"),
                    theme::muted(),
                    scale,
                ),
                components::button(
                    "update-installing",
                    "Updating…",
                    ButtonKind::Secondary,
                    scale,
                )
                .opacity(0.5),
            ],
            UpdateStatus::Ready { version, .. } => vec![
                status_text(
                    format!("Version {version} is installed. Restart to use it."),
                    theme::ink(),
                    scale,
                ),
                components::button("update-restart", "Restart Now", ButtonKind::Primary, scale)
                    .on_press(|app: &mut GenesisApp, tx: &mut rune::Tx| {
                        app.restart_after_update(tx)
                    }),
            ],
            UpdateStatus::Error(message) => vec![
                status_text(message.clone(), theme::danger(), scale),
                components::button("update-retry", "Try Again", ButtonKind::Secondary, scale)
                    .on_press(|app: &mut GenesisApp, tx: &mut rune::Tx| app.check_for_updates(tx)),
            ],
        };

        for control in update_controls {
            body = body.child(control);
        }

        body.child(
            components::button("about-close", "Close", ButtonKind::Secondary, scale)
                .on_press(|app: &mut GenesisApp, _: &mut rune::Tx| app.close_dialog()),
        )
    }

    fn rename_card(
        &self,
        document: &genesis_core::db::Document,
        input: &rune::TextEdit,
        scale: f32,
    ) -> El {
        let _ = document;
        col()
            .w(theme::rem(scale, 360.0))
            .padding(theme::rem(scale, 20.0))
            .gap(theme::rem(scale, 12.0))
            .radius(theme::rem(scale, 10.0))
            .fill(theme::surface())
            .border(1.0, theme::border())
            .on_press(|_: &mut GenesisApp, _: &mut rune::Tx| {})
            .child(
                text("Rename File")
                    .font(theme::serif(scale, 22.0, theme::WEIGHT_REGULAR))
                    .color(theme::ink()),
            )
            .child(
                el().w_full()
                    .h(theme::rem(scale, 32.0))
                    .px(theme::rem(scale, 8.0))
                    .center_y()
                    .radius(theme::rem(scale, 6.0))
                    .fill(theme::paper())
                    .border(1.0, theme::border())
                    .child(
                        rune::text_input(input, theme::body(scale, 13.0, theme::WEIGHT_REGULAR))
                            .key("rename-input")
                            .w_full()
                            .on_edit(|app: &mut GenesisApp| match app.dialog.as_mut() {
                                Some(Dialog::Rename { input, .. }) => input,
                                _ => unreachable!("rename field outside its dialog"),
                            })
                            .on_submit(|app: &mut GenesisApp, tx: &mut rune::Tx| {
                                app.submit_rename(tx)
                            })
                            .on_escape(|app: &mut GenesisApp, _: &mut rune::Tx| app.close_dialog()),
                    ),
            )
            .child(
                row()
                    .justify_end()
                    .gap(theme::rem(scale, 8.0))
                    .child(
                        components::button("rename-cancel", "Cancel", ButtonKind::Ghost, scale)
                            .on_press(|app: &mut GenesisApp, _: &mut rune::Tx| app.close_dialog()),
                    )
                    .child(
                        components::button("rename-save", "Save", ButtonKind::Primary, scale)
                            .on_press(|app: &mut GenesisApp, tx: &mut rune::Tx| {
                                app.submit_rename(tx)
                            }),
                    ),
            )
    }

    /// The category editor: toggled chips, a text field, and suggestions.
    fn categorize_card(
        &self,
        document: &genesis_core::db::Document,
        picker: &CategorizePicker,
        scale: f32,
    ) -> El {
        let query = picker.query();
        let typed = !query.is_empty();
        let mut body = col()
            .w(theme::rem(scale, 420.0))
            .padding(theme::rem(scale, 20.0))
            .gap(theme::rem(scale, 12.0))
            .radius(theme::rem(scale, 10.0))
            .fill(theme::surface())
            .border(1.0, theme::border())
            .on_press(|_: &mut GenesisApp, _: &mut rune::Tx| {})
            .child(
                text(tr(
                    "library.categorize_title",
                    &[("title".to_string(), document.title.clone())],
                ))
                .font(theme::serif(scale, 22.0, theme::WEIGHT_REGULAR))
                .color(theme::ink()),
            )
            .child(self.category_input(picker, scale));
        if typed {
            body = body.child(self.category_suggestions(picker, scale));
        } else if !picker.categories.is_empty() {
            body = body.child(self.category_chips(picker, scale));
        }
        body.child(
            text(t("library.categorize_hint"))
                .wrap()
                .font(theme::body(scale, 11.5, theme::WEIGHT_REGULAR))
                .color(theme::muted()),
        )
        .child(
            row()
                .justify_end()
                .gap(theme::rem(scale, 8.0))
                .child(
                    components::button("categorize-cancel", "Cancel", ButtonKind::Ghost, scale)
                        .on_press(|app: &mut GenesisApp, _: &mut rune::Tx| app.close_dialog()),
                )
                .child(
                    components::button("categorize-save", "Save", ButtonKind::Primary, scale)
                        .on_press(|app: &mut GenesisApp, tx: &mut rune::Tx| app.submit_categorize(tx)),
                ),
        )
    }

    /// The Categorize dialog's text field.
    fn category_input(&self, picker: &CategorizePicker, scale: f32) -> El {
        el().w_full()
            .h(theme::rem(scale, 32.0))
            .px(theme::rem(scale, 8.0))
            .center_y()
            .radius(theme::rem(scale, 6.0))
            .fill(theme::paper())
            .border(1.0, theme::border())
            .child(
                rune::text_input(&picker.input, theme::body(scale, 13.0, theme::WEIGHT_REGULAR))
                    .key("categorize-input")
                    .w_full()
                    .placeholder(t("library.category_placeholder"), theme::faint())
                    .on_edit(|app: &mut GenesisApp| match app.dialog.as_mut() {
                        Some(Dialog::Categorize { picker, .. }) => &mut picker.input,
                        _ => unreachable!("category field outside its dialog"),
                    })
                    .on_submit(|app: &mut GenesisApp, tx: &mut rune::Tx| {
                        app.accept_category_typed(tx)
                    })
                    .on_escape(|app: &mut GenesisApp, _: &mut rune::Tx| app.close_dialog()),
            )
    }

    /// Every category as a toggle chip, shown while the field is empty.
    fn category_chips(&self, picker: &CategorizePicker, scale: f32) -> El {
        let mut chips = row().flex_wrap().items_center().gap(theme::rem(scale, 6.0));
        for (category, is_selected) in picker.visible() {
            let name = category.clone();
            chips = chips.child(
                components::chip(
                    format!("category-toggle-{category}"),
                    category.clone(),
                    Some(theme::category_color(picker.hue(&category))),
                    is_selected,
                    scale,
                )
                .on_press(move |app: &mut GenesisApp, _: &mut rune::Tx| {
                    app.toggle_category(&name)
                }),
            );
        }
        chips
    }

    /// The suggestion list under the field while typing: matching categories,
    /// then a create row when the typed name is new.
    fn category_suggestions(&self, picker: &CategorizePicker, scale: f32) -> El {
        let mut list = col()
            .radius(theme::rem(scale, 4.0))
            .border(1.0, theme::border());
        for (category, is_selected) in picker.visible().into_iter().take(MAX_SUGGESTIONS) {
            let name = category.clone();
            let color = theme::category_color(picker.hue(&category));
            list = list.child(
                row()
                    .key(format!("category-suggestion-{category}"))
                    .center_y()
                    .gap(theme::rem(scale, 8.0))
                    .px(theme::rem(scale, 8.0))
                    .py(theme::rem(scale, 5.0))
                    .cursor(Cursor::Pointer)
                    .hover(theme::surface())
                    .on_press(move |app: &mut GenesisApp, _: &mut rune::Tx| {
                        app.toggle_category(&name)
                    })
                    .child(
                        el().size(theme::rem(scale, 5.0), theme::rem(scale, 5.0))
                            .radius(theme::rem(scale, 2.5))
                            .fill(color),
                    )
                    .child(
                        text(category.clone())
                            .grow(1.0)
                            .truncate()
                            .font(theme::body(scale, 11.5, theme::WEIGHT_REGULAR))
                            .color(theme::ink()),
                    )
                    .children(is_selected.then(|| {
                        text("✓")
                            .font(theme::body(scale, 11.5, theme::WEIGHT_REGULAR))
                            .color(color)
                    })),
            );
        }
        if picker.creates() {
            let name = picker.query();
            list = list.child(
                row()
                    .key("category-suggestion-create")
                    .center_y()
                    .gap(theme::rem(scale, 8.0))
                    .px(theme::rem(scale, 8.0))
                    .py(theme::rem(scale, 5.0))
                    .cursor(Cursor::Pointer)
                    .hover(theme::surface())
                    .on_press(move |app: &mut GenesisApp, _: &mut rune::Tx| {
                        app.toggle_category(&name)
                    })
                    .child(
                        text("+")
                            .font(theme::body(scale, 11.5, theme::WEIGHT_REGULAR))
                            .color(theme::muted()),
                    )
                    .child(
                        text(tr(
                            "library.create_category",
                            &[("name".to_string(), picker.query())],
                        ))
                        .font(theme::body(scale, 11.5, theme::WEIGHT_REGULAR))
                        .color(theme::muted()),
                    ),
            );
        }
        list
    }

    fn rename_category_card(
        &self,
        category: &str,
        input: &rune::TextEdit,
        scale: f32,
    ) -> El {
        col()
            .w(theme::rem(scale, 360.0))
            .padding(theme::rem(scale, 20.0))
            .gap(theme::rem(scale, 12.0))
            .radius(theme::rem(scale, 10.0))
            .fill(theme::surface())
            .border(1.0, theme::border())
            .on_press(|_: &mut GenesisApp, _: &mut rune::Tx| {})
            .child(
                text(tr(
                    "library.rename_category_title",
                    &[("category".to_string(), category.to_string())],
                ))
                .font(theme::serif(scale, 22.0, theme::WEIGHT_REGULAR))
                .color(theme::ink()),
            )
            .child(
                el().w_full()
                    .h(theme::rem(scale, 32.0))
                    .px(theme::rem(scale, 8.0))
                    .center_y()
                    .radius(theme::rem(scale, 6.0))
                    .fill(theme::paper())
                    .border(1.0, theme::border())
                    .child(
                        rune::text_input(input, theme::body(scale, 13.0, theme::WEIGHT_REGULAR))
                            .key("rename-category-input")
                            .w_full()
                            .on_edit(|app: &mut GenesisApp| match app.dialog.as_mut() {
                                Some(Dialog::RenameCategory { input, .. }) => input,
                                _ => unreachable!("rename category field outside its dialog"),
                            })
                            .on_submit(|app: &mut GenesisApp, tx: &mut rune::Tx| {
                                app.submit_rename_category(tx)
                            })
                            .on_escape(|app: &mut GenesisApp, _: &mut rune::Tx| app.close_dialog()),
                    ),
            )
            .child(
                text(t("library.rename_category_hint"))
                    .wrap()
                    .font(theme::body(scale, 11.5, theme::WEIGHT_REGULAR))
                    .color(theme::muted()),
            )
            .child(
                row()
                    .justify_end()
                    .gap(theme::rem(scale, 8.0))
                    .child(
                        components::button(
                            "rename-category-cancel",
                            "Cancel",
                            ButtonKind::Ghost,
                            scale,
                        )
                        .on_press(|app: &mut GenesisApp, _: &mut rune::Tx| app.close_dialog()),
                    )
                    .child(
                        components::button(
                            "rename-category-save",
                            "Save",
                            ButtonKind::Primary,
                            scale,
                        )
                        .on_press(|app: &mut GenesisApp, tx: &mut rune::Tx| {
                            app.submit_rename_category(tx)
                        }),
                    ),
            )
    }

    fn remove_card(&self, document: &genesis_core::db::Document, scale: f32) -> El {
        let title = document.title.clone();
        let description = if document.remote_key.is_some() {
            format!("“{title}” will be deleted from this device and from your bucket.")
        } else {
            format!("“{title}” will be permanently deleted from this device.")
        };
        col()
            .w(theme::rem(scale, 360.0))
            .padding(theme::rem(scale, 20.0))
            .gap(theme::rem(scale, 12.0))
            .radius(theme::rem(scale, 10.0))
            .fill(theme::surface())
            .border(1.0, theme::border())
            .on_press(|_: &mut GenesisApp, _: &mut rune::Tx| {})
            .child(
                text("Remove from library?")
                    .font(theme::serif(scale, 22.0, theme::WEIGHT_REGULAR))
                    .color(theme::ink()),
            )
            .child(
                text(description)
                    .wrap()
                    .font(theme::body(scale, 12.5, theme::WEIGHT_REGULAR))
                    .color(theme::muted()),
            )
            .child(
                row()
                    .justify_end()
                    .gap(theme::rem(scale, 8.0))
                    .child(
                        components::button("remove-cancel", "Cancel", ButtonKind::Ghost, scale)
                            .on_press(|app: &mut GenesisApp, _: &mut rune::Tx| app.close_dialog()),
                    )
                    .child(
                        components::button("remove-confirm", "Remove", ButtonKind::Primary, scale)
                            .fill(theme::danger())
                            .border(1.0, theme::danger())
                            .on_press(|app: &mut GenesisApp, tx: &mut rune::Tx| {
                                app.submit_remove(tx)
                            }),
                    ),
            )
    }
}
