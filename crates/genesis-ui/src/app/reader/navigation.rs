//! Page navigation, zoom, and scroll-triggered page turns.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::{Context, ScrollDelta, ScrollEvent, ScrollHandle, Window, point, px};

use super::{MAX_ZOOM, MIN_ZOOM};
use crate::app::GenesisApp;

/// How far one Up/Down key press scrolls the page content, in logical pixels.
const KEY_SCROLL_STEP: f32 = 100.0;

impl GenesisApp {
    /// Scroll the page content one key step in `direction` (+1 up, -1 down),
    /// clamped to the page's scroll range. At the edge of the page, the key
    /// press turns to the neighbouring page instead.
    pub(crate) fn scroll_page(
        &mut self,
        direction: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let at_edge = {
            let Some(reader) = self.reader.as_mut() else {
                return;
            };

            let handle = &reader.scroll_handle;
            let offset = handle.offset();
            let max_y = f32::from(handle.max_offset().y);
            let next_y = (f32::from(offset.y) + direction * KEY_SCROLL_STEP).clamp(-max_y, 0.0);
            if (next_y - f32::from(offset.y)).abs() < f32::EPSILON {
                true
            } else {
                handle.set_offset(point(offset.x, px(next_y)));
                false
            }
        };

        if at_edge {
            // Up heads for the previous page, down for the next.
            self.change_page(if direction > 0.0 { -1 } else { 1 }, window, cx);
        } else {
            self.request_visible_tiles(window);
            cx.notify();
        }
    }

    /// Move to `page` (clamped to the document) and reset per-page state,
    /// unless it is the page already shown. `scroll_to_bottom` decides where
    /// the new page starts.
    fn set_page(&mut self, page: u32, scroll_to_bottom: bool) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };

        reader.active_toc = None;
        let next = page.min(reader.page_count.saturating_sub(1));
        if next == reader.page {
            return;
        }
        reader.page = next;
        reader.page_aspect = reader
            .aspects
            .get(next as usize)
            .copied()
            .unwrap_or(reader.page_aspect);

        reader.text = Arc::new(Vec::new());
        reader.links = Arc::new(Vec::new());
        reader.selection = None;
        reader.requested_width = 0;
        reader.loading = true;
        reader.scroll_handle = ScrollHandle::new();
        reader.scroll_to_bottom_pending = scroll_to_bottom;
    }

    /// Render the neighbouring pages while the reader is idle, so turning a
    /// page usually costs only a channel round-trip.
    pub(crate) fn change_page(&mut self, delta: i64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(next) = self.reader.as_ref().map(|reader| {
            let max = reader.page_count.saturating_sub(1);
            (reader.page as i64 + delta).clamp(0, max as i64) as u32
        }) else {
            return;
        };
        self.set_page(next, delta < 0);
        self.persist_progress();
        self.request_page_render(window, cx);
        cx.notify();
    }

    pub(crate) fn jump_to_page(&mut self, page: u32, window: &mut Window, cx: &mut Context<Self>) {
        if self.reader.is_none() {
            return;
        }
        self.set_page(page, false);
        self.persist_progress();
        self.request_page_render(window, cx);
        cx.notify();
    }

    /// Jump to the page of a contents entry and keep that entry highlighted,
    /// even when other entries start on the same page.
    pub(crate) fn jump_to_toc_entry(
        &mut self,
        index: usize,
        page: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.jump_to_page(page, window, cx);
        if let Some(reader) = self.reader.as_mut() {
            reader.active_toc = Some(index);
        }
        cx.notify();
    }

    pub(crate) fn change_zoom(&mut self, factor: f32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        let next = (reader.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        if (next - reader.zoom).abs() < f32::EPSILON {
            return;
        }
        reader.zoom = next;
        reader.requested_width = 0;
        reader.loading = true;
        self.persist_progress();
        self.request_page_render(window, cx);
        cx.notify();
    }

    /// Fit the page to the available width. `zoom` is a multiplier of that
    /// width, so one is exactly fit-to-width.
    pub(crate) fn reset_zoom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        reader.zoom = 1.0;
        reader.requested_width = 0;
        reader.loading = true;
        self.persist_progress();
        self.request_page_render(window, cx);
        cx.notify();
    }

    /// Turn pages when a scroll gesture reaches the edge of the current page.
    pub(crate) fn handle_scroll(
        &mut self,
        event: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let turn = {
            let Some(reader) = self.reader.as_mut() else {
                return;
            };
            let now = Instant::now();
            let since_event = reader
                .last_scroll_event
                .replace(now)
                .map(|event| now.duration_since(event));
            let since_turn = reader.last_scroll_turn.map(|last| now.duration_since(last));
            let (delta_y, discrete) = match event.delta {
                ScrollDelta::Pixels(point) => (f32::from(point.y), false),
                ScrollDelta::Lines(point) => (point.y * 40.0, true),
                // A wheel detent measured in viewport heights, not trackpad pixels.
                ScrollDelta::Pages(point) => {
                    let height = f32::from(reader.scroll_handle.bounds().size.height);
                    (point.y * height.max(1.0), true)
                }
            };
            let turn = decide_scroll_turn(ScrollTurnInput {
                delta_y,
                offset: f32::from(reader.scroll_handle.offset().y),
                max: f32::from(reader.scroll_handle.max_offset().y),
                since_event,
                since_turn,
                last_direction: reader.last_turn_direction,
                discrete,
            });
            if let Some(direction) = turn {
                reader.last_scroll_turn = Some(now);
                reader.last_turn_direction = direction;
            }
            tracing::trace!(delta_y, ?turn, "scroll");
            turn
        };
        if let Some(delta) = turn {
            self.change_page(delta, window, cx);
        }
        self.request_visible_tiles(window);
    }
}

/// One scroll event, reduced to what decides a page turn.
#[derive(Clone, Copy, Debug)]
struct ScrollTurnInput {
    /// Vertical delta in pixels; negative scrolls down the page.
    delta_y: f32,
    /// Current scroll offset (negative once scrolled down).
    offset: f32,
    /// Largest offset the page allows.
    max: f32,
    /// Time since the previous scroll event.
    since_event: Option<Duration>,
    /// Time since the last page turn.
    since_turn: Option<Duration>,
    /// Direction of the last page turn: 1 forward, -1 backward, 0 none.
    last_direction: i64,
    /// A wheel notch (line delta) rather than a continuous scroll.
    discrete: bool,
}

/// How long a wheel notch is debounced for, in case one notch arrives as
/// several events.
const WHEEL_DEBOUNCE: Duration = Duration::from_millis(50);
/// A continuous scroll must pause this long after a turn before a short page
/// turns again.
const TURN_PAUSE: Duration = Duration::from_millis(120);
/// A continuous scroll ignores turns for this long after one.
const TURN_COOLDOWN: Duration = Duration::from_millis(80);
/// Scroll room a page needs before traversing it re-arms the next turn.
const REARM_SCROLL_ROOM: f32 = 96.0;
/// How far from the edge the view sits before traversing the page re-arms the
/// next turn, in pixels.
const REARM_EDGE_DISTANCE: f32 = 48.0;
/// A page turn's direction through the document.
const FORWARD: i64 = 1;
const BACKWARD: i64 = -1;

/// Decide whether this scroll event turns a page, and which way.
///
/// A turn is followed by the edge of the new page, so one gesture must not
/// flip several pages: after the first turn, a continuous scroll (trackpad
/// momentum) waits until the new page is traversed or the gesture pauses. A
/// wheel notch is a separate impulse, so it turns again right away.
fn decide_scroll_turn(input: ScrollTurnInput) -> Option<i64> {
    if input.delta_y == 0.0 {
        return None;
    }
    // Judge the edge the scroll is heading for, so the page turns on the
    // event that reaches it rather than one event later.
    let projected = (input.offset + input.delta_y).clamp(-input.max, 0.0);
    let wants = if input.delta_y < 0.0 && projected <= -input.max + 1.0 {
        FORWARD
    } else if input.delta_y > 0.0 && projected >= -1.0 {
        BACKWARD
    } else {
        return None;
    };
    let continuing = wants == input.last_direction;
    if input.discrete {
        return (!continuing || input.since_turn.is_none_or(|since| since >= WHEEL_DEBOUNCE))
            .then_some(wants);
    }

    let paused = input.since_event.is_none_or(|since| since >= TURN_PAUSE);
    let left_edge = !continuing
        || paused
        || match wants {
            // Only a page with real room to scroll can re-arm by being
            // traversed; a short page needs the gesture to pause.
            FORWARD => input.max > REARM_SCROLL_ROOM && input.offset < -REARM_EDGE_DISTANCE,
            BACKWARD => {
                input.max > REARM_SCROLL_ROOM && input.offset > -input.max + REARM_EDGE_DISTANCE
            }
            _ => true,
        };

    let cooling_down = continuing && input.since_turn.is_some_and(|since| since < TURN_COOLDOWN);
    (left_edge && !cooling_down).then_some(wants)
}

#[cfg(test)]
mod tests {
    use super::{ScrollTurnInput, decide_scroll_turn};
    use std::time::Duration;

    fn turn_input() -> ScrollTurnInput {
        ScrollTurnInput {
            delta_y: -40.0,
            offset: 0.0,
            max: 0.0,
            since_event: None,
            since_turn: None,
            last_direction: 0,
            discrete: false,
        }
    }

    #[test]
    fn a_scroll_inside_the_page_does_not_turn() {
        let input = ScrollTurnInput {
            offset: -100.0,
            max: 400.0,
            ..turn_input()
        };
        assert_eq!(decide_scroll_turn(input), None);
    }

    #[test]
    fn a_wheel_notch_turns_one_page_at_a_time() {
        let mut input = ScrollTurnInput {
            discrete: true,
            ..turn_input()
        };
        assert_eq!(decide_scroll_turn(input), Some(1));
        // One notch split into several events is debounced.
        input.last_direction = 1;
        input.since_turn = Some(Duration::from_millis(10));
        assert_eq!(decide_scroll_turn(input), None);
        // The next notch turns again.
        input.since_turn = Some(Duration::from_millis(60));
        assert_eq!(decide_scroll_turn(input), Some(1));
    }

    #[test]
    fn trackpad_momentum_cannot_skip_pages() {
        let mut input = turn_input();
        assert_eq!(decide_scroll_turn(input), Some(1));
        // Continuous momentum at the top of the next page stays latched.
        input.last_direction = 1;
        input.since_event = Some(Duration::from_millis(16));
        input.since_turn = Some(Duration::from_millis(16));
        assert_eq!(decide_scroll_turn(input), None);
        // Once the gesture pauses, the next page can turn again.
        input.since_event = Some(Duration::from_millis(150));
        input.since_turn = Some(Duration::from_millis(150));
        assert_eq!(decide_scroll_turn(input), Some(1));
    }

    #[test]
    fn reaching_the_bottom_of_a_long_page_re_arms_the_turn() {
        let mut input = ScrollTurnInput {
            offset: -400.0,
            max: 400.0,
            ..turn_input()
        };
        assert_eq!(decide_scroll_turn(input), Some(1));
        // Right after the turn the cooldown still holds.
        input.last_direction = 1;
        input.since_event = Some(Duration::from_millis(16));
        input.since_turn = Some(Duration::from_millis(16));
        assert_eq!(decide_scroll_turn(input), None);
        // Traversing the new page re-arms without waiting for a pause.
        input.since_turn = Some(Duration::from_millis(500));
        assert_eq!(decide_scroll_turn(input), Some(1));
    }

    #[test]
    fn scrolling_up_at_the_top_turns_back() {
        let input = ScrollTurnInput {
            delta_y: 40.0,
            max: 400.0,
            ..turn_input()
        };
        assert_eq!(decide_scroll_turn(input), Some(-1));
    }
}
