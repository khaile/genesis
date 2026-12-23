//! Reading the table of contents (document outline) out of a PDF.

use std::collections::{HashMap, HashSet};

use hayro::hayro_syntax::{
    Pdf,
    object::{Dict, Object, ObjectIdentifier, String as PdfString},
    xref::XRef,
};

pub use genesis_types::TocEntry;

const MAX_DEPTH: u16 = 8;
const MAX_ENTRIES: usize = 5000;

/// Extract the outline from a parsed PDF. Returns an empty list when the
/// document has no outline.
#[must_use]
pub fn extract_toc(pdf: &Pdf) -> Vec<TocEntry> {
    let mut entries = Vec::new();
    let page_index = page_index(pdf);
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
    walk(first, xref, &page_index, 0, &mut entries, &mut seen);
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
        let page =
            destination.and_then(|destination| resolve_destination(destination, xref, page_index));

        let title = title.trim().to_string();
        if !title.is_empty() {
            entries.push(TocEntry { title, page, depth });
        }

        if let Some(child) = item.get::<Dict>("First") {
            walk(child, xref, page_index, depth + 1, entries, seen);
        }
        current = item.get::<Dict>("Next");
    }
}

/// Resolve a PDF destination (an array, a name, or a string naming one) to a
/// zero-based page index.
pub(crate) fn resolve_destination(
    destination: Object<'_>,
    xref: &XRef,
    page_index: &HashMap<ObjectIdentifier, u32>,
) -> Option<u32> {
    match destination {
        Object::Array(destination) => {
            let first = destination.flex_iter().next::<Object>()?;
            match first {
                Object::Dict(page) => page.obj_id().and_then(|id| page_index.get(&id).copied()),
                Object::Number(number) => {
                    let index = number.as_i64();
                    (index >= 0).then_some(index as u32)
                }
                _ => None,
            }
        }
        Object::Name(name) => {
            let destination = named_destination(name.as_str(), xref)?;
            resolve_destination(destination, xref, page_index)
        }
        Object::String(name) => {
            let name = decode_pdf_string(name.as_bytes());
            let destination = named_destination(&name, xref)?;
            resolve_destination(destination, xref, page_index)
        }
        Object::Dict(destination) => {
            let destination = destination.get::<Object>("D")?;
            resolve_destination(destination, xref, page_index)
        }
        _ => None,
    }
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
    find_in_name_tree(&destinations, name)
}

fn find_in_name_tree<'a>(node: &Dict<'a>, target: &str) -> Option<Object<'a>> {
    if let Some(names) = node.get::<hayro::hayro_syntax::object::Array>("Names") {
        let mut iter = names.flex_iter();
        while let Some(key) = iter.next::<PdfString>() {
            let key = decode_pdf_string(key.as_bytes());
            let value = iter.next::<Object>();
            if key == target {
                return value;
            }
        }
    }
    if let Some(kids) = node.get::<hayro::hayro_syntax::object::Array>("Kids") {
        for kid in kids.iter::<Dict>() {
            if let Some(found) = find_in_name_tree(&kid, target) {
                return Some(found);
            }
        }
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

    /// A two-page PDF whose outline has one top-level entry pointing at page 1.
    fn pdf_with_outline() -> Vec<u8> {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R /Outlines 5 0 R >>",
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>",
            "<< /Type /Outlines /First 6 0 R /Last 6 0 R /Count 1 >>",
            "<< /Title (Chapter One) /Parent 5 0 R /Dest [3 0 R /Fit] >>",
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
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
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>",
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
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
        let pdf = Pdf::new(out).unwrap();
        assert!(extract_toc(&pdf).is_empty());
    }
}
