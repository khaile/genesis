//! Outline visibility and the entry that represents the current page.

use std::collections::HashSet;

use genesis_pdf::toc::TocEntry;

/// Which outline entries are visible with the given entries collapsed.
///
/// A collapsed entry hides the entries that follow it at a greater depth,
/// until one at its depth or shallower starts the next branch.
pub(super) fn visible_toc_entries(toc: &[TocEntry], collapsed: &HashSet<usize>) -> Vec<bool> {
    let mut visible = Vec::with_capacity(toc.len());
    let mut hidden_below: Option<u16> = None;
    for (index, entry) in toc.iter().enumerate() {
        if hidden_below.is_some_and(|depth| entry.depth <= depth) {
            hidden_below = None;
        }
        let hidden = hidden_below.is_some();
        visible.push(!hidden);
        if !hidden
            && collapsed.contains(&index)
            && toc
                .get(index + 1)
                .is_some_and(|next| next.depth > entry.depth)
        {
            hidden_below = Some(entry.depth);
        }
    }
    visible
}

/// The single outline entry that represents `current_page`.
///
/// Several entries can start on one page (short sections often do). The entry
/// the reader arrived through wins; otherwise the last entry that started at or
/// before the page is the section being read.
pub(super) fn active_toc_entry(
    toc: &[TocEntry],
    current_page: u32,
    selected: Option<usize>,
) -> Option<usize> {
    if let Some(index) = selected
        && toc
            .get(index)
            .is_some_and(|entry| entry.page == Some(current_page))
    {
        return Some(index);
    }
    toc.iter()
        .enumerate()
        .filter(|(_, entry)| entry.page.is_some_and(|page| page <= current_page))
        .map(|(index, _)| index)
        .next_back()
}

#[cfg(test)]
mod tests {
    use super::{active_toc_entry, visible_toc_entries};
    use genesis_pdf::toc::TocEntry;
    use std::collections::HashSet;

    fn entry(title: &str, depth: u16) -> TocEntry {
        TocEntry {
            title: title.to_string(),
            page: None,
            depth,
        }
    }

    fn page_entry(title: &str, page: u32) -> TocEntry {
        TocEntry {
            title: title.to_string(),
            page: Some(page),
            depth: 1,
        }
    }

    #[test]
    fn one_entry_is_active_per_page() {
        let toc = vec![
            page_entry("One", 0),
            page_entry("Two", 2),
            page_entry("Three", 2),
            page_entry("Four", 4),
        ];
        assert_eq!(active_toc_entry(&toc, 0, None), Some(0));
        assert_eq!(active_toc_entry(&toc, 1, None), Some(0));
        // Entries sharing a page collapse to the last one that started there.
        assert_eq!(active_toc_entry(&toc, 2, None), Some(2));
        assert_eq!(active_toc_entry(&toc, 3, None), Some(2));
    }

    #[test]
    fn the_entry_clicked_wins_over_its_page_neighbours() {
        let toc = vec![
            page_entry("Two", 2),
            page_entry("Three", 2),
            page_entry("Four", 4),
        ];
        assert_eq!(active_toc_entry(&toc, 2, Some(0)), Some(0));
        assert_eq!(active_toc_entry(&toc, 2, Some(1)), Some(1));
        // A stale selection from another page is ignored.
        assert_eq!(active_toc_entry(&toc, 4, Some(0)), Some(2));
    }

    #[test]
    fn collapsing_an_entry_hides_its_descendants() {
        let toc = vec![
            entry("One", 0),
            entry("One A", 1),
            entry("One A i", 2),
            entry("One B", 1),
            entry("Two", 0),
        ];
        let mut collapsed = HashSet::new();
        assert_eq!(visible_toc_entries(&toc, &collapsed), vec![true; 5]);

        collapsed.insert(0);
        assert_eq!(
            visible_toc_entries(&toc, &collapsed),
            vec![true, false, false, false, true]
        );

        collapsed.insert(3);
        collapsed.remove(&0);
        assert_eq!(
            visible_toc_entries(&toc, &collapsed),
            vec![true, true, true, true, true]
        );
    }

    #[test]
    fn collapsing_a_leaf_changes_nothing() {
        let toc = vec![entry("One", 0), entry("Two", 0)];
        let collapsed = HashSet::from([0]);
        assert_eq!(visible_toc_entries(&toc, &collapsed), vec![true, true]);
    }
}
