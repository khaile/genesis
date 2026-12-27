//! Reading the table of contents (document outline) out of a PDF.

use std::collections::{HashMap, HashSet};

use hayro::hayro_syntax::{
    Pdf,
    object::{Array, Dict, MaybeRef, Number, Object, ObjectIdentifier, String as PdfString},
    xref::XRef,
};

pub use genesis_types::TocEntry;

const MAX_DEPTH: u16 = 8;
const MAX_ENTRIES: usize = 5000;
/// Most name, string and `/D` hops destination resolution follows before
/// treating the destination as unresolvable (CR-D-33).
const MAX_DESTINATION_HOPS: usize = 32;

/// Extract the outline from a parsed PDF. Returns an empty list when the
/// document has no outline.
#[must_use]
pub fn extract_toc(pdf: &Pdf) -> Vec<TocEntry> {
    let mut entries = Vec::new();
    let page_index = page_index(pdf);
    let page_count = pdf.pages().len();
    let xref = pdf.xref();
    let Some(catalog) = xref.get::<Dict>(xref.root_id()) else {
        return entries;
    };
    let Some(outlines) = catalog.get::<Dict>("Outlines") else {
        return entries;
    };
    let Some(first) = outlines.get::<Dict>("First") else {
        return entries;
    };

    let mut seen = HashSet::new();
    walk(
        first,
        xref,
        &page_index,
        page_count,
        0,
        &mut entries,
        &mut seen,
    );
    entries
}

/// Map each page's object identifier to its zero-based position.
pub(crate) fn page_index(pdf: &Pdf) -> HashMap<ObjectIdentifier, u32> {
    let mut index = HashMap::new();
    for (position, page) in pdf.pages().iter().enumerate() {
        if let Some(id) = page.raw().obj_id() {
            index.insert(id, position as u32);
        }
    }
    index
}

fn walk(
    first: Dict<'_>,
    xref: &XRef,
    page_index: &HashMap<ObjectIdentifier, u32>,
    page_count: usize,
    depth: u16,
    entries: &mut Vec<TocEntry>,
    seen: &mut HashSet<ObjectIdentifier>,
) {
    if depth > MAX_DEPTH || entries.len() >= MAX_ENTRIES {
        return;
    }
    let mut current = Some(first);
    while let Some(item) = current {
        if entries.len() >= MAX_ENTRIES {
            return;
        }
        if let Some(id) = item.obj_id()
            && !seen.insert(id)
        {
            // A loop in the outline tree; stop this branch.
            return;
        }

        let title = item
            .get::<PdfString>("Title")
            .map(|title| decode_pdf_string(title.as_bytes()))
            .unwrap_or_default();
        let destination = item.get::<Object>("Dest").or_else(|| {
            let action = item.get::<Dict>("A")?;
            let kind = action.get::<hayro::hayro_syntax::object::Name>("S")?;
            if kind.as_str() != "GoTo" {
                return None;
            }
            action.get::<Object>("D")
        });
        let page = destination
            .and_then(|destination| resolve_destination(destination, xref, page_index, page_count));

        let title = title.trim().to_string();
        if !title.is_empty() {
            entries.push(TocEntry { title, page, depth });
        }

        if let Some(child) = item.get::<Dict>("First") {
            walk(
                child,
                xref,
                page_index,
                page_count,
                depth + 1,
                entries,
                seen,
            );
        }
        current = item.get::<Dict>("Next");
    }
}

/// Resolve a PDF destination (an array, a name, or a string naming one) to a
/// zero-based page index.
///
/// Resolution walks names, strings, dictionaries and `/D` entries iteratively
/// while remembering every name and indirect dictionary it has already
/// followed. A destination can point back at itself, directly or through a
/// chain of those forms, so a cycle or a chain longer than
/// [`MAX_DESTINATION_HOPS`] is treated as unresolvable instead of recursing
/// until the stack overflows (CR-D-33).
pub(crate) fn resolve_destination(
    destination: Object<'_>,
    xref: &XRef,
    page_index: &HashMap<ObjectIdentifier, u32>,
    page_count: usize,
) -> Option<u32> {
    let mut destination = destination;
    let mut names = HashSet::new();
    let mut dicts = HashSet::new();
    let mut hops = 0;
    loop {
        destination = match destination {
            Object::Array(destination) => {
                let first = destination.flex_iter().next::<Object>()?;
                return match first {
                    Object::Dict(page) => page.obj_id().and_then(|id| page_index.get(&id).copied()),
                    Object::Number(number) => resolve_page_number(number, page_count),
                    _ => None,
                };
            }
            Object::Name(name) => {
                let name = name.as_str().to_owned();
                hops += 1;
                if hops > MAX_DESTINATION_HOPS || !names.insert(name.clone()) {
                    return None;
                }
                named_destination(&name, xref)?
            }
            Object::String(name) => {
                let name = decode_pdf_string(name.as_bytes());
                hops += 1;
                if hops > MAX_DESTINATION_HOPS || !names.insert(name.clone()) {
                    return None;
                }
                named_destination(&name, xref)?
            }
            Object::Dict(destination) => {
                hops += 1;
                if hops > MAX_DESTINATION_HOPS {
                    return None;
                }
                if let Some(id) = destination.obj_id()
                    && !dicts.insert(id)
                {
                    return None;
                }
                destination.get::<Object>("D")?
            }
            _ => return None,
        };
    }
}

/// Turn the numeric first element of a destination array into a zero-based
/// page index within the document.
///
/// A PDF destination holds a zero-based page integer, but the syntax layer
/// also yields reals (`[1.5 /Fit]`) and wide integers (`[4294967296 /Fit]`).
/// `Number::as_i64` truncates fractional reals and saturates out-of-range
/// ones, and a raw `as u32` cast wraps values past `u32::MAX` onto another
/// page. Reject every value that is not an exact, non-negative integer below
/// `page_count` instead of letting any of those conversions pick a page.
fn resolve_page_number(number: Number, page_count: usize) -> Option<u32> {
    let value = number.as_f64();
    if !value.is_finite() || value.fract() != 0.0 {
        return None;
    }
    let index = u32::try_from(number.as_i64()).ok()?;
    let position = usize::try_from(index).ok()?;
    (position < page_count).then_some(index)
}

/// Look up a named destination in the catalog's `/Dests` dictionary or in the
/// `/Names /Dests` name tree.
fn named_destination<'a>(name: &str, xref: &'a XRef) -> Option<Object<'a>> {
    let catalog = xref.get::<Dict>(xref.root_id())?;
    if let Some(destinations) = catalog.get::<Dict>("Dests")
        && let Some(destination) = destinations.get::<Object>(name)
    {
        return Some(destination);
    }
    let names = catalog.get::<Dict>("Names")?;
    let destinations = names.get::<Dict>("Dests")?;
    find_in_name_tree(&destinations, name, xref)
}

/// Look up `target` in a `/Names` name tree, starting at `root`.
///
/// The tree is searched with an explicit stack rather than by recursing: a
/// document can chain one node per `/Kids` entry arbitrarily deep, and one
/// recursive call per node exhausts the stack of the thread opening it
/// (CR-D-34). Each kid is resolved from the cross-reference table on its own
/// instead of through the node that lists it, because hayro's resolution
/// context carries every ancestor object and resolving a kid through its
/// parent would copy the whole chain at every step. A node already visited is
/// skipped, so a tree whose `/Kids` link back on itself terminates.
fn find_in_name_tree<'a>(root: &Dict<'a>, target: &str, xref: &'a XRef) -> Option<Object<'a>> {
    let mut stack = vec![root.clone()];
    let mut visited = HashSet::new();
    while let Some(node) = stack.pop() {
        if let Some(id) = node.obj_id()
            && !visited.insert(id)
        {
            continue;
        }
        if let Some(names) = node.get::<Array>("Names") {
            let mut iter = names.flex_iter();
            while let Some(key) = iter.next::<PdfString>() {
                let key = decode_pdf_string(key.as_bytes());
                let value = iter.next::<Object>();
                if key == target {
                    return value;
                }
            }
        }
        let Some(kids) = node.get::<Array>("Kids") else {
            continue;
        };
        let mut children: Vec<Dict<'a>> = Vec::new();
        for kid in kids.raw_iter() {
            match kid {
                MaybeRef::Ref(reference) => {
                    if let Some(kid) = xref.get::<Dict>(ObjectIdentifier::from(reference)) {
                        children.push(kid);
                    }
                }
                MaybeRef::NotRef(Object::Dict(kid)) => children.push(kid),
                MaybeRef::NotRef(_) => {}
            }
        }
        // Depth-first, left to right, as the old recursive walk was.
        children.reverse();
        stack.extend(children);
    }
    None
}

/// PDF strings are either UTF-16BE (with a BOM) or PDFDocEncoding, which is
/// close enough to Latin-1 for titles.
pub(crate) fn decode_pdf_string(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xfe, 0xff]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_be_bytes(*pair))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    bytes.iter().map(|&byte| char::from(byte)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Assemble a PDF with a correct cross-reference table from raw objects.
    fn build_pdf(objects: &[String]) -> Vec<u8> {
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::with_capacity(objects.len());
        for (index, object) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", index + 1, object).as_bytes());
        }
        let xref_offset = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        out
    }

    /// A two-page PDF whose outline has one top-level entry pointing at page 1.
    fn pdf_with_outline() -> Vec<u8> {
        build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /Outlines 5 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>".to_string(),
            "<< /Type /Outlines /First 6 0 R /Last 6 0 R /Count 1 >>".to_string(),
            "<< /Title (Chapter One) /Parent 5 0 R /Dest [3 0 R /Fit] >>".to_string(),
        ])
    }

    /// A one-page PDF whose outline entry targets the named destination
    /// `chapter`, served by a `/Names /Dests` name tree that is a chain of
    /// `chain_len` nodes starting at object 6. Every node but the last has a
    /// single kid; the last holds the `/Names` entry, unless `cyclic` is set,
    /// in which case it points back at the first node.
    fn pdf_with_name_tree(chain_len: usize, cyclic: bool) -> Vec<u8> {
        let first_node = 6;
        let last_node = first_node + chain_len - 1;
        let mut objects = vec![
            "<< /Type /Catalog /Pages 2 0 R /Outlines 4 0 R /Names << /Dests 6 0 R >> >>"
                .to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>".to_string(),
            "<< /Type /Outlines /First 5 0 R /Last 5 0 R /Count 1 >>".to_string(),
            "<< /Title (Chapter One) /Parent 4 0 R /Dest (chapter) >>".to_string(),
        ];
        for node in first_node..=last_node {
            if node < last_node {
                objects.push(format!("<< /Kids [{} 0 R] >>", node + 1));
            } else if cyclic {
                objects.push(format!("<< /Kids [{first_node} 0 R] >>"));
            } else {
                objects.push("<< /Names [(chapter) [3 0 R /Fit]] >>".to_string());
            }
        }
        build_pdf(&objects)
    }

    #[test]
    fn reads_the_outline_and_resolves_pages() {
        let pdf = Pdf::new(pdf_with_outline()).unwrap();
        let toc = extract_toc(&pdf);
        assert_eq!(
            toc,
            vec![TocEntry {
                title: "Chapter One".to_string(),
                page: Some(0),
                depth: 0,
            }]
        );
    }

    #[test]
    fn documents_without_an_outline_return_nothing() {
        let pdf = Pdf::new(build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>".to_string(),
        ]))
        .unwrap();
        assert!(extract_toc(&pdf).is_empty());
    }

    /// Control for the deep name-tree test: an ordinary `/Names /Dests` tree
    /// resolves the outline entry to its page.
    #[test]
    fn resolves_a_destination_through_a_name_tree() {
        for chain_len in [1, 2, 3] {
            let pdf = Pdf::new(pdf_with_name_tree(chain_len, false)).unwrap();
            let toc = extract_toc(&pdf);
            assert_eq!(toc.len(), 1, "chain of {chain_len}");
            assert_eq!(toc[0].page, Some(0), "chain of {chain_len}");
        }
    }

    /// CR-D-34: the name-tree walk recursed once per `/Kids` node, so a
    /// document chaining its name-tree nodes this deep overflowed the stack of
    /// the thread opening it.
    #[test]
    fn resolves_a_destination_at_the_end_of_a_deep_name_tree() {
        let pdf = Pdf::new(pdf_with_name_tree(100_000, false)).unwrap();
        let toc = extract_toc(&pdf);
        assert_eq!(
            toc,
            vec![TocEntry {
                title: "Chapter One".to_string(),
                page: Some(0),
                depth: 0,
            }]
        );
    }

    /// A `/Kids` link back to an earlier node ends the lookup instead of
    /// looping or overflowing the stack.
    #[test]
    fn a_cyclic_name_tree_ends_the_lookup_without_a_page() {
        for chain_len in [1, 3, 10] {
            let pdf = Pdf::new(pdf_with_name_tree(chain_len, true)).unwrap();
            let toc = extract_toc(&pdf);
            assert_eq!(toc.len(), 1, "chain of {chain_len}");
            assert_eq!(toc[0].title, "Chapter One");
            assert_eq!(toc[0].page, None, "chain of {chain_len}");
        }
    }

    /// A two-page PDF whose outline has one entry carrying `destination`, a
    /// raw `/Dest ...` or `/A ...` expression (empty for an entry with no
    /// destination at all).
    fn pdf_with_outline_entry(destination: &str) -> Vec<u8> {
        build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /Outlines 5 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>".to_string(),
            "<< /Type /Outlines /First 6 0 R /Last 6 0 R /Count 1 >>".to_string(),
            format!("<< /Title (Chapter One) /Parent 5 0 R {destination} >>"),
        ])
    }

    /// CR-D-35: a numeric destination that is fractional, negative, beyond the
    /// page count, or wider than the index type must leave the outline entry
    /// non-navigable. Truncating (`1.5` -> page 1), wrapping (`4294967296` ->
    /// page 0) or returning a huge index (`4294967295`, which the UI adds one
    /// to) all pick a page the document never named.
    #[test]
    fn malformed_numeric_outline_destinations_are_not_navigable() {
        for destination in [
            "[4294967295 /Fit]",
            "[4294967296 /Fit]",
            "[18446744073709551615 /Fit]",
            "[1.5 /Fit]",
            "[-0.5 /Fit]",
            "[-1 /Fit]",
            "[2 /Fit]",
        ] {
            let pdf = Pdf::new(pdf_with_outline_entry(&format!("/Dest {destination}"))).unwrap();
            let toc = extract_toc(&pdf);
            assert_eq!(toc.len(), 1, "{destination}");
            assert_eq!(toc[0].title, "Chapter One", "{destination}");
            assert_eq!(toc[0].page, None, "{destination}");
        }
    }

    /// A valid numeric destination still resolves to the page it names; only
    /// malformed values are rejected.
    #[test]
    fn in_range_numeric_outline_destinations_resolve_to_their_page() {
        for (destination, page) in [("[0 /Fit]", 0), ("[1 /Fit]", 1)] {
            let pdf = Pdf::new(pdf_with_outline_entry(&format!("/Dest {destination}"))).unwrap();
            let toc = extract_toc(&pdf);
            assert_eq!(toc.len(), 1, "{destination}");
            assert_eq!(toc[0].page, Some(page), "{destination}");
        }
    }

    /// Every route into a destination array runs the same validation: a GoTo
    /// action, a destination dictionary, and named destinations (by name and
    /// by string) must not turn malformed numbers into navigable pages.
    #[test]
    fn malformed_destinations_in_actions_and_named_destinations_are_not_navigable() {
        let pdf = Pdf::new(pdf_with_outline_entry(
            "/A << /S /GoTo /D [4294967296 /Fit] >>",
        ))
        .unwrap();
        let toc = extract_toc(&pdf);
        assert_eq!(toc.len(), 1);
        assert_eq!(toc[0].page, None, "GoTo action with a wrapped index");

        let pdf = Pdf::new(pdf_with_outline_entry("/Dest << /D [1.5 /Fit] >>")).unwrap();
        let toc = extract_toc(&pdf);
        assert_eq!(toc.len(), 1);
        assert_eq!(toc[0].page, None, "destination dictionary with a fraction");

        for reference in ["/chapter", "(chapter)"] {
            let pdf = Pdf::new(build_pdf(&[
                "<< /Type /Catalog /Pages 2 0 R /Outlines 5 0 R /Dests 7 0 R >>".to_string(),
                "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_string(),
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>".to_string(),
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>".to_string(),
                "<< /Type /Outlines /First 6 0 R /Last 6 0 R /Count 1 >>".to_string(),
                format!("<< /Title (Chapter One) /Parent 5 0 R /Dest {reference} >>"),
                "<< /chapter [4294967295 /Fit] >>".to_string(),
            ]))
            .unwrap();
            let toc = extract_toc(&pdf);
            assert_eq!(toc.len(), 1, "{reference}");
            assert_eq!(toc[0].page, None, "{reference}");
        }
    }

    /// A valid named destination still resolves; the checks above reject only
    /// the malformed numbers they name.
    #[test]
    fn in_range_named_outline_destinations_resolve_to_their_page() {
        let pdf = Pdf::new(build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /Outlines 5 0 R /Dests 7 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>".to_string(),
            "<< /Type /Outlines /First 6 0 R /Last 6 0 R /Count 1 >>".to_string(),
            "<< /Title (Chapter One) /Parent 5 0 R /Dest /chapter >>".to_string(),
            "<< /chapter [1 /Fit] >>".to_string(),
        ]))
        .unwrap();
        let toc = extract_toc(&pdf);
        assert_eq!(toc.len(), 1);
        assert_eq!(toc[0].page, Some(1));
    }

    /// An entry with no destination, an empty array, a dictionary without
    /// `/D`, or a name that resolves to nothing stays non-navigable without
    /// panicking.
    #[test]
    fn missing_and_empty_outline_destinations_are_not_navigable() {
        for destination in ["", "/Dest []", "/Dest << >>", "/Dest /missing"] {
            let pdf = Pdf::new(pdf_with_outline_entry(destination)).unwrap();
            let toc = extract_toc(&pdf);
            assert_eq!(toc.len(), 1, "{destination:?}");
            assert_eq!(toc[0].title, "Chapter One", "{destination:?}");
            assert_eq!(toc[0].page, None, "{destination:?}");
        }
    }
}
