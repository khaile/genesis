//! Appearance and bucket connection settings.

use rune::{Cursor, El, TextEdit, col, el, row, text, text_input};

use genesis_core::brand;

use crate::{
    app::{GenesisApp, SettingsState},
    components::{self, ButtonKind},
    fonts::{MAX_SIZE, MIN_SIZE, SIZE_STEP},
    theme,
};

/// The settings form while it is open; the view only runs with it present.
fn settings(app: &mut GenesisApp) -> &mut SettingsState {
    app.settings.as_mut().expect("settings view without state")
}

fn namespace_edit(app: &mut GenesisApp) -> &mut TextEdit {
    &mut settings(app).namespace
}

fn bucket_edit(app: &mut GenesisApp) -> &mut TextEdit {
    &mut settings(app).bucket
}

fn prefix_edit(app: &mut GenesisApp) -> &mut TextEdit {
    &mut settings(app).prefix
}

fn access_key_edit(app: &mut GenesisApp) -> &mut TextEdit {
    &mut settings(app).access_key
}

fn secret_key_edit(app: &mut GenesisApp) -> &mut TextEdit {
    &mut settings(app).secret_key
}

fn font_filter_edit(app: &mut GenesisApp) -> &mut TextEdit {
    &mut settings(app).font_filter
}

impl GenesisApp {
    pub(crate) fn settings_view_el(&self) -> El {
        let scale = self.text_scale();
        let Some(settings) = self.settings.as_ref() else {
            return el();
        };
        let syncing = self.sync_running;

        let mut page = col()
            .key("settings")
            .grow(1.0)
            .min_h(0.0)
            .child(self.settings_header())
            .child(
                components::scroll_column("settings-scroll").child(
                    col()
                        .gap(theme::rem(scale, 24.0))
                        .max_w(theme::rem(scale, 680.0))
                        .self_center()
                        .w_full()
                        .px(theme::rem(scale, 32.0))
                        .py(theme::rem(scale, 36.0))
                        .child(section_intro(
                            scale,
                            "Make it yours",
                            "Choose the interface font and text size. Headings keep the \
                             display serif.",
                        ))
                        .child(
                            row()
                                .gap(theme::rem(scale, 24.0))
                                .items_start()
                                .child(
                                    field(
                                        scale,
                                        "Font family",
                                        "Any family installed on this machine.",
                                    )
                                    .grow(1.0)
                                    .child(self.font_family_picker(settings)),
                                )
                                .child(
                                    field(
                                        scale,
                                        "Font size",
                                        format!(
                                            "{MIN_SIZE:.0}–{MAX_SIZE:.0} px. Scales text and \
                                             controls across the app."
                                        ),
                                    )
                                    .grow(1.0)
                                    .child(self.font_size_stepper(settings)),
                                ),
                        )
                        .child(components::divider())
                        .child(section_intro(
                            scale,
                            "Bring your library along",
                            format!(
                                "{} talks to your Storage Bucket over the S3 API. PDFs \
                                 and reading progress stay on this machine; the bucket holds \
                                 the files.",
                                brand::DISPLAY_NAME
                            ),
                        ))
                        .child(
                            row()
                                .flex_wrap()
                                .gap(theme::rem(scale, 24.0))
                                .child(
                                    field(
                                        scale,
                                        "Namespace",
                                        "Your Hugging Face user or organization.",
                                    )
                                    .w(theme::rem(scale, 320.0))
                                    .child(
                                        components::text_field(
                                            "settings-namespace",
                                            "Namespace",
                                            &settings.namespace,
                                            scale,
                                            namespace_edit,
                                        ),
                                    ),
                                )
                                .child(
                                    field(
                                        scale,
                                        "Bucket",
                                        "The bucket name, without the namespace.",
                                    )
                                    .w(theme::rem(scale, 320.0))
                                    .child(
                                        components::text_field(
                                            "settings-bucket",
                                            "Bucket",
                                            &settings.bucket,
                                            scale,
                                            bucket_edit,
                                        ),
                                    ),
                                )
                                .child(
                                    field(
                                        scale,
                                        "Folder prefix",
                                        "PDFs are listed under this folder. Defaults to “pdfs”.",
                                    )
                                    .w(theme::rem(scale, 320.0))
                                    .child(
                                        components::text_field(
                                            "settings-prefix",
                                            "Folder prefix",
                                            &settings.prefix,
                                            scale,
                                            prefix_edit,
                                        ),
                                    ),
                                )
                                .child(
                                    field(
                                        scale,
                                        "S3 access key",
                                        "Starts with HFAK. Generated from a Hugging Face token.",
                                    )
                                    .w(theme::rem(scale, 320.0))
                                    .child(
                                        components::text_field(
                                            "settings-access-key",
                                            "S3 access key",
                                            &settings.access_key,
                                            scale,
                                            access_key_edit,
                                        ),
                                    ),
                                )
                                .child(
                                    field(
                                        scale,
                                        "S3 secret key",
                                        "Shown only once when the credentials are generated.",
                                    )
                                    .w(theme::rem(scale, 320.0))
                                    .child(self.secret_field(settings)),
                                ),
                        )
                        .child(
                            row()
                                .justify_between()
                                .center_y()
                                .gap(theme::rem(scale, 24.0))
                                .padding(theme::rem(scale, 16.0))
                                .radius(theme::rem(scale, 8.0))
                                .border(1.0, theme::border())
                                .fill(theme::surface())
                                .child(
                                    col()
                                        .gap(theme::rem(scale, 4.0))
                                        .child(
                                            text("Sync automatically")
                                                .font(theme::body(
                                                    scale,
                                                    13.0,
                                                    theme::WEIGHT_REGULAR,
                                                ))
                                                .color(theme::ink()),
                                        )
                                        .child(
                                            text(
                                                "Pull and upload changes when Genesis \
                                                 starts and every 5 minutes.",
                                            )
                                            .wrap()
                                            .font(theme::body(scale, 11.5, theme::WEIGHT_REGULAR))
                                            .color(theme::muted()),
                                        ),
                                )
                                .child(
                                    components::switch(
                                        "auto-sync",
                                        settings.auto_sync,
                                        "Sync automatically",
                                        scale,
                                    )
                                    .on_press(
                                        |app: &mut GenesisApp, tx: &mut rune::Tx| {
                                            if let Some(settings) = app.settings.as_mut() {
                                                settings.auto_sync = !settings.auto_sync;
                                            }
                                            tx.request_poll();
                                        },
                                    ),
                                ),
                        )
                        .child(
                            el().w_full()
                                .padding(theme::rem(scale, 12.0))
                                .radius(theme::rem(scale, 6.0))
                                .border(1.0, theme::accent_soft(0.25))
                                .fill(theme::accent_soft(0.06))
                                .child(
                                    text(
                                        "Generate credentials at huggingface.co → Settings → \
                                         Access Tokens → “Generate S3 credentials”. The endpoint \
                                         is https://<namespace>.s3.hf.co. Environment variables \
                                         HF_BUCKET, HF_S3_ACCESS_KEY and HF_S3_SECRET_KEY \
                                         override these fields.",
                                    )
                                    .wrap()
                                    .font(theme::body(scale, 11.5, theme::WEIGHT_REGULAR))
                                    .color(theme::muted()),
                                ),
                        ),
                ),
            )
            .child(
                row()
                    .justify_between()
                    .center_y()
                    .px(theme::rem(scale, 32.0))
                    .py(theme::rem(scale, 14.0))
                    .border_sides([1.0, 0.0, 0.0, 0.0], theme::border())
                    .fill(theme::paper())
                    .child(
                        text("Settings are stored in the local database.")
                            .font(theme::body(scale, 11.5, theme::WEIGHT_REGULAR))
                            .color(theme::faint()),
                    )
                    .child(
                        row()
                            .center_y()
                            .gap(theme::rem(scale, 12.0))
                            .child(
                                components::button(
                                    "settings-test",
                                    "Test connection",
                                    ButtonKind::Secondary,
                                    scale,
                                )
                                .on_press(
                                    |app: &mut GenesisApp, tx: &mut rune::Tx| {
                                        app.test_connection(tx)
                                    },
                                ),
                            )
                            .child(
                                components::button(
                                    "settings-sync",
                                    if syncing { "Syncing…" } else { "Sync now" },
                                    ButtonKind::Secondary,
                                    scale,
                                )
                                .opacity(if syncing { 0.5 } else { 1.0 })
                                .on_press(
                                    |app: &mut GenesisApp, tx: &mut rune::Tx| app.start_sync(tx),
                                ),
                            )
                            .child(
                                components::button(
                                    "settings-save",
                                    "Save",
                                    ButtonKind::Primary,
                                    scale,
                                )
                                .on_press(
                                    |app: &mut GenesisApp, tx: &mut rune::Tx| app.save_settings(tx),
                                ),
                            ),
                    ),
            )
            .child(components::status_bar(
                self,
                "esc back · ⌘S sync · ⌘O open a PDF",
            ));

        if settings.font_picker_open {
            page = page.child(self.font_picker_overlay(settings));
        }
        page
    }

    fn settings_header(&self) -> El {
        let scale = self.text_scale();
        row()
            .key("settings-header")
            .center_y()
            .gap(theme::rem(scale, 16.0))
            .h(theme::rem(scale, 56.0))
            .px(theme::rem(scale, 20.0))
            .border_sides([0.0, 0.0, 1.0, 0.0], theme::border())
            .fill(theme::paper())
            .child(
                components::button("settings-back", "‹ Library", ButtonKind::Ghost, scale)
                    .on_press(|app: &mut GenesisApp, tx: &mut rune::Tx| app.back_to_library(tx)),
            )
            .child(el().h(theme::rem(scale, 22.0)).w(1.0).fill(theme::border()))
            .child(
                text("Settings")
                    .font(theme::serif(scale, 21.0, theme::WEIGHT_REGULAR))
                    .color(theme::ink()),
            )
    }

    /// The font family field: a button that opens the picker.
    fn font_family_picker(&self, settings: &SettingsState) -> El {
        let scale = self.text_scale();
        row()
            .key("font-family")
            .role("button")
            .label("Font family")
            .w_full()
            .h(theme::rem(scale, 32.0))
            .px(theme::rem(scale, 10.0))
            .justify_between()
            .center_y()
            .radius(theme::rem(scale, 6.0))
            .fill(theme::surface())
            .border(1.0, theme::border())
            .hover(theme::canvas())
            .cursor(Cursor::Pointer)
            .on_press(|app: &mut GenesisApp, _: &mut rune::Tx| {
                if let Some(settings) = app.settings.as_mut() {
                    settings.font_picker_open = true;
                    settings.font_filter = TextEdit::default();
                }
            })
            .child(
                text(settings.font_family.clone())
                    .font(theme::body(scale, 12.5, theme::WEIGHT_REGULAR))
                    .color(theme::ink()),
            )
            .child(
                text("▾")
                    .font(theme::body(scale, 11.0, theme::WEIGHT_REGULAR))
                    .color(theme::faint()),
            )
    }

    fn font_size_stepper(&self, settings: &SettingsState) -> El {
        let scale = self.text_scale();
        let _ = settings;
        let size = self.font.size;
        row()
            .center_y()
            .gap(theme::rem(scale, 8.0))
            .child(
                components::stepper(
                    "font-size-decrease",
                    "−",
                    "Smaller text",
                    size > MIN_SIZE,
                    scale,
                )
                .on_press(|app: &mut GenesisApp, tx: &mut rune::Tx| {
                    app.change_font_size(-SIZE_STEP, tx)
                }),
            )
            .child(
                text(format!("{size:.0} px"))
                    .w(theme::rem(scale, 56.0))
                    .font(theme::body(scale, 12.5, theme::WEIGHT_REGULAR))
                    .color(theme::muted()),
            )
            .child(
                components::stepper(
                    "font-size-increase",
                    "+",
                    "Larger text",
                    size < MAX_SIZE,
                    scale,
                )
                .on_press(|app: &mut GenesisApp, tx: &mut rune::Tx| {
                    app.change_font_size(SIZE_STEP, tx)
                }),
            )
    }

    fn secret_field(&self, settings: &SettingsState) -> El {
        let scale = self.text_scale();
        el().w_full()
            .h(theme::rem(scale, 32.0))
            .px(theme::rem(scale, 8.0))
            .center_y()
            .radius(theme::rem(scale, 6.0))
            .fill(theme::surface())
            .border(1.0, theme::border())
            .child(
                row()
                    .w_full()
                    .center_y()
                    .gap(theme::rem(scale, 6.0))
                    .child(
                        text_input(
                            &settings.secret_key,
                            theme::body(scale, 13.0, theme::WEIGHT_REGULAR),
                        )
                        .grow(1.0)
                        .label("S3 secret key")
                        .secure()
                        .revealed(settings.secret_revealed)
                        .on_edit(secret_key_edit),
                    )
                    .child(
                        components::icon_button(
                            "reveal-secret",
                            if settings.secret_revealed {
                                "◉"
                            } else {
                                "◎"
                            },
                            "Show secret key",
                            ButtonKind::Ghost,
                            scale,
                        )
                        .on_press(
                            |app: &mut GenesisApp, tx: &mut rune::Tx| {
                                if let Some(settings) = app.settings.as_mut() {
                                    settings.secret_revealed = !settings.secret_revealed;
                                }
                                tx.request_poll();
                            },
                        ),
                    ),
            )
    }

    /// The font family chooser, drawn over the settings page.
    fn font_picker_overlay(&self, settings: &SettingsState) -> El {
        let scale = self.text_scale();
        let filter = settings.font_filter.text.trim().to_lowercase();
        let mut list = col()
            .key("font-picker-list")
            .max_h(theme::rem(scale, 320.0))
            .scroll(rune::ScrollSpec::default());
        for family in &self.font_families {
            if !filter.is_empty() && !family.to_lowercase().contains(&filter) {
                continue;
            }
            let chosen = *family == settings.font_family;
            let value = family.clone();
            list = list.child(
                row()
                    .key(format!("font-{family}"))
                    .role("button")
                    .label(family.clone())
                    .h(theme::rem(scale, 28.0))
                    .px(theme::rem(scale, 8.0))
                    .center_y()
                    .radius(theme::rem(scale, 4.0))
                    .fill(if chosen {
                        theme::accent_soft(0.16)
                    } else {
                        theme::surface()
                    })
                    .hover(theme::canvas())
                    .cursor(Cursor::Pointer)
                    .on_press(move |app: &mut GenesisApp, tx: &mut rune::Tx| {
                        if let Some(settings) = app.settings.as_mut() {
                            settings.font_family = value.clone();
                            settings.font_picker_open = false;
                        }
                        tx.request_poll();
                    })
                    .child(
                        text(family.clone())
                            .font(theme::body_in(family, scale, 12.5, theme::WEIGHT_REGULAR))
                            .color(theme::ink()),
                    ),
            );
        }
        el().key("font-picker-scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(theme::ink().alpha(0.35))
            .justify_center()
            .center_y()
            .on_press(|_app: &mut GenesisApp, _: &mut rune::Tx| {})
            .child(
                col()
                    .w(theme::rem(scale, 380.0))
                    .padding(theme::rem(scale, 16.0))
                    .gap(theme::rem(scale, 10.0))
                    .radius(theme::rem(scale, 10.0))
                    .fill(theme::surface())
                    .border(1.0, theme::border())
                    .on_press(|_app: &mut GenesisApp, _: &mut rune::Tx| {})
                    .child(
                        row()
                            .justify_between()
                            .center_y()
                            .child(
                                text("Font family")
                                    .font(theme::serif(scale, 20.0, theme::WEIGHT_REGULAR))
                                    .color(theme::ink()),
                            )
                            .child(
                                components::button(
                                    "font-picker-cancel",
                                    "Cancel",
                                    ButtonKind::Ghost,
                                    scale,
                                )
                                .on_press(
                                    |app: &mut GenesisApp, tx: &mut rune::Tx| {
                                        if let Some(settings) = app.settings.as_mut() {
                                            settings.font_picker_open = false;
                                        }
                                        tx.request_poll();
                                    },
                                ),
                            ),
                    )
                    .child(components::text_field(
                        "font-filter",
                        "Filter fonts",
                        &settings.font_filter,
                        scale,
                        font_filter_edit,
                    ))
                    .child(list),
            )
    }
}

/// A labeled field: title, description, then the control.
fn field(scale: f32, label: &'static str, description: impl Into<String>) -> El {
    col()
        .gap(theme::rem(scale, 6.0))
        .child(
            text(label)
                .font(theme::body(scale, 12.5, theme::WEIGHT_MEDIUM))
                .color(theme::ink()),
        )
        .child(
            text(description.into())
                .wrap()
                .font(theme::body(scale, 11.0, theme::WEIGHT_REGULAR))
                .color(theme::faint()),
        )
}

/// A serif section title with a short explanation underneath.
fn section_intro(scale: f32, title: &'static str, description: impl Into<String>) -> El {
    col()
        .gap(theme::rem(scale, 8.0))
        .child(
            text(title)
                .font(theme::serif(scale, 30.0, theme::WEIGHT_REGULAR))
                .color(theme::ink()),
        )
        .child(
            text(description.into())
                .wrap()
                .font(theme::body(scale, 12.5, theme::WEIGHT_REGULAR))
                .color(theme::muted()),
        )
}
