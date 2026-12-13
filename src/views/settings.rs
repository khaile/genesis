//! Bucket connection settings.

use gpui::{ClickEvent, Context, Div, Entity, Window, div, prelude::*, px};

use crate::{
    app::GenesisApp,
    components::{Button, TextInput, eyebrow},
    theme,
};

impl GenesisApp {
    pub(crate) fn render_settings(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> Div {
        let (namespace, bucket, prefix, access_key, secret_key) = match self.settings.as_ref() {
            Some(settings) => (
                settings.namespace.clone(),
                settings.bucket.clone(),
                settings.prefix.clone(),
                settings.access_key.clone(),
                settings.secret_key.clone(),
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
                        Button::ghost("settings-back", "← Library")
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
                    .overflow_y_scroll()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_6()
                            .max_w(px(640.))
                            .mx_auto()
                            .px(px(32.))
                            .py(px(36.))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(eyebrow("HUGGING FACE BUCKET"))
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
                                div()
                                    .flex()
                                    .gap_4()
                                    .child(field(
                                        "Namespace",
                                        "Your Hugging Face user or organization.",
                                        namespace,
                                    ))
                                    .child(field(
                                        "Bucket",
                                        "The bucket name, without the namespace.",
                                        bucket,
                                    )),
                            )
                            .child(field(
                                "Folder prefix",
                                "PDFs are listed under this folder. Defaults to “pdfs”.",
                                prefix,
                            ))
                            .child(field(
                                "S3 access key",
                                "Starts with HFAK. Generated from a Hugging Face token.",
                                access_key,
                            ))
                            .child(field(
                                "S3 secret key",
                                "Shown only once when the credentials are generated.",
                                secret_key,
                            ))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .p_4()
                                    .rounded(px(8.))
                                    .bg(theme::surface())
                                    .border_1()
                                    .border_color(theme::border())
                                    .text_size(px(11.5))
                                    .line_height(px(18.))
                                    .text_color(theme::muted())
                                    .child(
                                        "Generate credentials at huggingface.co → Settings → \
                                         Access Tokens → “Generate S3 credentials”. The endpoint \
                                         is https://<namespace>.s3.hf.co.",
                                    )
                                    .child(
                                        "Environment variables HF_BUCKET, HF_S3_ACCESS_KEY and \
                                         HF_S3_SECRET_KEY override these fields.",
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
                                Button::primary("settings-save", "Save").on_click(cx.listener(
                                    |this, _: &ClickEvent, _window, cx| {
                                        this.save_settings(cx);
                                    },
                                )),
                            )
                            .child(Button::new("settings-test", "Test connection").on_click(
                                cx.listener(|this, _: &ClickEvent, _window, cx| {
                                    this.test_connection(cx);
                                }),
                            ))
                            .child(
                                Button::new(
                                    "settings-sync",
                                    if syncing { "Syncing…" } else { "Sync now" },
                                )
                                .disabled(syncing)
                                .on_click(cx.listener(
                                    |this, _: &ClickEvent, window, cx| {
                                        this.start_sync(window, cx);
                                    },
                                )),
                            ),
                    ),
            )
            .child(self.status_bar("esc back · ⌘S sync · ⌘O open a PDF"))
    }
}

fn field(label: &'static str, hint: &'static str, input: Entity<TextInput>) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .gap_2()
        .child(eyebrow(label))
        .child(input)
        .child(
            div()
                .text_size(px(11.))
                .text_color(theme::faint())
                .child(hint),
        )
}
