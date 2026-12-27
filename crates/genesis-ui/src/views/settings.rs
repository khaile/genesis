//! Appearance, model, sync, and update settings, grouped by category.

use gpui_kit::{
    ClickEvent, Context, Div, Window,
    assets::IconName,
    component::{
        Disableable as _,
        alert::Alert,
        button::ButtonVariants as _,
        form::{Field, Form},
        input::Input,
        scroll::ScrollableElement as _,
        select::Select,
        switch::Switch,
    },
    div,
    prelude::*,
    px,
};
use rust_i18n::t;

use genesis_core::brand;
use genesis_core::llm::ReasoningEffort;

use crate::{
    app::{GenesisApp, SettingsTab, StatusKind},
    appearance::ThemePreference,
    components::{ButtonCursorExt, ClickableExt, button, icon_button},
    fonts::{MAX_SIZE, MIN_SIZE, SIZE_STEP},
    theme,
};

impl SettingsTab {
    /// Every category, in sidebar order.
    const ALL: [Self; 4] = [Self::Appearance, Self::Assistant, Self::Sync, Self::Updates];

    /// The short name shown in the sidebar.
    fn label(self) -> gpui_kit::SharedString {
        match self {
            Self::Appearance => t!("settings.nav_appearance"),
            Self::Assistant => t!("settings.nav_assistant"),
            Self::Sync => t!("settings.nav_sync"),
            Self::Updates => t!("settings.nav_updates"),
        }
        .to_string()
        .into()
    }

    /// The icon shown beside the name.
    fn icon(self) -> IconName {
        match self {
            Self::Appearance => IconName::Palette,
            Self::Assistant => IconName::Sparkles,
            Self::Sync => IconName::Cloud,
            Self::Updates => IconName::Download,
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

impl GenesisApp {
    /// Settings as a modal over the current page: a dimmed backdrop with a
    /// centered panel. Saving or closing returns to the page underneath
    /// (the reader mid-document, or the library) without reopening anything.
    pub(crate) fn render_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let (
            namespace,
            bucket,
            prefix,
            mount_path,
            use_mount,
            access_key,
            secret_key,
            auto_sync,
            font_family,
            theme_preference,
            auto_update,
            font_size,
            tab,
        ) = match self.settings.as_ref() {
            Some(settings) => (
                settings.namespace.clone(),
                settings.bucket.clone(),
                settings.prefix.clone(),
                settings.mount_path.clone(),
                settings.use_mount,
                settings.access_key.clone(),
                settings.secret_key.clone(),
                settings.auto_sync,
                settings.font_family.clone(),
                settings.theme_preference,
                settings.auto_update,
                settings.font.size,
                settings.tab,
            ),
            None => return div().into_any_element(),
        };
        let (
            llm_endpoint,
            llm_model,
            llm_api_key,
            llm_testing,
            llm_enable_thinking,
            llm_reasoning_effort,
            llm_temperature,
            llm_top_p,
            llm_top_k,
            llm_presence_penalty,
            llm_repetition_penalty,
        ) = match self.settings.as_ref() {
            Some(settings) => (
                settings.llm_endpoint.clone(),
                settings.llm_model.clone(),
                settings.llm_api_key.clone(),
                settings.llm_testing,
                settings.llm_reasoning_settings.enabled,
                settings.llm_reasoning_settings.effort,
                settings.llm_advanced_settings.temperature.clone(),
                settings.llm_advanced_settings.top_p.clone(),
                settings.llm_advanced_settings.top_k.clone(),
                settings.llm_advanced_settings.presence_penalty.clone(),
                settings.llm_advanced_settings.repetition_penalty.clone(),
            ),
            None => return div().into_any_element(),
        };
        let syncing = self.sync_running;

        // One button per theme choice, the current one filled in.
        let mut theme_buttons = Vec::new();
        for preference in [
            ThemePreference::System,
            ThemePreference::Light,
            ThemePreference::Dark,
        ] {
            let chosen = theme_preference == preference;
            let choice = button(match preference {
                ThemePreference::System => "theme-system",
                ThemePreference::Light => "theme-light",
                ThemePreference::Dark => "theme-dark",
            })
            .icon(match preference {
                ThemePreference::System => IconName::SunMoon,
                ThemePreference::Light => IconName::Sun,
                ThemePreference::Dark => IconName::Moon,
            })
            .label(theme_label(preference));
            let choice = if chosen {
                choice.primary()
            } else {
                choice.ghost()
            };
            theme_buttons.push(choice.on_click(cx.listener(
                move |this, _: &ClickEvent, window, cx| {
                    this.preview_theme(preference, window, cx);
                },
            )));
        }

        // The reasoning-effort choices, the current one filled in. Only
        // shown while thinking is enabled.
        let mut reasoning_buttons = Vec::new();
        for effort in [
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
        ] {
            let chosen = llm_reasoning_effort == effort;
            let choice = button(match effort {
                ReasoningEffort::Low => "llm-reasoning-low",
                ReasoningEffort::Medium => "llm-reasoning-medium",
                ReasoningEffort::High => "llm-reasoning-high",
            })
            .label(match effort {
                ReasoningEffort::Low => t!("settings.llm_reasoning_low").into_owned(),
                ReasoningEffort::Medium => t!("settings.llm_reasoning_medium").into_owned(),
                ReasoningEffort::High => t!("settings.llm_reasoning_high").into_owned(),
            });
            let choice = if chosen {
                choice.primary()
            } else {
                choice.ghost()
            };
            reasoning_buttons.push(choice.on_click(cx.listener(
                move |this, _: &ClickEvent, _window, cx| {
                    if let Some(settings) = this.settings.as_mut() {
                        settings.llm_reasoning_settings.effort = effort;
                    }
                    cx.notify();
                },
            )));
        }
        let reasoning_effort_desc = match llm_reasoning_effort {
            ReasoningEffort::Low => t!("settings.llm_reasoning_low_desc").into_owned(),
            ReasoningEffort::Medium => t!("settings.llm_reasoning_medium_desc").into_owned(),
            ReasoningEffort::High => t!("settings.llm_reasoning_high_desc").into_owned(),
        };

        // The category sidebar on the left.
        let mut nav_items = Vec::new();
        for entry in SettingsTab::ALL {
            let selected = entry == tab;
            let row = div()
                .id(entry.id())
                .flex()
                .items_center()
                .gap_2()
                .h(px(34.))
                .px(px(10.))
                .rounded(px(6.))
                .cursor_pointer()
                .text_size(theme::rem(13.))
                .child(entry.icon())
                .child(entry.label());
            let row = if selected {
                row.bg(theme::surface()).text_color(theme::ink())
            } else {
                row.text_color(theme::muted())
                    .hover(|style| style.bg(theme::surface()).text_color(theme::ink()))
            };
            nav_items.push(
                row.on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                    if let Some(settings) = this.settings.as_mut() {
                        settings.tab = entry;
                    }
                    cx.notify();
                })),
            );
        }

        let appearance = settings_body()
            .child(section_intro(
                t!("settings.appearance_title"),
                t!("settings.appearance_body"),
            ))
            .child(
                Form::new()
                    .columns(2)
                    .child(
                        Field::new()
                            .label(t!("settings.theme").into_owned())
                            .description(t!("settings.theme_desc").into_owned())
                            .col_span(2)
                            .child(div().flex().items_center().gap_1().children(theme_buttons)),
                    )
                    .child(
                        Field::new()
                            .label(t!("settings.font_family").into_owned())
                            .description(t!("settings.font_family_desc").into_owned())
                            .child(Select::new(&font_family).w_full().clickable()),
                    )
                    .child(
                        Field::new()
                            .label(t!("settings.font_size").into_owned())
                            .description(
                                t!(
                                    "settings.font_size_desc",
                                    min = MIN_SIZE as i32,
                                    max = MAX_SIZE as i32
                                )
                                .into_owned(),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        icon_button(
                                            "font-size-decrease",
                                            IconName::Minus,
                                            t!("settings.smaller_text"),
                                        )
                                        .ghost()
                                        .disabled(font_size <= MIN_SIZE)
                                        .on_click(
                                            cx.listener(|this, _: &ClickEvent, _window, cx| {
                                                this.change_font_size(-SIZE_STEP, cx);
                                            }),
                                        ),
                                    )
                                    .child(
                                        div()
                                            .min_w(px(56.))
                                            .text_center()
                                            .text_size(theme::rem(12.5))
                                            .text_color(theme::muted())
                                            .child(format!("{font_size:.0} px")),
                                    )
                                    .child(
                                        icon_button(
                                            "font-size-increase",
                                            IconName::Plus,
                                            t!("settings.larger_text"),
                                        )
                                        .ghost()
                                        .disabled(font_size >= MAX_SIZE)
                                        .on_click(
                                            cx.listener(|this, _: &ClickEvent, _window, cx| {
                                                this.change_font_size(SIZE_STEP, cx);
                                            }),
                                        ),
                                    ),
                            ),
                    ),
            );

        let assistant = settings_body()
            .child(section_intro(
                t!("settings.llm_title"),
                t!("settings.llm_body"),
            ))
            .child(
                Form::new()
                    .columns(2)
                    .child(
                        Field::new()
                            .label(t!("settings.llm_endpoint").into_owned())
                            .description(t!("settings.llm_endpoint_desc").into_owned())
                            .col_span(2)
                            .child(Input::new(&llm_endpoint)),
                    )
                    .child(
                        Field::new()
                            .label(t!("settings.llm_model").into_owned())
                            .description(t!("settings.llm_model_desc").into_owned())
                            .child(Input::new(&llm_model)),
                    )
                    .child(
                        Field::new()
                            .label(t!("settings.llm_api_key").into_owned())
                            .description(t!("settings.llm_api_key_desc").into_owned())
                            .child(Input::new(&llm_api_key).mask_toggle()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_6()
                    .p_4()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme::border())
                    .bg(theme::surface())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(theme::rem(13.))
                                    .child(t!("settings.llm_enable_thinking")),
                            )
                            .child(
                                div()
                                    .text_size(theme::rem(11.5))
                                    .line_height(theme::rem(18.))
                                    .text_color(theme::muted())
                                    .child(t!("settings.llm_enable_thinking_desc")),
                            ),
                    )
                    .child(
                        Switch::new("llm-enable-thinking")
                            .checked(llm_enable_thinking)
                            .clickable()
                            .on_change(cx.listener(|this, checked, _window, cx| {
                                if let Some(settings) = this.settings.as_mut() {
                                    settings.llm_reasoning_settings.enabled = *checked;
                                }
                                cx.notify();
                            })),
                    ),
            )
            .when(llm_enable_thinking, |this| {
                this.child(
                    Form::new().columns(2).child(
                        Field::new()
                            .label(t!("settings.llm_reasoning_effort").into_owned())
                            .description(reasoning_effort_desc.clone())
                            .col_span(2)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .children(reasoning_buttons),
                            ),
                    ),
                )
            })
            .child(
                Form::new()
                    .columns(2)
                    .child(
                        Field::new()
                            .label(t!("settings.llm_temperature").into_owned())
                            .description(t!("settings.llm_temperature_desc").into_owned())
                            .child(Input::new(&llm_temperature)),
                    )
                    .child(
                        Field::new()
                            .label(t!("settings.llm_top_p").into_owned())
                            .description(t!("settings.llm_top_p_desc").into_owned())
                            .child(Input::new(&llm_top_p)),
                    )
                    .child(
                        Field::new()
                            .label(t!("settings.llm_top_k").into_owned())
                            .description(t!("settings.llm_top_k_desc").into_owned())
                            .child(Input::new(&llm_top_k)),
                    )
                    .child(
                        Field::new()
                            .label(t!("settings.llm_presence_penalty").into_owned())
                            .description(t!("settings.llm_presence_penalty_desc").into_owned())
                            .child(Input::new(&llm_presence_penalty)),
                    )
                    .child(
                        Field::new()
                            .label(t!("settings.llm_repetition_penalty").into_owned())
                            .description(t!("settings.llm_repetition_penalty_desc").into_owned())
                            .child(Input::new(&llm_repetition_penalty)),
                    ),
            )
            .child(
                div().flex().justify_end().child(
                    button("settings-test-llm")
                        .icon(IconName::PlugZap)
                        .cursor_if_enabled(!llm_testing)
                        .label(t!("settings.test_connection").into_owned())
                        .loading(llm_testing)
                        .disabled(llm_testing)
                        .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                            this.test_llm_connection(cx);
                        })),
                ),
            );

        let sync = settings_body()
            .child(section_intro(
                t!("settings.sync_title"),
                t!("settings.sync_body", brand = brand::DISPLAY_NAME),
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_6()
                    .p_4()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme::border())
                    .bg(theme::surface())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(theme::rem(13.))
                                    .child(t!("settings.mount_title")),
                            )
                            .child(
                                div()
                                    .text_size(theme::rem(11.5))
                                    .line_height(theme::rem(18.))
                                    .text_color(theme::muted())
                                    .child(t!("settings.mount_body")),
                            ),
                    )
                    .child(
                        Switch::new("use-mount")
                            .checked(use_mount)
                            .clickable()
                            .on_change(cx.listener(|this, checked, _window, cx| {
                                if let Some(settings) = this.settings.as_mut() {
                                    settings.use_mount = *checked;
                                }
                                cx.notify();
                            })),
                    ),
            )
            .child(if use_mount {
                Form::new().columns(2).child(
                    Field::new()
                        .label(t!("settings.mount_folder").into_owned())
                        .description(t!("settings.mount_folder_desc").into_owned())
                        .col_span(2)
                        .child(Input::new(&mount_path)),
                )
            } else {
                Form::new()
                    .columns(2)
                    .child(
                        Field::new()
                            .label(t!("settings.namespace").into_owned())
                            .description(t!("settings.namespace_desc").into_owned())
                            .child(Input::new(&namespace)),
                    )
                    .child(
                        Field::new()
                            .label(t!("settings.bucket").into_owned())
                            .description(t!("settings.bucket_desc").into_owned())
                            .child(Input::new(&bucket)),
                    )
                    .child(
                        Field::new()
                            .label(t!("settings.prefix").into_owned())
                            .description(t!("settings.prefix_desc").into_owned())
                            .col_span(2)
                            .child(Input::new(&prefix)),
                    )
                    .child(
                        Field::new()
                            .label(t!("settings.access_key").into_owned())
                            .description(t!("settings.access_key_desc").into_owned())
                            .child(Input::new(&access_key)),
                    )
                    .child(
                        Field::new()
                            .label(t!("settings.secret_key").into_owned())
                            .description(t!("settings.secret_key_desc").into_owned())
                            .child(Input::new(&secret_key).mask_toggle()),
                    )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_6()
                    .p_4()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme::border())
                    .bg(theme::surface())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(theme::rem(13.))
                                    .child(t!("settings.auto_sync_title")),
                            )
                            .child(
                                div()
                                    .text_size(theme::rem(11.5))
                                    .line_height(theme::rem(18.))
                                    .text_color(theme::muted())
                                    .child(t!(
                                        "settings.auto_sync_body",
                                        brand = brand::DISPLAY_NAME
                                    )),
                            ),
                    )
                    .child(
                        Switch::new("auto-sync")
                            .checked(auto_sync)
                            .clickable()
                            .on_change(cx.listener(|this, checked, _window, cx| {
                                if let Some(settings) = this.settings.as_mut() {
                                    settings.auto_sync = *checked;
                                }
                                cx.notify();
                            })),
                    ),
            )
            .child(Alert::info(
                "bucket-help",
                t!("settings.bucket_help").into_owned(),
            ))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_3()
                    .child(
                        button("settings-test")
                            .icon(IconName::PlugZap)
                            .label(t!("settings.test_connection").into_owned())
                            .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                this.test_connection(cx);
                            })),
                    )
                    .child(
                        button("settings-sync")
                            .icon(IconName::RefreshCw)
                            .cursor_if_enabled(!syncing)
                            .label(if syncing {
                                t!("common.syncing")
                            } else {
                                t!("settings.sync_now")
                            })
                            .loading(syncing)
                            .disabled(syncing)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.start_sync(window, cx);
                            })),
                    ),
            );

        let updates = settings_body()
            .child(section_intro(
                t!("settings.updates_title"),
                t!("settings.updates_body"),
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_6()
                    .p_4()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme::border())
                    .bg(theme::surface())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(theme::rem(13.))
                                    .child(t!("settings.auto_update")),
                            )
                            .child(
                                div()
                                    .text_size(theme::rem(11.5))
                                    .line_height(theme::rem(18.))
                                    .text_color(theme::muted())
                                    .child(t!("settings.auto_update_desc")),
                            ),
                    )
                    .child(
                        Switch::new("auto-update")
                            .checked(auto_update)
                            .clickable()
                            .on_change(cx.listener(|this, checked, _window, cx| {
                                if let Some(settings) = this.settings.as_mut() {
                                    settings.auto_update = *checked;
                                }
                                cx.notify();
                            })),
                    ),
            );

        let content = match tab {
            SettingsTab::Appearance => appearance,
            SettingsTab::Assistant => assistant,
            SettingsTab::Sync => sync,
            SettingsTab::Updates => updates,
        };

        // Size the panel from the window so its content scrolls instead of
        // overflowing on small windows.
        let viewport = window.bounds().size;
        let panel_width = (f32::from(viewport.width) - 48.).clamp(240., 920.);
        let panel_height = (f32::from(viewport.height) - 48.).clamp(240., 680.);

        // The footer shows the current status (save errors, test results) in
        // place of the stored note: behind the modal, the page's own status
        // bar is dimmed out of sight.
        let footer_note = match self.status.as_ref() {
            Some(status) => div()
                .text_size(theme::rem(11.5))
                .text_color(match status.kind {
                    StatusKind::Info => theme::muted(),
                    StatusKind::Success => theme::success().into(),
                    StatusKind::Error => theme::danger().into(),
                })
                .child(status.text.clone()),
            None => div()
                .text_size(theme::rem(11.5))
                .text_color(theme::faint())
                .child(t!("settings.stored_note")),
        };

        div()
            .key_context("Settings")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .p(px(24.))
            .bg(gpui_kit::Hsla::black().opacity(0.45))
            // Block clicks and scrolls from reaching the page underneath. The
            // backdrop itself is inert: only Esc or the Close button dismiss
            // the modal, so a stray click outside cannot drop unsaved edits.
            .occlude()
            .child(
                div()
                    .occlude()
                    .flex()
                    .flex_col()
                    .w(px(panel_width))
                    .h(px(panel_height))
                    .overflow_hidden()
                    .border_1()
                    .border_color(theme::border())
                    .bg(theme::paper())
                    .shadow_lg()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_4()
                            .h(px(56.))
                            .px(px(20.))
                            .border_b_1()
                            .border_color(theme::border())
                            .child(
                                div()
                                    .font_family(theme::SERIF)
                                    .text_size(theme::rem(21.))
                                    .child(t!("settings.title")),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_h_0()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .flex_none()
                                    .w(px(220.))
                                    .p_3()
                                    .border_r_1()
                                    .border_color(theme::border())
                                    .children(nav_items),
                            )
                            .child(
                                div()
                                    .id("settings-scroll")
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_y_scrollbar()
                                    .child(content),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px(px(32.))
                            .py(px(14.))
                            .border_t_1()
                            .border_color(theme::border())
                            .bg(theme::paper())
                            .child(footer_note)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_3()
                                    .child(
                                        button("settings-close")
                                            .icon(IconName::Close)
                                            .label(t!("common.close").into_owned())
                                            .on_click(cx.listener(
                                                |this, _: &ClickEvent, window, cx| {
                                                    this.close_settings(window, cx);
                                                },
                                            )),
                                    )
                                    .child(
                                        button("settings-save")
                                            .primary()
                                            .icon(IconName::Check)
                                            .label(t!("common.save").into_owned())
                                            .on_click(cx.listener(
                                                |this, _: &ClickEvent, window, cx| {
                                                    // A failed save already shows its
                                                    // error in the status bar.
                                                    let _ = this.save_settings(window, cx);
                                                },
                                            )),
                                    ),
                            ),
                    ),
            )
            .into_any_element()
    }
}

/// The scrollable content column shared by every settings category.
fn settings_body() -> Div {
    div()
        .flex()
        .flex_col()
        .gap_6()
        .max_w(px(680.))
        .mx_auto()
        .px(px(32.))
        .py(px(36.))
}

/// A serif section title with a short explanation underneath.
fn section_intro(
    title: impl Into<gpui_kit::SharedString>,
    description: impl Into<gpui_kit::SharedString>,
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(crate::components::serif_heading(title, 30., 32.))
        .child(
            div()
                .text_size(theme::rem(12.5))
                .line_height(theme::rem(19.))
                .text_color(theme::muted())
                .child(description.into()),
        )
}

/// Localized label for a theme choice.
fn theme_label(preference: ThemePreference) -> gpui_kit::SharedString {
    match preference {
        ThemePreference::System => t!("settings.theme_system"),
        ThemePreference::Light => t!("settings.theme_light"),
        ThemePreference::Dark => t!("settings.theme_dark"),
    }
    .to_string()
    .into()
}
