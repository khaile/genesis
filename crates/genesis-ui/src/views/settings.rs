//! Appearance and bucket connection settings.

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

use crate::{
    app::GenesisApp,
    components::{ButtonCursorExt, ClickableExt, button, h_divider, icon_button, v_divider},
    fonts::{MAX_SIZE, MIN_SIZE, SIZE_STEP},
    theme,
};

impl GenesisApp {
    pub(crate) fn render_settings(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> Div {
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
            auto_check_updates,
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
                settings.auto_check_updates,
            ),
            None => return div(),
        };
        let (llm_endpoint, llm_model, llm_api_key, llm_testing) = match self.settings.as_ref() {
            Some(settings) => (
                settings.llm_endpoint.clone(),
                settings.llm_model.clone(),
                settings.llm_api_key.clone(),
                settings.llm_testing,
            ),
            None => return div(),
        };
        let font_size = self.font.size;
        let syncing = self.sync_running;

        div()
            .key_context("Settings")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .h(px(56.))
                    .px(px(20.))
                    .border_b_1()
                    .border_color(theme::border())
                    .child(self.back_button("settings-back", cx))
                    .child(v_divider())
                    .child(
                        div()
                            .font_family(theme::SERIF)
                            .text_size(theme::rem(21.))
                            .child(t!("settings.title")),
                    ),
            )
            .child(
                div()
                    .id("settings-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_6()
                            .max_w(px(680.))
                            .mx_auto()
                            .px(px(32.))
                            .py(px(36.))
                            .child(section_intro(
                                t!("settings.appearance_title"),
                                t!("settings.appearance_body"),
                            ))
                            .child(
                                Form::new()
                                    .columns(2)
                                    .child(
                                        Field::new()
                                            .label(t!("settings.font_family").into_owned())
                                            .description(
                                                t!("settings.font_family_desc").into_owned(),
                                            )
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
                                                        .on_click(cx.listener(
                                                            |this, _: &ClickEvent, _window, cx| {
                                                                this.change_font_size(
                                                                    -SIZE_STEP, cx,
                                                                );
                                                            },
                                                        )),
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
                                                        .on_click(cx.listener(
                                                            |this, _: &ClickEvent, _window, cx| {
                                                                this.change_font_size(
                                                                    SIZE_STEP, cx,
                                                                );
                                                            },
                                                        )),
                                                    ),
                                            ),
                                    ),
                            )
                            .child(h_divider())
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
                                            .description(
                                                t!("settings.llm_endpoint_desc").into_owned(),
                                            )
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
                                            .description(
                                                t!("settings.llm_api_key_desc").into_owned(),
                                            )
                                            .child(Input::new(&llm_api_key).mask_toggle()),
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
                                        .on_click(cx.listener(
                                            |this, _: &ClickEvent, _window, cx| {
                                                this.test_llm_connection(cx);
                                            },
                                        )),
                                ),
                            )
                            .child(h_divider())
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
                                            .on_change(cx.listener(
                                                |this, checked, _window, cx| {
                                                    if let Some(settings) = this.settings.as_mut() {
                                                        settings.use_mount = *checked;
                                                    }
                                                    cx.notify();
                                                },
                                            )),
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
                                            .description(
                                                t!("settings.access_key_desc").into_owned(),
                                            )
                                            .child(Input::new(&access_key)),
                                    )
                                    .child(
                                        Field::new()
                                            .label(t!("settings.secret_key").into_owned())
                                            .description(
                                                t!("settings.secret_key_desc").into_owned(),
                                            )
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
                                            .on_change(cx.listener(
                                                |this, checked, _window, cx| {
                                                    if let Some(settings) = this.settings.as_mut() {
                                                        settings.auto_sync = *checked;
                                                    }
                                                    cx.notify();
                                                },
                                            )),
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
                                            .on_click(cx.listener(
                                                |this, _: &ClickEvent, _window, cx| {
                                                    this.test_connection(cx);
                                                },
                                            )),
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
                                            .on_click(cx.listener(
                                                |this, _: &ClickEvent, window, cx| {
                                                    this.start_sync(window, cx);
                                                },
                                            )),
                                    ),
                            )
                            .child(h_divider())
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
                                                    .child(t!("settings.auto_check_updates")),
                                            )
                                            .child(
                                                div()
                                                    .text_size(theme::rem(11.5))
                                                    .line_height(theme::rem(18.))
                                                    .text_color(theme::muted())
                                                    .child(t!("settings.auto_check_updates_desc")),
                                            ),
                                    )
                                    .child(
                                        Switch::new("auto-check-updates")
                                            .checked(auto_check_updates)
                                            .clickable()
                                            .on_change(cx.listener(
                                                |this, checked, _window, cx| {
                                                    if let Some(settings) = this.settings.as_mut() {
                                                        settings.auto_check_updates = *checked;
                                                    }
                                                    cx.notify();
                                                },
                                            )),
                                    ),
                            ),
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
                    .child(
                        div()
                            .text_size(theme::rem(11.5))
                            .text_color(theme::faint())
                            .child(t!("settings.stored_note")),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                button("settings-close")
                                    .icon(IconName::Close)
                                    .label(t!("common.close").into_owned())
                                    .on_click(cx.listener(Self::on_back_click)),
                            )
                            .child(
                                button("settings-save")
                                    .primary()
                                    .icon(IconName::Check)
                                    .label(t!("common.save").into_owned())
                                    .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                        this.save_settings(cx);
                                    })),
                            ),
                    ),
            )
            .child(self.status_bar(t!("settings.status_hint")))
    }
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
