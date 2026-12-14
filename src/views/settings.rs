//! Bucket connection settings.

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
        switch::Switch,
    },
    div,
    prelude::*,
    px,
};

use crate::{app::GenesisApp, theme};

impl GenesisApp {
    pub(crate) fn render_settings(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> Div {
        let (namespace, bucket, prefix, access_key, secret_key, auto_sync) =
            match self.settings.as_ref() {
                Some(settings) => (
                    settings.namespace.clone(),
                    settings.bucket.clone(),
                    settings.prefix.clone(),
                    settings.access_key.clone(),
                    settings.secret_key.clone(),
                    settings.auto_sync,
                ),
                None => return div(),
            };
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
                            .text_size(px(21.))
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
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(
                                        div()
                                            .font_family(theme::SERIF)
                                            .text_size(px(30.))
                                            .line_height(px(32.))
                                            .child("Bring your library along"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .line_height(px(19.))
                                            .text_color(theme::muted())
                                            .child(
                                                "Genesis talks to your Storage Bucket over the S3 \
                                                 API. PDFs and reading progress stay on this \
                                                 machine; the bucket holds the files.",
                                            ),
                                    ),
                            )
                            .child(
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
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_size(px(13.))
                                                    .child("Sync automatically"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.5))
                                                    .line_height(px(18.))
                                                    .text_color(theme::muted())
                                                    .child(
                                                        "Pull and upload changes when Genesis \
                                                         starts and every 5 minutes.",
                                                    ),
                                            ),
                                    )
                                    .child(
                                        Switch::new("auto-sync")
                                            .checked(auto_sync)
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
                                 https://<namespace>.s3.hf.co. Environment variables HF_BUCKET, \
                                 HF_S3_ACCESS_KEY and HF_S3_SECRET_KEY override these fields.",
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
                            .text_size(px(11.5))
                            .text_color(theme::faint())
                            .child("Credentials are stored in the local database."),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                Button::new("settings-test")
                                    .icon(IconName::PlugZap)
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
