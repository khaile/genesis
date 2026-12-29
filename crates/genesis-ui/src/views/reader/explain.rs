//! The inline explanation card for a selected passage.

use gpui_kit::{
    ClickEvent, Context, Div, MouseButton,
    assets::IconName,
    component::{
        Icon, Sizable as _,
        alert::Alert,
        button::{Button, ButtonVariants as _},
        scroll::ScrollableElement as _,
        spinner::Spinner,
        text::{TextViewStyle, markdown},
    },
    div,
    prelude::*,
    px,
};
use rust_i18n::t;

use crate::{
    app::{ExplainState, ExplainStatus, GenesisApp, PageSize},
    components::{button, icon_button},
    theme,
};

impl GenesisApp {
    /// The inline explanation card, anchored next to the passage it explains.
    pub(super) fn explain_card(
        &self,
        explain: ExplainState,
        display: PageSize,
        cx: &mut Context<Self>,
    ) -> Div {
        const MAX_WIDTH: f32 = 440.0;
        /// Room needed before the card goes below the passage.
        const MIN_ROOM: f32 = 150.0;
        const GAP: f32 = 8.0;
        /// Room the interrupted-answer notice, error line and retry button
        /// need when the partial answer stays on screen above them.
        const NOTICE_ROOM: f32 = 120.0;
        /// Room the copy and speak buttons need under an answer.
        const ACTIONS_ROOM: f32 = 32.0;
        /// Vertical room taken by the card padding, header, quoted passage
        /// and gaps above the scrollable answer.
        const CHROME_ROOM: f32 = 116.0;
        /// Smallest and largest height the scrollable answer may take.
        const MIN_ANSWER_HEIGHT: f32 = 80.0;
        const MAX_ANSWER_HEIGHT: f32 = 256.0;

        let ExplainState {
            text,
            page: _,
            passage_offset: _,
            anchor,
            request_id,
            status,
        } = explain;

        let width = MAX_WIDTH.min((display.width - 16.0).max(160.0));
        let anchor_top = anchor.top_left_y * display.height;
        let anchor_bottom = anchor.bottom_right_y * display.height;
        let left =
            (anchor.top_left_x * display.width).clamp(8.0, (display.width - width - 8.0).max(8.0));
        let below = anchor_bottom + GAP;
        let space_below = display.height - below - GAP;
        let space_above = anchor_top - 2.0 * GAP;
        // Prefer just under the passage, but flip above it when the page ends.
        let place_below = space_below >= MIN_ROOM || space_above < MIN_ROOM;
        let available = if place_below {
            space_below
        } else {
            space_above
        };
        let has_answer = status.answer().is_some();
        // Room for the answer once the card chrome is in. An interrupted
        // answer also keeps room for its notice and retry, and an answer with
        // the copy/speak controls keeps room for their row.
        let notice_room = if matches!(&status, ExplainStatus::Incomplete { .. }) {
            NOTICE_ROOM
        } else {
            0.0
        };
        let actions_room = if has_answer { ACTIONS_ROOM } else { 0.0 };
        let answer_height = (available - CHROME_ROOM - notice_room - actions_room)
            .clamp(MIN_ANSWER_HEIGHT, MAX_ANSWER_HEIGHT);

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Icon::new(IconName::Sparkles)
                            .small()
                            .text_color(theme::accent()),
                    )
                    .child(
                        div()
                            .text_size(theme::rem(11.5))
                            .font_weight(theme::WEIGHT_MEDIUM)
                            .child(t!("reader.explain")),
                    ),
            )
            .child(
                icon_button(
                    "explain-card-close",
                    IconName::Close,
                    t!("reader.close_explanation"),
                )
                .ghost()
                .small()
                .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                    this.clear_explanation(cx);
                })),
            );

        let quote = div()
            .pl(px(8.))
            .border_l_2()
            .border_color(theme::accent_soft(0.5))
            .text_size(theme::rem(11.))
            .line_height(theme::rem(17.))
            .text_color(theme::muted())
            .line_clamp(3)
            .child(text.trim().to_string());

        let answer = match status {
            ExplainStatus::Loading => div()
                .flex()
                .items_center()
                .gap_2()
                .py(px(6.))
                .child(Spinner::new())
                .child(
                    div()
                        .text_size(theme::rem(12.))
                        .text_color(theme::muted())
                        .child(t!("reader.explaining")),
                ),
            ExplainStatus::Done(answer) => answer_view(request_id, &answer, answer_height),
            ExplainStatus::Incomplete { answer, error } => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(answer_view(request_id, &answer, answer_height))
                .child(Alert::warning(
                    "explain-interrupted",
                    interrupted_notice(&error),
                ))
                .child(
                    div()
                        .text_size(theme::rem(11.))
                        .line_height(theme::rem(16.))
                        .text_color(theme::muted())
                        .child(error),
                )
                .child(retry_button(cx)),
            ExplainStatus::Error(error) => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(Alert::error("explain-error", error))
                .child(retry_button(cx)),
        };

        let actions = has_answer.then(|| {
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap_1()
                .child(
                    icon_button(
                        "explain-card-copy",
                        IconName::Copy,
                        t!("reader.copy_answer"),
                    )
                    .ghost()
                    .small()
                    .on_click(cx.listener(
                        |this, _: &ClickEvent, _window, cx| {
                            this.copy_explanation(cx);
                        },
                    )),
                )
                .child(
                    icon_button(
                        "explain-card-speak",
                        IconName::Volume2,
                        t!("reader.speak_answer"),
                    )
                    .ghost()
                    .small()
                    .on_click(cx.listener(
                        |this, _: &ClickEvent, _window, cx| {
                            this.speak_explanation(cx);
                        },
                    )),
                )
        });

        let mut card = div().absolute().left(px(left)).w(px(width));
        card = if place_below {
            card.top(px(below))
        } else {
            card.bottom(px(display.height - anchor_top + GAP))
        };

        card.flex()
            .flex_col()
            .gap_2()
            .p(px(12.))
            .rounded(px(8.))
            .border_1()
            .border_color(theme::border())
            .bg(theme::surface())
            .shadow_lg()
            // Keep the page's own mouse handlers from changing the passage
            // under the card.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(header)
            .child(quote)
            .child(answer)
            .children(actions)
    }
}

/// The answer text, scrollable and selectable. Shared by complete and
/// interrupted answers so partial text stays visible and copyable.
fn answer_view(request_id: u64, answer: &str, height: f32) -> Div {
    div().child(
        div()
            .id(format!("explain-answer-{request_id}"))
            .max_h(px(height))
            .overflow_y_scrollbar()
            .p(px(8.))
            .child(
                markdown(answer.to_string())
                    .style(TextViewStyle::default().paragraph_gap(theme::rem(6.)))
                    .text_size(theme::rem(13.))
                    .text_color(theme::ink())
                    .selectable(true),
            ),
    )
}

/// The retry control shared by the error and interrupted-answer states.
fn retry_button(cx: &mut Context<GenesisApp>) -> Button {
    button("explain-retry")
        .icon(IconName::RefreshCw)
        .label(t!("common.try_again"))
        .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
            this.retry_explanation(cx);
        }))
}

/// Whether an error means the model stopped sending data (an idle timeout or
/// a stalled stream) rather than failing outright.
fn is_stall_error(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    [
        "stall",
        "idle",
        "timed out",
        "timeout",
        "stopped responding",
    ]
    .iter()
    .any(|needle| error.contains(*needle))
}

/// The notice shown under an interrupted answer: why the stream stopped and
/// that what is shown may be incomplete.
fn interrupted_notice(error: &str) -> String {
    if is_stall_error(error) {
        t!("reader.explain_stalled").into_owned()
    } else {
        t!("reader.explain_interrupted").into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::{interrupted_notice, is_stall_error};

    #[test]
    fn a_stalled_stream_is_named_in_the_notice() {
        crate::i18n::apply(crate::i18n::Locale::En);
        assert!(is_stall_error(
            "could not read the model's reply: the stream stalled for 90 seconds"
        ));
        assert!(is_stall_error(
            "could not read the model's reply: operation timed out"
        ));
        assert_ne!(
            interrupted_notice("the stream stalled"),
            interrupted_notice("the model's reply was cut off before the stream finished")
        );
        assert_eq!(
            interrupted_notice("the stream stalled"),
            "The model stopped responding — this answer may be incomplete."
        );
        assert_eq!(
            interrupted_notice("the model's reply was cut off before the stream finished"),
            "The response was interrupted — this answer may be incomplete."
        );
    }
}
