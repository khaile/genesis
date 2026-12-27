//! In-document search for the reader.

use genesis_pdf::pdf::SearchMatch;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{AppContext as _, Context, Focusable as _, Window};
use rust_i18n::t;

use crate::app::{FindState, GenesisApp};

impl GenesisApp {
    /// Show the find bar and focus its input.
    pub(crate) fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        if reader.find.is_none() {
            let input =
                cx.new(|cx| InputState::new(window, cx).placeholder(t!("reader.find_placeholder")));
            cx.subscribe_in(
                &input,
                window,
                |this, _input, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => this.on_find_query_changed(cx),
                    InputEvent::PressEnter { shift, .. } => {
                        this.step_match(if *shift { -1 } else { 1 }, window, cx);
                    }
                    _ => {}
                },
            )
            .detach();
            reader.find = Some(FindState {
                input: input.clone(),
                query: String::new(),
                matches: Vec::new(),
                current: None,
                search_id: 0,
                searching: false,
            });
        }
        if let Some(find) = reader.find.as_ref() {
            find.input.focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn close_find(&mut self, cx: &mut Context<Self>) {
        if let Some(reader) = self.reader.as_mut() {
            reader.find = None;
        }
        cx.notify();
    }

    fn on_find_query_changed(&mut self, cx: &mut Context<Self>) {
        let request = {
            let Some(reader) = self.reader.as_mut() else {
                return;
            };
            let Some(find) = reader.find.as_mut() else {
                return;
            };
            let query = find.input.read(cx).value().trim().to_string();
            if query == find.query {
                return;
            }
            find.query = query;
            find.matches.clear();
            find.current = None;
            // The id comes from the app-wide sequence, not from the find bar:
            // a reopened find bar starts a fresh id range, so it can never
            // mistake a chunk from the closed session for its own.
            self.find_sequence += 1;
            find.search_id = self.find_sequence;
            find.searching = !find.query.is_empty();
            if find.searching {
                Some((
                    reader.document.id.clone(),
                    reader.generation,
                    find.search_id,
                    find.query.clone(),
                ))
            } else {
                None
            }
        };
        if let Some((doc_id, generation, search_id, query)) = request {
            self.renderer
                .search(&doc_id, generation, search_id, query, 0);
        }
        cx.notify();
    }

    /// Move to the next (or previous) match, wrapping around.
    pub(crate) fn step_match(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let target = {
            let Some(reader) = self.reader.as_mut() else {
                return;
            };
            let Some(find) = reader.find.as_mut() else {
                return;
            };
            if find.matches.is_empty() {
                return;
            }
            let count = find.matches.len() as isize;
            let current = find.current.unwrap_or(0) as isize;
            let next = (current + delta).rem_euclid(count) as usize;
            find.current = Some(next);
            find.matches[next].page
        };
        self.jump_to_page(target, window, cx);
    }

    /// Apply one chunk of search results. Returns a page to jump to and, while
    /// more pages remain, the continuation request.
    pub(super) fn apply_search_result(
        &mut self,
        doc_id: String,
        generation: u64,
        search_id: u64,
        query: String,
        matches: Vec<SearchMatch>,
        next_page: Option<u32>,
    ) -> Option<u32> {
        let (request, jump) = {
            let reader = self.reader.as_mut()?;
            if reader.document.id != doc_id || reader.generation != generation {
                return None;
            }
            let find = reader.find.as_mut()?;
            if find.search_id != search_id || find.query != query {
                return None;
            }
            let first_result = find.matches.is_empty();
            find.matches.extend(matches);
            find.searching = next_page.is_some();
            let jump = first_result
                .then(|| find.matches.first().map(|m| m.page))
                .flatten();
            if jump.is_some() {
                find.current = Some(0);
            }
            let request = next_page.map(|from| {
                (
                    reader.document.id.clone(),
                    reader.generation,
                    find.search_id,
                    find.query.clone(),
                    from,
                )
            });
            (request, jump)
        };
        if let Some((doc_id, generation, search_id, query, from)) = request {
            self.renderer
                .search(&doc_id, generation, search_id, query, from);
        }
        jump
    }
}

#[cfg(test)]
mod tests;
