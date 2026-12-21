//! Appearance, model, sync, and update settings, grouped by category and
//! shown as a modal over the current page.

use rune::{Cursor, El, ScrollSpec, TextEdit, col, el, row, text, text_input};

use genesis_core::{brand, llm::ReasoningEffort};

use crate::{
    app::{GenesisApp, SettingsState, SettingsTab, StatusKind},
    appearance::ThemePreference,
    components::{self, ButtonKind},
    fonts::{MAX_SIZE, MIN_SIZE, SIZE_STEP},
    theme,
};

impl SettingsTab {
    /// Every category, in sidebar order.
    const ALL: [Self; 4] = [Self::Appearance, Self::Assistant, Self::Sync, Self::Updates];

    /// The short name shown in the sidebar.
    fn label(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::Assistant => "AI Assistant",
            Self::Sync => "Sync & Storage",
            Self::Updates => "Updates",
        }
    }

    /// The glyph shown beside the name.
    fn glyph(self) -> &'static str {
        match self {
            Self::Appearance => "◐",
            Self::Assistant => "✧",
            Self::Sync => "☁",
            Self::Updates => "↓",
        }
    }

    /// A stable element id for the sidebar row.
    fn id(self) -> &'static str {
        match self {
            Self::Appearance => "settings-tab-appearance",
            Self::Assistant => "settings-tab-assistant",
            Self::Sync => "settings-tab-sync",
            Self::Updates => "settings-tab-updates",
        }
    }
}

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

fn mount_path_edit(app: &mut GenesisApp) -> &mut TextEdit {
    &mut settings(app).mount_path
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

fn llm_endpoint_edit(app: &mut GenesisApp) -> &mut TextEdit {
    &mut settings(app).llm_endpoint
}

fn llm_model_edit(app: &mut GenesisApp) -> &mut TextEdit {
    &mut settings(app).llm_model
}

fn llm_api_key_edit(app: &mut GenesisApp) -> &mut TextEdit {
    &mut settings(app).llm_api_key
}

fn llm_temperature_edit(app: &mut GenesisApp) -> &mut TextEdit {
    &mut settings(app).llm_temperature
}

fn llm_top_p_edit(app: &mut GenesisApp) -> &mut TextEdit {
    &mut settings(app).llm_top_p
}

fn llm_top_k_edit(app: &mut GenesisApp) -> &mut TextEdit {
    &mut settings(app).llm_top_k
}

fn llm_presence_edit(app: &mut GenesisApp) -> &mut TextEdit {
    &mut settings(app).llm_presence_penalty
}

fn llm_repetition_edit(app: &mut GenesisApp) -> &mut TextEdit {
    &mut settings(app).llm_repetition_penalty
}

impl GenesisApp {
    /// The settings modal over the current page, if it is open.
    pub(crate) fn settings_modal_el(&self) -> Option<El> {
        let settings = self.settings.as_ref()?;
        let scale = self.text_scale();
        let panel_width = (self.window_width - 48.0).clamp(240.0, 920.0);
        let panel_height = (self.window_height - 48.0).clamp(240.0, 680.0);
        let syncing = self.sync_running;

        let mut nav = col()
            .key("settings-nav")
            .w(theme::rem(scale, 220.0))
            .padding(theme::rem(scale, 12.0))
            .gap(theme::rem(scale, 4.0))
            .border_sides([0.0, 1.0, 0.0, 0.0], theme::border());
        for entry in SettingsTab::ALL {
            let selected = entry == settings.tab;
            nav = nav.child(
                row()
                    .key(entry.id())
                    .role("button")
                    .label(entry.label())
                    .h(theme::rem(scale, 34.0))
                    .px(theme::rem(scale, 10.0))
                    .center_y()
                    .gap(theme::rem(scale, 8.0))
                    .radius(theme::rem(scale, 6.0))
                    .fill(if selected {
                        theme::surface()
                    } else {
                        rune::Color::TRANSPARENT
                    })
                    .hover(theme::surface())
                    .cursor(Cursor::Pointer)
                    .on_press(move |app: &mut GenesisApp, tx: &mut rune::Tx| {
                        if let Some(settings) = app.settings.as_mut() {
                            settings.tab = entry;
                        }
                        tx.request_poll();
                    })
                    .child(
                        text(entry.glyph())
                            .font(theme::body(scale, 12.0, theme::WEIGHT_REGULAR))
                            .color(theme::muted()),
                    )
                    .child(
                        text(entry.label())
                            .font(theme::body(scale, 13.0, theme::WEIGHT_REGULAR))
                            .color(if selected {
                                theme::ink()
                            } else {
                                theme::muted()
                            }),
                    ),
            );
        }

        let content = match settings.tab {
            SettingsTab::Appearance => self.appearance_settings(settings, scale),
            SettingsTab::Assistant => self.assistant_settings(settings, scale),
            SettingsTab::Sync => self.sync_settings(settings, scale, syncing),
            SettingsTab::Updates => self.update_settings(settings, scale),
        };

        let footer_note = match self.status.as_ref() {
            Some(status) => text(status.text.clone())
                .max_w(theme::rem(scale, 520.0))
                .truncate()
                .font(theme::body(scale, 11.5, theme::WEIGHT_REGULAR))
                .color(match status.kind {
                    StatusKind::Info => theme::muted(),
                    StatusKind::Success => theme::success(),
                    StatusKind::Error => theme::danger(),
                }),
            None => text("Settings are stored in the local database.")
                .font(theme::body(scale, 11.5, theme::WEIGHT_REGULAR))
                .color(theme::faint()),
        };

        let panel = col()
            .key("settings-panel")
            .w(panel_width)
            .h(panel_height)
            .radius(theme::rem(scale, 12.0))
            .border(1.0, theme::border())
            .fill(theme::paper())
            .clip_soft(theme::rem(scale, 12.0))
            .on_press(|_: &mut GenesisApp, _: &mut rune::Tx| {})
            .child(
                row()
                    .h(theme::rem(scale, 56.0))
                    .px(theme::rem(scale, 20.0))
                    .center_y()
                    .border_sides([0.0, 0.0, 1.0, 0.0], theme::border())
                    .child(
                        text("Settings")
                            .font(theme::serif(scale, 21.0, theme::WEIGHT_REGULAR))
                            .color(theme::ink()),
                    ),
            )
            .child(
                row().grow(1.0).min_h(0.0).child(nav).child(
                    col()
                        .key("settings-scroll")
                        .grow(1.0)
                        .min_h(0.0)
                        .scroll(ScrollSpec::default())
                        .child(content),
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
                    .child(footer_note)
                    .child(
                        row()
                            .center_y()
                            .gap(theme::rem(scale, 12.0))
                            .child(
                                components::button(
                                    "settings-close",
                                    "Close",
                                    ButtonKind::Secondary,
                                    scale,
                                )
                                .on_press(
                                    |app: &mut GenesisApp, tx: &mut rune::Tx| {
                                        app.close_settings(tx)
                                    },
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
            );

        let mut scrim = el()
            .key("settings-modal")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(rune::Color::BLACK.alpha(0.45))
            .justify_center()
            .center_y()
            .padding(theme::rem(scale, 24.0))
            // Inert backdrop: only Close, Save, or Esc dismiss the modal.
            .on_press(|_: &mut GenesisApp, _: &mut rune::Tx| {})
            .child(panel);
        if settings.font_picker_open {
            scrim = scrim.child(self.font_picker_overlay(settings));
        }
        Some(scrim)
    }

    fn appearance_settings(&self, settings: &SettingsState, scale: f32) -> El {
        let mut theme_buttons = row().gap(theme::rem(scale, 4.0));
        for preference in [
            ThemePreference::System,
            ThemePreference::Light,
            ThemePreference::Dark,
        ] {
            let chosen = settings.theme_preference == preference;
            let label = match preference {
                ThemePreference::System => "System",
                ThemePreference::Light => "Light",
                ThemePreference::Dark => "Dark",
            };
            let key = match preference {
                ThemePreference::System => "theme-system",
                ThemePreference::Light => "theme-light",
                ThemePreference::Dark => "theme-dark",
            };
            theme_buttons = theme_buttons.child(
                components::button(
                    key,
                    label,
                    if chosen {
                        ButtonKind::Primary
                    } else {
                        ButtonKind::Ghost
                    },
                    scale,
                )
                .on_press(move |app: &mut GenesisApp, tx: &mut rune::Tx| {
                    app.theme_preference = preference;
                    if let Some(settings) = app.settings.as_mut() {
                        settings.theme_preference = preference;
                    }
                    preference.apply();
                    // Rendered pages are toned for the theme, so redraw the
                    // reader underneath the modal.
                    if let Some(reader) = app.reader.as_mut() {
                        reader.requested_width = 0;
                    }
                    app.request_page_render(tx);
                    tx.request_poll();
                }),
            );
        }

        settings_body()
            .child(section_intro(
                scale,
                "Make it yours",
                "Choose the theme, interface font, and text size. Headings keep the display serif.",
            ))
            .child(
                form_grid(scale)
                    .child(field(
                        scale,
                        "Theme",
                        "Follow the system appearance, or keep the interface light or dark.",
                    ))
                    .child(cell(scale, theme_buttons))
                    .child(field(
                        scale,
                        "Font family",
                        "Any family installed on this machine.",
                    ))
                    .child(cell(scale, self.font_family_picker(settings)))
                    .child(field(
                        scale,
                        "Font size",
                        format!(
                            "{MIN_SIZE:.0}–{MAX_SIZE:.0} px. Scales text and controls across the app."
                        ),
                    ))
                    .child(cell(scale, self.font_size_stepper())),
            )
    }

    fn assistant_settings(&self, settings: &SettingsState, scale: f32) -> El {
        let mut reasoning = row().gap(theme::rem(scale, 4.0));
        for effort in [
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
        ] {
            let chosen = settings.llm_reasoning_effort == effort;
            let (label, key) = match effort {
                ReasoningEffort::Low => ("Low", "llm-reasoning-low"),
                ReasoningEffort::Medium => ("Medium", "llm-reasoning-medium"),
                ReasoningEffort::High => ("High", "llm-reasoning-high"),
            };
            reasoning = reasoning.child(
                components::button(
                    key,
                    label,
                    if chosen {
                        ButtonKind::Primary
                    } else {
                        ButtonKind::Ghost
                    },
                    scale,
                )
                .on_press(move |app: &mut GenesisApp, tx: &mut rune::Tx| {
                    if let Some(settings) = app.settings.as_mut() {
                        settings.llm_reasoning_effort = effort;
                    }
                    tx.request_poll();
                }),
            );
        }
        let effort_desc = match settings.llm_reasoning_effort {
            ReasoningEffort::Low => "Fastest. A brief pass before answering.",
            ReasoningEffort::Medium => "The default. Moderate reasoning, moderate wait.",
            ReasoningEffort::High => "Most analysis and drafting, at the longest wait.",
        };

        let testing = settings.llm_testing;
        let mut body = settings_body()
            .child(section_intro(
                scale,
                "Bring your own model",
                "Select a passage in the reader and ask a model to explain it. Point it at a \
                 server on this machine or any OpenAI-compatible API.",
            ))
            .child(
                form_grid(scale)
                    .child(field(
                        scale,
                        "Endpoint",
                        "Base URL of the LLM server, usually ending in /v1.",
                    ))
                    .child(
                        components::text_field(
                            "llm-endpoint",
                            "Endpoint",
                            &settings.llm_endpoint,
                            scale,
                            llm_endpoint_edit,
                        )
                        .w_full(),
                    )
                    .child(field(scale, "Model", "The model ID the server hosts."))
                    .child(cell(
                        scale,
                        components::text_field(
                            "llm-model",
                            "Model",
                            &settings.llm_model,
                            scale,
                            llm_model_edit,
                        ),
                    ))
                    .child(field(
                        scale,
                        "API key",
                        "Optional, unless the server requires one.",
                    ))
                    .child(cell(scale, self.api_key_field(settings))),
            )
            .child(toggle_box(
                scale,
                "Enable thinking",
                "Let a reasoning model think before answering. Slower, but sometimes \
                     better. Off answers directly.",
                settings.llm_enable_thinking,
                "llm-enable-thinking",
                |app: &mut GenesisApp, tx: &mut rune::Tx| {
                    if let Some(settings) = app.settings.as_mut() {
                        settings.llm_enable_thinking = !settings.llm_enable_thinking;
                    }
                    tx.request_poll();
                },
            ));
        if settings.llm_enable_thinking {
            body = body.child(
                form_grid(scale)
                    .child(field(scale, "Reasoning effort", effort_desc))
                    .child(cell(scale, reasoning)),
            );
        }
        body.child(
            form_grid(scale)
                .child(field(
                    scale,
                    "Temperature",
                    "0–2. Higher is more random. Leave empty to omit it and use the server default.",
                ))
                .child(cell(scale, components::text_field(
                    "llm-temperature",
                    "Temperature",
                    &settings.llm_temperature,
                    scale,
                    llm_temperature_edit,
                )))
                .child(field(
                    scale,
                    "Top p",
                    "0–1. Nucleus sampling share. Leave empty to omit it.",
                ))
                .child(cell(scale, components::text_field(
                    "llm-top-p",
                    "Top p",
                    &settings.llm_top_p,
                    scale,
                    llm_top_p_edit,
                )))
                .child(field(
                    scale,
                    "Top k",
                    "Whole number. Only the k most likely tokens are considered. Leave empty to omit it.",
                ))
                .child(cell(scale, components::text_field(
                    "llm-top-k",
                    "Top k",
                    &settings.llm_top_k,
                    scale,
                    llm_top_k_edit,
                )))
                .child(field(
                    scale,
                    "Presence penalty",
                    "-2–2. Penalizes tokens already used, so the answer moves on. Leave empty to omit it.",
                ))
                .child(cell(scale, components::text_field(
                    "llm-presence-penalty",
                    "Presence penalty",
                    &settings.llm_presence_penalty,
                    scale,
                    llm_presence_edit,
                )))
                .child(field(
                    scale,
                    "Repetition penalty",
                    "0–2, where 1 is neutral. Penalizes repeating a token. Leave empty to omit it.",
                ))
                .child(cell(scale, components::text_field(
                    "llm-repetition-penalty",
                    "Repetition penalty",
                    &settings.llm_repetition_penalty,
                    scale,
                    llm_repetition_edit,
                ))),
        )
        .child(
            row().justify_end().child(
                components::button(
                    "settings-test-llm",
                    if testing {
                        "Testing…"
                    } else {
                        "Test connection"
                    },
                    ButtonKind::Secondary,
                    scale,
                )
                .opacity(if testing { 0.5 } else { 1.0 })
                .on_press(|app: &mut GenesisApp, tx: &mut rune::Tx| app.test_llm_connection(tx)),
            ),
        )
    }

    fn sync_settings(&self, settings: &SettingsState, scale: f32, syncing: bool) -> El {
        let connection_fields = if settings.use_mount {
            form_grid(scale)
                .child(field(
                    scale,
                    "Mounted folder",
                    "Where the bucket is mounted. Sync reads and writes this folder directly, \
                     and documents open in place instead of being copied into the library.",
                ))
                .child(cell(
                    scale,
                    components::text_field(
                        "settings-mount-path",
                        "Mounted folder",
                        &settings.mount_path,
                        scale,
                        mount_path_edit,
                    ),
                ))
        } else {
            form_grid(scale)
                .child(field(
                    scale,
                    "Namespace",
                    "Your Hugging Face user or organization.",
                ))
                .child(cell(
                    scale,
                    components::text_field(
                        "settings-namespace",
                        "Namespace",
                        &settings.namespace,
                        scale,
                        namespace_edit,
                    ),
                ))
                .child(field(
                    scale,
                    "Bucket",
                    "The bucket name, without the namespace.",
                ))
                .child(cell(
                    scale,
                    components::text_field(
                        "settings-bucket",
                        "Bucket",
                        &settings.bucket,
                        scale,
                        bucket_edit,
                    ),
                ))
                .child(field(
                    scale,
                    "Folder prefix",
                    "PDFs are listed under this folder. Defaults to “pdfs”.",
                ))
                .child(cell(
                    scale,
                    components::text_field(
                        "settings-prefix",
                        "Folder prefix",
                        &settings.prefix,
                        scale,
                        prefix_edit,
                    ),
                ))
                .child(field(
                    scale,
                    "S3 access key",
                    "Starts with HFAK. Generated from a Hugging Face token.",
                ))
                .child(cell(
                    scale,
                    components::text_field(
                        "settings-access-key",
                        "S3 access key",
                        &settings.access_key,
                        scale,
                        access_key_edit,
                    ),
                ))
                .child(field(
                    scale,
                    "S3 secret key",
                    "Shown only once when the credentials are generated.",
                ))
                .child(cell(scale, self.secret_field(settings)))
        };

        settings_body()
            .child(section_intro(
                scale,
                "Bring your library along",
                format!(
                    "{} syncs PDFs with your Storage Bucket. Choose the S3 API, or a folder \
                     where the bucket is already mounted.",
                    brand::DISPLAY_NAME
                ),
            ))
            .child(toggle_box(
                scale,
                "Sync through a local mount",
                "Read and write the bucket through a folder mounted on this machine (hf-mount) \
                 instead of the S3 API.",
                settings.use_mount,
                "use-mount",
                |app: &mut GenesisApp, tx: &mut rune::Tx| {
                    if let Some(settings) = app.settings.as_mut() {
                        settings.use_mount = !settings.use_mount;
                    }
                    tx.request_poll();
                },
            ))
            .child(connection_fields)
            .child(toggle_box(
                scale,
                "Sync automatically",
                format!(
                    "Pull and upload changes when {} starts and every 5 minutes.",
                    brand::DISPLAY_NAME
                ),
                settings.auto_sync,
                "auto-sync",
                |app: &mut GenesisApp, tx: &mut rune::Tx| {
                    if let Some(settings) = app.settings.as_mut() {
                        settings.auto_sync = !settings.auto_sync;
                    }
                    tx.request_poll();
                },
            ))
            .child(
                el().w_full()
                    .padding(theme::rem(scale, 12.0))
                    .radius(theme::rem(scale, 6.0))
                    .border(1.0, theme::accent_soft(0.25))
                    .fill(theme::accent_soft(0.06))
                    .child(
                        text(
                            "Generate credentials at huggingface.co → Settings → Access Tokens \
                             → “Generate S3 credentials”. The endpoint is \
                             https://<namespace>.s3.hf.co. Turn on “Sync through a local mount” \
                             to use a mounted folder instead. Environment variables HF_BUCKET, \
                             HF_S3_ACCESS_KEY, HF_S3_SECRET_KEY and HF_MOUNT override these fields.",
                        )
                        .wrap()
                        .font(theme::body(scale, 11.5, theme::WEIGHT_REGULAR))
                        .color(theme::muted()),
                    ),
            )
            .child(
                row()
                    .justify_end()
                    .gap(theme::rem(scale, 12.0))
                    .child(
                        components::button(
                            "settings-test",
                            "Test connection",
                            ButtonKind::Secondary,
                            scale,
                        )
                        .on_press(|app: &mut GenesisApp, tx: &mut rune::Tx| app.test_connection(tx)),
                    )
                    .child(
                        components::button(
                            "settings-sync",
                            if syncing { "Syncing…" } else { "Sync now" },
                            ButtonKind::Secondary,
                            scale,
                        )
                        .opacity(if syncing { 0.5 } else { 1.0 })
                        .on_press(|app: &mut GenesisApp, tx: &mut rune::Tx| app.start_sync(tx)),
                    ),
            )
    }

    fn update_settings(&self, settings: &SettingsState, scale: f32) -> El {
        settings_body()
            .child(section_intro(
                scale,
                "Updates",
                "Keep the app current without leaving it.",
            ))
            .child(toggle_box(
                scale,
                "Update automatically",
                "Check for a newer release at launch and every hour, download and install it in \
                 the background, and offer a restart when it is ready.",
                settings.auto_update,
                "auto-update",
                |app: &mut GenesisApp, tx: &mut rune::Tx| {
                    if let Some(settings) = app.settings.as_mut() {
                        settings.auto_update = !settings.auto_update;
                    }
                    tx.request_poll();
                },
            ))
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

    fn font_size_stepper(&self) -> El {
        let scale = self.text_scale();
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
                    .min_w(theme::rem(scale, 56.0))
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

    fn api_key_field(&self, settings: &SettingsState) -> El {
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
                            &settings.llm_api_key,
                            theme::body(scale, 13.0, theme::WEIGHT_REGULAR),
                        )
                        .grow(1.0)
                        .label("API key")
                        .secure()
                        .revealed(settings.llm_api_key_revealed)
                        .on_edit(llm_api_key_edit),
                    )
                    .child(
                        components::icon_button(
                            "reveal-llm-key",
                            if settings.llm_api_key_revealed {
                                "◉"
                            } else {
                                "◎"
                            },
                            "Show API key",
                            ButtonKind::Ghost,
                            scale,
                        )
                        .on_press(
                            |app: &mut GenesisApp, tx: &mut rune::Tx| {
                                if let Some(settings) = app.settings.as_mut() {
                                    settings.llm_api_key_revealed = !settings.llm_api_key_revealed;
                                }
                                tx.request_poll();
                            },
                        ),
                    ),
            )
    }

    /// The font family chooser, drawn over the settings panel.
    fn font_picker_overlay(&self, settings: &SettingsState) -> El {
        let scale = self.text_scale();
        let filter = settings.font_filter.text.trim().to_lowercase();
        let mut list = col()
            .key("font-picker-list")
            .max_h(theme::rem(scale, 320.0))
            .scroll(ScrollSpec::default());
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
            .fill(theme::overlay())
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
                    .child(cell(
                        scale,
                        components::text_field(
                            "font-filter",
                            "Filter fonts",
                            &settings.font_filter,
                            scale,
                            font_filter_edit,
                        ),
                    ))
                    .child(list),
            )
    }
}

/// The scrollable content column shared by every settings category.
fn settings_body() -> El {
    col()
        .gap(24.0)
        .max_w(680.0)
        .self_center()
        .w_full()
        .px(32.0)
        .py(36.0)
}

/// A two-column form grid: fields flow left to right, each taking half.
fn form_grid(scale: f32) -> El {
    row().flex_wrap().gap(theme::rem(scale, 20.0)).items_start()
}

/// One half-width cell of a form grid.
fn cell(scale: f32, child: El) -> El {
    col().w(theme::rem(scale, 298.0)).child(child)
}

/// A labeled field: title, description, then the control.
fn field(scale: f32, label: &'static str, description: impl Into<String>) -> El {
    col()
        .w(theme::rem(scale, 298.0))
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

/// A bordered row with a title, description, and a switch on the right.
fn toggle_box(
    scale: f32,
    title: &'static str,
    description: impl Into<String>,
    on: bool,
    key: &'static str,
    toggle: fn(&mut GenesisApp, &mut rune::Tx),
) -> El {
    row()
        .w_full()
        .justify_between()
        .center_y()
        .gap(theme::rem(scale, 24.0))
        .padding(theme::rem(scale, 16.0))
        .radius(theme::rem(scale, 8.0))
        .border(1.0, theme::border())
        .fill(theme::surface())
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(theme::rem(scale, 4.0))
                .child(
                    text(title)
                        .font(theme::body(scale, 13.0, theme::WEIGHT_REGULAR))
                        .color(theme::ink()),
                )
                .child(
                    text(description.into())
                        .wrap()
                        .font(theme::body(scale, 11.5, theme::WEIGHT_REGULAR))
                        .color(theme::muted()),
                ),
        )
        .child(components::switch(key, on, title, scale).on_press(toggle))
}
