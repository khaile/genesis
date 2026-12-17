//! Appearance and bucket connection settings.

use gpui_kit::{
    ClickEvent, Context, Div, Window,
    assets::IconName,
    component::{
        Disableable as _,
        alert::Alert,
        button::{Button, ButtonVariants as _},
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

use genesis_core::brand;

use crate::{
    app::GenesisApp,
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
                    .child(
                        Button::new("settings-back")
                            .ghost()
                            .icon(IconName::ArrowLeft)
                            .label("Library")
                            .on_click(cx.listener(Self::on_back_click)),
                    )
                    .child(div().h(px(22.)).w(px(1.)).bg(theme::border()))
                    .child(
                        div()
                            .font_family(theme::SERIF)
                            .text_size(theme::rem(21.))
                            .child("Settings"),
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
                                "Make it yours",
                                "Choose the interface font and text size. Headings keep the \
                                 display serif.",
                            ))
                            .child(
                                Form::new()
                                    .columns(2)
                                    .child(
                                        Field::new()
                                            .label("Font family")
                                            .description(
                                                "Any family installed on this machine.",
                                            )
                                            .child(Select::new(&font_family).w_full()),
                                    )
                                    .child(
                                        Field::new()
                                            .label("Font size")
                                            .description(format!(
                                                "{MIN_SIZE:.0}–{MAX_SIZE:.0} px. Scales text and \
                                                 controls across the app."
                                            ))
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap_2()
                                                    .child(
                                                        Button::new("font-size-decrease")
                                                            .ghost()
                                                            .icon(IconName::Minus)
                                                            .tooltip("Smaller text")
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
                                                        Button::new("font-size-increase")
                                                            .ghost()
                                                            .icon(IconName::Plus)
                                                            .tooltip("Larger text")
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
                            .child(div().h(px(1.)).w_full().bg(theme::border()))
                            .child(section_intro(
                                "Bring your library along",
                                format!(
                                    "{} syncs PDFs with your Storage Bucket. Choose the S3 \
                                     API, or a folder where the bucket is already mounted.",
                                    brand::DISPLAY_NAME
                                ),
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
                                                    .child("Sync through a local mount"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(theme::rem(11.5))
                                                    .line_height(theme::rem(18.))
                                                    .text_color(theme::muted())
                                                    .child(
                                                        "Read and write the bucket through a \
                                                         folder mounted on this machine \
                                                         (hf-mount) instead of the S3 API.",
                                                    ),
                                            ),
                                    )
                                    .child(
                                        Switch::new("use-mount")
                                            .checked(use_mount)
                                            .cursor_pointer()
                                            .on_change(cx.listener(
                                                |this, checked, _window, cx| {
                                                    if let Some(settings) =
                                                        this.settings.as_mut()
                                                    {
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
                                        .label("Mounted folder")
                                        .description(
                                            "Where the bucket is mounted. Sync reads \
                                             and writes this folder directly, and documents \
                                             open in place instead of being copied into the \
                                             library.",
                                        )
                                        .col_span(2)
                                        .child(Input::new(&mount_path)),
                                )
                            } else {
                                Form::new()
                                    .columns(2)
                                    .child(
                                        Field::new()
                                            .label("Namespace")
                                            .description("Your Hugging Face user or organization.")
                                            .child(Input::new(&namespace)),
                                    )
                                    .child(
                                        Field::new()
                                            .label("Bucket")
                                            .description("The bucket name, without the namespace.")
                                            .child(Input::new(&bucket)),
                                    )
                                    .child(
                                        Field::new()
                                            .label("Folder prefix")
                                            .description(
                                                "PDFs are listed under this folder. Defaults to “pdfs”.",
                                            )
                                            .col_span(2)
                                            .child(Input::new(&prefix)),
                                    )
                                    .child(
                                        Field::new()
                                            .label("S3 access key")
                                            .description(
                                                "Starts with HFAK. Generated from a Hugging Face token.",
                                            )
                                            .child(Input::new(&access_key)),
                                    )
                                    .child(
                                        Field::new()
                                            .label("S3 secret key")
                                            .description(
                                                "Shown only once when the credentials are generated.",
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
                                                    .child("Sync automatically"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(theme::rem(11.5))
                                                    .line_height(theme::rem(18.))
                                                    .text_color(theme::muted())
                                                    .child(format!(
                                                        "Pull and upload changes when {} \
                                                         starts and every 5 minutes.",
                                                        brand::DISPLAY_NAME
                                                    )),
                                            ),
                                    )
                                    .child(
                                        Switch::new("auto-sync")
                                            .checked(auto_sync)
                                            .cursor_pointer()
                                            .on_change(cx.listener(
                                                |this, checked, _window, cx| {
                                                    if let Some(settings) =
                                                        this.settings.as_mut()
                                                    {
                                                        settings.auto_sync = *checked;
                                                    }
                                                    cx.notify();
                                                },
                                            )),
                                    ),
                            )
                            .child(Alert::info(
                                "bucket-help",
                                "Generate credentials at huggingface.co → Settings → Access \
                                 Tokens → “Generate S3 credentials”. The endpoint is \
                                 https://<namespace>.s3.hf.co. Turn on “Sync through a local mount” to use a \
                                 mounted folder instead. Environment variables HF_BUCKET, \
                                 HF_S3_ACCESS_KEY, HF_S3_SECRET_KEY and HF_MOUNT override these \
                                 fields.",
                            )),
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
                            .child("Settings are stored in the local database."),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                Button::new("settings-test")
                                    .icon(IconName::PlugZap)
                                    .cursor_pointer()
                                    .label("Test connection")
                                    .on_click(cx.listener(
                                        |this, _: &ClickEvent, _window, cx| {
                                            this.test_connection(cx);
                                        },
                                    )),
                            )
                            .child(
                                Button::new("settings-sync")
                                    .icon(IconName::RefreshCw)
                                    .cursor_pointer()
                                    .label(if syncing { "Syncing…" } else { "Sync now" })
                                    .loading(syncing)
                                    .disabled(syncing)
                                    .on_click(cx.listener(
                                        |this, _: &ClickEvent, window, cx| {
                                            this.start_sync(window, cx);
                                        },
                                    )),
                            )
                            .child(
                                Button::new("settings-save")
                                    .primary()
                                    .icon(IconName::Check)
                                    .cursor_pointer()
                                    .label("Save")
                                    .on_click(cx.listener(
                                        |this, _: &ClickEvent, _window, cx| {
                                            this.save_settings(cx);
                                        },
                                    )),
                            ),
                    ),
            )
            .child(self.status_bar("esc back · ⌘S sync · ⌘O open a PDF"))
    }
}

/// A serif section title with a short explanation underneath.
fn section_intro(title: &'static str, description: impl Into<gpui_kit::SharedString>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .font_family(theme::SERIF)
                .text_size(theme::rem(30.))
                .line_height(theme::rem(32.))
                .child(title),
        )
        .child(
            div()
                .text_size(theme::rem(12.5))
                .line_height(theme::rem(19.))
                .text_color(theme::muted())
                .child(description.into()),
        )
}
