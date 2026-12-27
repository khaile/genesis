//! Clickable links on a PDF page: link annotations, plus URLs printed as
//! plain text.

use std::collections::HashMap;

use hayro::{
    hayro_interpret::util::TransformExt,
    hayro_syntax::{
        Pdf,
        object::{Array, Dict, Name, Object, ObjectIdentifier, Rect, String as PdfString},
        xref::XRef,
    },
    kurbo::Point,
};

use crate::{text_flow::TextFlow, text_layer::TextGlyph, toc};
use genesis_types::PageRect;

pub use genesis_types::{LinkTarget, PageLink};

// PDF dictionary keys and names read from link annotations (ISO 32000-1
// §12.5.6). Named so the extraction reads as the spec's structure instead of
// bare strings.
/// Page entry listing the page's annotations.
const KEY_ANNOTS: &str = "Annots";
/// Annotation subtype.
const KEY_SUBTYPE: &str = "Subtype";
/// Annotation rectangle, in user space.
const KEY_RECT: &str = "Rect";
/// Action dictionary of an annotation.
const KEY_ACTION: &str = "A";
/// Action type name.
const KEY_ACTION_TYPE: &str = "S";
/// External URL of a URI action.
const KEY_URI: &str = "URI";
/// Destination of a GoTo action.
const KEY_ACTION_DESTINATION: &str = "D";
/// Direct destination on the annotation itself.
const KEY_DESTINATION: &str = "Dest";

/// The annotation subtype that can be clicked.
const SUBTYPE_LINK: &str = "Link";
/// Action type that opens a URL.
const ACTION_URI: &str = "URI";
/// Action type that jumps to a destination in the document.
const ACTION_GOTO: &str = "GoTo";

/// Prefix of a URL that spells out its scheme.
const HTTP_PREFIX: &str = "http://";
/// Secure-scheme prefix, also assumed when opening a bare `www.` host.
const HTTPS_PREFIX: &str = "https://";
/// Prefix of a host-only URL.
const WWW_PREFIX: &str = "www.";
/// Prefixes that mark a run of text as a URL, matched case-insensitively.
const URL_PREFIXES: [&str; 3] = [HTTPS_PREFIX, HTTP_PREFIX, WWW_PREFIX];

/// Most line breaks joined back together inside one wrapped URL.
const MAX_URL_LINE_JOINS: usize = 3;

/// Characters a wrapped line of a URL can end with: separators that a URL
/// almost never ends on, so a line break right after one is a wrap, not the
/// end of the URL.
const URL_CONTINUES_AFTER: &[char] = &['/', '-', '_', '=', '&', '?', '#', '+', '~', ':', '%'];

/// Characters the next line can start with to continue the URL above: the
/// separators that most often begin a wrapped segment.
const URL_CONTINUES_BEFORE: &[char] = &['/', '?', '&', '=', '#', '+', '_', '-'];

/// Trailing characters that are sentence punctuation rather than part of a
/// URL. Narrower than [`char::is_ascii_punctuation`] on purpose: `/`, `=`,
/// `&`, `#`, `-`, `_` and friends are URL-significant, and brackets are
/// handled separately by balancing them.
const TRAILING_PUNCTUATION: &[char] = &['.', ',', ';', ':', '!', '?', '\'', '"', '*'];

/// Extract the links of page `page_index`, in normalized page coordinates.
///
/// Only `/Link` annotations are read: an external `/URI` action becomes
/// [`LinkTarget::Uri`], and a destination to another page of the document
/// becomes [`LinkTarget::Page`].
#[must_use]
pub fn extract_links(pdf: &Pdf, page_index: u32) -> Vec<PageLink> {
    let pages = pdf.pages();
    let page_count = pages.len();
    let Some(page) = pages.get(page_index as usize) else {
        return Vec::new();
    };
    let Some(annots) = page.raw().get::<Array>(KEY_ANNOTS) else {
        return Vec::new();
    };
    let (width, height) = page.render_dimensions();
    if width <= 0.0 || height <= 0.0 {
        return Vec::new();
    }
    let xref = pdf.xref();
    let indices = toc::page_index(pdf);
    let transform = page.initial_transform(true).to_kurbo();
    let mut links = Vec::new();

    for annot in annots.iter::<Dict>() {
        let is_link = annot
            .get::<Name>(KEY_SUBTYPE)
            .is_some_and(|subtype| subtype.as_str() == SUBTYPE_LINK);
        if !is_link {
            continue;
        }
        let Some(rect) = annot.get::<Rect>(KEY_RECT) else {
            continue;
        };
        let Some(target) = link_target(&annot, xref, &indices, page_count) else {
            continue;
        };
        // Annotation rectangles are in user space, like glyph positions, so
        // the page's initial transform maps both into the same coordinates.
        let corners = [
            Point::new(rect.x0, rect.y0),
            Point::new(rect.x1, rect.y0),
            Point::new(rect.x1, rect.y1),
            Point::new(rect.x0, rect.y1),
        ];
        let (mut min_x, mut min_y) = (f64::INFINITY, f64::INFINITY);
        let (mut max_x, mut max_y) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
        for corner in corners {
            let point = transform * corner;
            min_x = min_x.min(point.x);
            min_y = min_y.min(point.y);
            max_x = max_x.max(point.x);
            max_y = max_y.max(point.y);
        }
        let rect = PageRect::new(
            (min_x / f64::from(width)).clamp(0.0, 1.0) as f32,
            (min_y / f64::from(height)).clamp(0.0, 1.0) as f32,
            (max_x / f64::from(width)).clamp(0.0, 1.0) as f32,
            (max_y / f64::from(height)).clamp(0.0, 1.0) as f32,
        );
        if rect.width() <= 0.0 || rect.height() <= 0.0 {
            continue;
        }
        links.push(PageLink { rect, target });
    }

    links
}

/// What a link annotation points at: its action first, then a direct
/// destination.
fn link_target(
    annot: &Dict<'_>,
    xref: &XRef,
    page_index: &HashMap<ObjectIdentifier, u32>,
    page_count: usize,
) -> Option<LinkTarget> {
    if let Some(action) = annot.get::<Dict>(KEY_ACTION)
        && let Some(kind) = action.get::<Name>(KEY_ACTION_TYPE)
    {
        match kind.as_str() {
            ACTION_URI => {
                if let Some(uri) = action.get::<PdfString>(KEY_URI) {
                    let uri = toc::decode_pdf_string(uri.as_bytes()).trim().to_string();
                    if !uri.is_empty() {
                        return Some(LinkTarget::Uri(uri));
                    }
                }
            }
            ACTION_GOTO => {
                if let Some(destination) = action.get::<Object>(KEY_ACTION_DESTINATION)
                    && let Some(page) =
                        toc::resolve_destination(destination, xref, page_index, page_count)
                {
                    return Some(LinkTarget::Page(page));
                }
            }
            _ => {}
        }
    }
    let destination = annot.get::<Object>(KEY_DESTINATION)?;
    toc::resolve_destination(destination, xref, page_index, page_count).map(LinkTarget::Page)
}

/// Every link on a page: its annotations, plus URLs printed as plain text that
/// no annotation already covers.
#[must_use]
pub fn page_links(pdf: &Pdf, page_index: u32, glyphs: &[TextGlyph]) -> Vec<PageLink> {
    let mut links = extract_links(pdf, page_index);
    // Only annotations can suppress a text link. Text links must not test
    // against each other: tight leading can make two distinct URLs overlap,
    // and the segments of one wrapped URL can overlap the same way, yet each
    // is its own clickable region.
    let annotation_count = links.len();
    for link in text_links(glyphs) {
        // An annotation is the document's own word on what is clickable, so
        // a URL touching one is not added as a second target on top of it.
        if !links[..annotation_count]
            .iter()
            .any(|existing| overlaps(existing.rect, link.rect))
        {
            links.push(link);
        }
    }
    links
}

/// Whether two page rectangles share area. Edges that only touch do not
/// count, so adjacent lines of a wrapped URL stay separate links.
fn overlaps(a: PageRect, b: PageRect) -> bool {
    a.top_left_x < b.bottom_right_x
        && b.top_left_x < a.bottom_right_x
        && a.top_left_y < b.bottom_right_y
        && b.top_left_y < a.bottom_right_y
}

/// URLs printed as plain text, with no link annotation behind them.
///
/// A URL wrapped over several lines yields one link per line, all pointing at
/// the joined URL, so every part of it stays clickable.
#[must_use]
pub fn text_links(glyphs: &[TextGlyph]) -> Vec<PageLink> {
    let stream: Vec<(char, usize)> = TextFlow::new(glyphs).chars().collect();
    let mut links = Vec::new();
    let mut index = 0;
    while index < stream.len() {
        if url_prefix_at(&stream, index)
            && let Some((segments, end)) = scan_url(&stream, index)
        {
            let text: String = segments
                .iter()
                .flat_map(|(start, end)| stream[*start..=*end].iter().map(|(ch, _)| *ch))
                .collect();
            if is_usable_url(&text) {
                let target = if text.to_ascii_lowercase().starts_with(WWW_PREFIX) {
                    format!("{HTTPS_PREFIX}{text}")
                } else {
                    text
                };
                for (start, end) in segments {
                    let first = stream[start].1;
                    let last = stream[end].1;
                    let rect = glyphs[first..=last]
                        .iter()
                        .map(|glyph| glyph.rect)
                        .reduce(|a, b| a.union(b));
                    if let Some(rect) = rect {
                        links.push(PageLink {
                            rect,
                            target: LinkTarget::Uri(target.clone()),
                        });
                    }
                }
            }
            index = end;
            continue;
        }
        index += 1;
    }
    links
}

/// Whether a URL prefix starts at `index`, on a word boundary.
fn url_prefix_at(stream: &[(char, usize)], index: usize) -> bool {
    // Every prefix starts with a letter, so most positions are rejected
    // before comparing any prefix.
    if !matches!(stream[index].0.to_ascii_lowercase(), 'h' | 'w') {
        return false;
    }
    let preceded_by_word = index > 0 && stream[index - 1].0.is_alphanumeric();
    if preceded_by_word {
        return false;
    }
    URL_PREFIXES.iter().any(|prefix| {
        let mut chars = stream[index..].iter().map(|(ch, _)| *ch);
        prefix.chars().all(|expected| {
            chars
                .next()
                .is_some_and(|ch| ch.eq_ignore_ascii_case(&expected))
        })
    })
}

/// Scan one URL starting at `index`, as line segments of stream indices plus
/// where the scan stopped.
///
/// The scan stops at whitespace, angle brackets, or a line break that does not
/// look like a wrapped continuation, then trims trailing punctuation and
/// unbalanced closing brackets.
fn scan_url(stream: &[(char, usize)], index: usize) -> Option<(Vec<(usize, usize)>, usize)> {
    let mut segments: Vec<(usize, usize)> = Vec::new();
    let mut segment_start = index;
    let mut cursor = index;
    let mut joins = 0;
    while cursor < stream.len() {
        let (ch, _) = stream[cursor];
        if ch == '\n' {
            let continues = joins < MAX_URL_LINE_JOINS
                && stream.get(cursor + 1).is_some_and(|(next, _)| {
                    let previous = stream[cursor - 1].0;
                    !next.is_whitespace()
                        && (URL_CONTINUES_AFTER.contains(&previous)
                            || URL_CONTINUES_BEFORE.contains(next))
                });
            if !continues {
                break;
            }
            segments.push((segment_start, cursor - 1));
            cursor += 1;
            segment_start = cursor;
            joins += 1;
            continue;
        }
        if ch.is_whitespace() || matches!(ch, '<' | '>') {
            break;
        }
        cursor += 1;
    }
    if cursor > segment_start {
        segments.push((segment_start, cursor - 1));
    }
    trim_url_end(stream, index, &mut segments);
    (!segments.is_empty()).then_some((segments, cursor))
}

/// Drop sentence punctuation and closing brackets that are not part of the
/// URL from the end of the last segment. `url_start` is where the whole URL
/// begins, so brackets opened on an earlier line still count.
///
/// Bracket balance is counted once and then kept current as characters are
/// dropped, so trimming is linear in the URL length rather than one recount
/// per bracket.
fn trim_url_end(stream: &[(char, usize)], url_start: usize, segments: &mut Vec<(usize, usize)>) {
    let Some(&(_, last)) = segments.last() else {
        return;
    };
    // Net (opened - closed) count for ( ), [ ] and { }.
    let mut balance = [0i32; 3];
    for (ch, _) in &stream[url_start..=last] {
        match ch {
            '(' => balance[0] += 1,
            ')' => balance[0] -= 1,
            '[' => balance[1] += 1,
            ']' => balance[1] -= 1,
            '{' => balance[2] += 1,
            '}' => balance[2] -= 1,
            _ => {}
        }
    }

    while let Some(&(start, end)) = segments.last() {
        let mut kept = None;
        for position in (start..=end).rev() {
            let ch = stream[position].0;
            let slot = match ch {
                ')' => Some(0),
                ']' => Some(1),
                '}' => Some(2),
                _ => None,
            };
            let trimmed = match ch {
                ')' | ']' | '}' => slot.is_some_and(|slot| balance[slot] < 0),
                _ => TRAILING_PUNCTUATION.contains(&ch),
            };
            if !trimmed {
                kept = Some(position);
                break;
            }
            if let Some(slot) = slot {
                balance[slot] += 1;
            }
        }
        match kept {
            Some(position) => {
                if let Some(last) = segments.last_mut() {
                    last.1 = position;
                }
                break;
            }
            None => {
                segments.pop();
            }
        }
    }
}

/// Whether a detected run is a URL worth opening rather than a bare prefix.
fn is_usable_url(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if let Some(rest) = lower
        .strip_prefix(HTTP_PREFIX)
        .or_else(|| lower.strip_prefix(HTTPS_PREFIX))
    {
        !rest.is_empty()
    } else if let Some(rest) = lower.strip_prefix(WWW_PREFIX) {
        !rest.is_empty()
    } else {
        false
    }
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

    /// A two-page PDF whose first page links to a URL and to the second page.
    fn pdf_with_links() -> Vec<u8> {
        build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] \
             /Annots [5 0 R 6 0 R 7 0 R] >>"
                .to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>".to_string(),
            "<< /Type /Annot /Subtype /Link /Rect [20 250 120 270] \
             /A << /S /URI /URI (https://example.com/a) >> >>"
                .to_string(),
            "<< /Type /Annot /Subtype /Link /Rect [20 200 120 220] \
             /Dest [4 0 R /Fit] >>"
                .to_string(),
            // Not a link: a text annotation with a URL action must be ignored.
            "<< /Type /Annot /Subtype /Text /Rect [20 150 120 170] \
             /A << /S /URI /URI (https://example.com/b) >> >>"
                .to_string(),
        ])
    }

    /// A two-page PDF whose first page carries one link annotation with the
    /// given destination expression: `/Dest ...` or `/A ...` (empty for an
    /// annotation with no destination at all).
    fn pdf_with_link_destination(destination: &str) -> Vec<u8> {
        build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] /Annots [5 0 R] >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>".to_string(),
            format!("<< /Type /Annot /Subtype /Link /Rect [20 200 120 220] {destination} >>"),
        ])
    }

    /// A two-page PDF whose first page has one link annotation pointing at the
    /// named destination `chapter`, served by the catalog's `/Dests`
    /// dictionary with the given destination array.
    fn pdf_with_named_link_destination(destination: &str) -> Vec<u8> {
        build_pdf(&[
            format!("<< /Type /Catalog /Pages 2 0 R /Dests << /chapter {destination} >> >>"),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] /Annots [5 0 R] >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>".to_string(),
            "<< /Type /Annot /Subtype /Link /Rect [20 200 120 220] /Dest /chapter >>".to_string(),
        ])
    }

    #[test]
    fn reads_uri_and_page_links() {
        let pdf = Pdf::new(pdf_with_links()).unwrap();
        let links = extract_links(&pdf, 0);
        assert_eq!(links.len(), 2, "got {links:?}");
        assert_eq!(
            links[0].target,
            LinkTarget::Uri("https://example.com/a".to_string())
        );
        assert_eq!(links[1].target, LinkTarget::Page(1));
        // The rectangle is normalized to the page and flipped to top-left
        // origin: y runs from 250..270 in user space, near the top of a
        // 300pt-tall page.
        let rect = links[0].rect;
        assert!((rect.top_left_x - 0.1).abs() < 0.001);
        assert!((rect.bottom_right_x - 0.6).abs() < 0.001);
        assert!((rect.top_left_y - 0.1).abs() < 0.001);
        assert!((rect.bottom_right_y - 1.0 / 6.0).abs() < 0.001);
    }

    #[test]
    fn pages_without_links_return_nothing() {
        let pdf = Pdf::new(pdf_with_links()).unwrap();
        assert!(extract_links(&pdf, 1).is_empty());
        assert!(extract_links(&pdf, 9).is_empty());
    }

    /// CR-D-35: a link annotation whose destination is a fractional, negative,
    /// out-of-range, or wider-than-u32 page number is dropped instead of
    /// truncating and opening an unrelated page.
    #[test]
    fn malformed_numeric_link_destinations_are_ignored() {
        for destination in [
            "/Dest [4294967295 /Fit]",
            "/Dest [4294967296 /Fit]",
            "/Dest [18446744073709551615 /Fit]",
            "/Dest [1.5 /Fit]",
            "/Dest [-0.5 /Fit]",
            "/Dest [-1 /Fit]",
            "/Dest [2 /Fit]",
            "/A << /S /GoTo /D [4294967296 /Fit] >>",
            "/A << /S /GoTo /D [1.5 /Fit] >>",
        ] {
            let pdf = Pdf::new(pdf_with_link_destination(destination)).unwrap();
            let links = extract_links(&pdf, 0);
            assert!(links.is_empty(), "{destination}: got {links:?}");
        }
    }

    /// A valid numeric link destination still resolves to the page it names.
    #[test]
    fn in_range_numeric_link_destinations_resolve_to_their_page() {
        for (destination, page) in [
            ("/Dest [0 /Fit]", 0),
            ("/Dest [1 /Fit]", 1),
            ("/A << /S /GoTo /D [1 /Fit] >>", 1),
        ] {
            let pdf = Pdf::new(pdf_with_link_destination(destination)).unwrap();
            let links = extract_links(&pdf, 0);
            assert_eq!(links.len(), 1, "{destination}: got {links:?}");
            assert_eq!(links[0].target, LinkTarget::Page(page), "{destination}");
        }
    }

    /// A named link destination goes through the same validation as an inline
    /// destination array: valid page numbers navigate, malformed ones do not.
    #[test]
    fn named_link_destinations_are_validated_like_inline_ones() {
        let pdf = Pdf::new(pdf_with_named_link_destination("[1 /Fit]")).unwrap();
        let links = extract_links(&pdf, 0);
        assert_eq!(links.len(), 1, "got {links:?}");
        assert_eq!(links[0].target, LinkTarget::Page(1));

        for destination in ["[4294967295 /Fit]", "[4294967296 /Fit]", "[1.5 /Fit]"] {
            let pdf = Pdf::new(pdf_with_named_link_destination(destination)).unwrap();
            let links = extract_links(&pdf, 0);
            assert!(links.is_empty(), "{destination}: got {links:?}");
        }
    }

    /// A link annotation with no destination, an empty destination array, or a
    /// name that resolves to nothing is ignored without panicking.
    #[test]
    fn missing_and_empty_link_destinations_are_ignored() {
        for destination in ["", "/Dest []", "/Dest /missing", "/A << /S /GoTo /D [] >>"] {
            let pdf = Pdf::new(pdf_with_link_destination(destination)).unwrap();
            let links = extract_links(&pdf, 0);
            assert!(links.is_empty(), "{destination:?}: got {links:?}");
        }
    }

    /// A one-page US Letter PDF in which each `(baseline_y, text)` pair is
    /// printed at x=72 as its own 12pt Helvetica text run.
    fn pdf_with_helvetica_runs(runs: &[(u32, &str)]) -> Vec<u8> {
        let mut content = String::new();
        for (y, text) in runs {
            content.push_str(&format!("BT /F1 12 Tf 72 {y} Td ({text}) Tj ET\n"));
        }
        build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
             /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>"
                .to_string(),
            format!(
                "<< /Length {} >>\nstream\n{}\nendstream",
                content.len(),
                content
            ),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        ])
    }

    /// The links the reader receives for a page printing `runs`: a real text
    /// layer extracted from the PDF, run through the same `page_links` path
    /// the renderer uses.
    fn delivered_links(runs: &[(u32, &str)]) -> Vec<PageLink> {
        let pdf = Pdf::new(pdf_with_helvetica_runs(runs)).unwrap();
        let glyphs = crate::text_layer::extract_text(&pdf.pages()[0]);
        page_links(&pdf, 0, &glyphs)
    }

    /// CR-D-39: at 12pt Helvetica with 10pt leading the glyph boxes (ascent
    /// 800 to descent -200, 12pt tall) overlap by 2pt, while `TextFlow` still
    /// inserts a line break because 10pt exceeds 0.6 x 12pt. The two URLs are
    /// distinct targets and must both be delivered; `page_links` used to test
    /// each text link against links it had already appended, so the second
    /// URL was silently dropped.
    #[test]
    fn tight_leading_urls_both_stay_clickable() {
        let runs = [
            (700, "https://example.com/a"),
            (690, "https://example.com/b-longer-path"),
        ];
        let pdf = Pdf::new(pdf_with_helvetica_runs(&runs)).unwrap();
        let glyphs = crate::text_layer::extract_text(&pdf.pages()[0]);
        // Text detection separates the lines and finds both URLs on its own.
        assert_eq!(
            text_links(&glyphs).len(),
            2,
            "text_links should detect both URLs"
        );

        let links = page_links(&pdf, 0, &glyphs);
        let targets: Vec<_> = links.iter().map(|link| link.target.clone()).collect();
        assert!(
            targets.contains(&LinkTarget::Uri("https://example.com/a".to_string())),
            "first URL missing from {links:?}"
        );
        assert!(
            targets.contains(&LinkTarget::Uri(
                "https://example.com/b-longer-path".to_string()
            )),
            "second URL missing from {links:?}"
        );
        assert_eq!(links.len(), 2, "got {links:?}");
    }

    /// CR-D-39 control: the same two URLs 14pt apart have glyph boxes that do
    /// not overlap (12pt tall), so both were already delivered before the fix
    /// and must stay delivered after it.
    #[test]
    fn non_overlapping_urls_both_stay_clickable() {
        let links = delivered_links(&[
            (700, "https://example.com/a"),
            (686, "https://example.com/b-longer-path"),
        ]);
        let targets: Vec<_> = links.iter().map(|link| link.target.clone()).collect();
        assert_eq!(links.len(), 2, "got {links:?}");
        assert!(targets.contains(&LinkTarget::Uri("https://example.com/a".to_string())));
        assert!(targets.contains(&LinkTarget::Uri(
            "https://example.com/b-longer-path".to_string()
        )));
    }

    /// CR-D-39 wrapped URL: `https://example.com/long/` at y=300 continues
    /// with `/path` at y=290. Even though the two lines' glyph boxes overlap
    /// at 10pt leading, `text_links` must join them into one URL with one
    /// segment per line.
    #[test]
    fn wrapped_url_joins_into_one_target_with_one_segment_per_line() {
        let pdf = Pdf::new(pdf_with_helvetica_runs(&[
            (300, "https://example.com/long/"),
            (290, "/path"),
        ]))
        .unwrap();
        let glyphs = crate::text_layer::extract_text(&pdf.pages()[0]);
        let links = text_links(&glyphs);
        assert_eq!(links.len(), 2, "got {links:?}");
        let target = LinkTarget::Uri("https://example.com/long//path".to_string());
        assert_eq!(links[0].target, target);
        assert_eq!(links[1].target, target);
        // One segment per line: the first segment spans the whole URL prefix
        // on the upper line, while the continuation covers only `/path` on
        // the line below it.
        assert!(
            links[0].rect.width() > links[1].rect.width() * 2.0,
            "got {links:?}"
        );
        assert!(
            links[1].rect.top_left_y > links[0].rect.top_left_y,
            "got {links:?}"
        );
        assert!(
            (links[0].rect.top_left_x - links[1].rect.top_left_x).abs() < 0.001,
            "got {links:?}"
        );

        // Delivering the page must keep both segments too: their boxes
        // overlap at this leading, but they are one wrapped URL rather than
        // two links that suppress each other.
        let delivered = page_links(&pdf, 0, &glyphs);
        assert_eq!(delivered.len(), 2, "got {delivered:?}");
        assert!(delivered.iter().all(|link| link.target == target));
    }

    fn glyph(text: &str, rect: PageRect) -> TextGlyph {
        TextGlyph {
            text: text.to_string(),
            rect,
        }
    }

    fn line(x0: f32, x1: f32, y: f32) -> PageRect {
        PageRect::new(x0, y, x1, y + 0.02)
    }

    #[test]
    fn finds_urls_printed_as_text() {
        let glyphs = vec![
            glyph("Visit ", line(0.05, 0.15, 0.1)),
            glyph("https://example.com/a", line(0.15, 0.45, 0.1)),
            glyph(".", line(0.45, 0.46, 0.1)),
        ];
        let links = text_links(&glyphs);
        assert_eq!(links.len(), 1, "got {links:?}");
        assert_eq!(
            links[0].target,
            LinkTarget::Uri("https://example.com/a".to_string())
        );
        // The trailing period is not part of the clickable region.
        assert!((links[0].rect.top_left_x - 0.15).abs() < 0.001);
        assert!((links[0].rect.bottom_right_x - 0.45).abs() < 0.001);
    }

    #[test]
    fn trims_sentence_punctuation_but_keeps_balanced_brackets() {
        let glyphs = vec![
            glyph("See (", line(0.05, 0.1, 0.1)),
            glyph("https://example.com/a)", line(0.1, 0.4, 0.1)),
            glyph(").", line(0.4, 0.42, 0.1)),
        ];
        let links = text_links(&glyphs);
        assert_eq!(links.len(), 1, "got {links:?}");
        assert_eq!(
            links[0].target,
            LinkTarget::Uri("https://example.com/a".to_string())
        );

        // A closing bracket that belongs to the URL stays.
        let glyphs = vec![glyph("https://example.com/Foo_(bar)", line(0.1, 0.4, 0.1))];
        let links = text_links(&glyphs);
        assert_eq!(
            links[0].target,
            LinkTarget::Uri("https://example.com/Foo_(bar)".to_string())
        );
    }

    #[test]
    fn trims_long_runs_of_unbalanced_closers() {
        // A pathological run must stay linear: the URL is counted once, not
        // once per dropped bracket.
        let glyphs = vec![
            glyph("https://example.com/a", line(0.1, 0.4, 0.1)),
            glyph(&")".repeat(1024), line(0.4, 0.5, 0.1)),
        ];
        let links = text_links(&glyphs);
        assert_eq!(links.len(), 1, "got {links:?}");
        assert_eq!(
            links[0].target,
            LinkTarget::Uri("https://example.com/a".to_string())
        );
    }

    #[test]
    fn a_bare_www_host_opens_as_https() {
        let glyphs = vec![glyph("www.example.com/x", line(0.1, 0.4, 0.1))];
        let links = text_links(&glyphs);
        assert_eq!(
            links[0].target,
            LinkTarget::Uri("https://www.example.com/x".to_string())
        );
    }

    #[test]
    fn a_wrapped_url_is_joined_and_clickable_on_every_line() {
        let glyphs = vec![
            glyph("https://example.com/long/", line(0.1, 0.5, 0.1)),
            glyph("/path", line(0.1, 0.2, 0.3)),
        ];
        let links = text_links(&glyphs);
        assert_eq!(links.len(), 2, "got {links:?}");
        let target = LinkTarget::Uri("https://example.com/long//path".to_string());
        assert_eq!(links[0].target, target);
        assert_eq!(links[1].target, target);
        // Each line points at its own slice of the page.
        assert!((links[0].rect.top_left_y - 0.1).abs() < 0.001);
        assert!((links[1].rect.top_left_y - 0.3).abs() < 0.001);
    }

    #[test]
    fn annotation_links_win_over_text_detection() {
        let pdf = Pdf::new(pdf_with_links()).unwrap();
        // The URL sits inside the first annotation's rectangle
        // (x 0.1..0.6, y 0.1..1/6 in normalized coordinates).
        let inside = vec![glyph("https://example.com/a", line(0.2, 0.5, 0.12))];
        let links = page_links(&pdf, 0, &inside);
        assert_eq!(links.len(), 2, "got {links:?}");

        // Partially overlapping counts as covered: the annotation already
        // makes that area clickable, even though its center lies outside.
        let partial = vec![glyph("https://example.com/c", line(0.55, 0.75, 0.12))];
        let links = page_links(&pdf, 0, &partial);
        assert_eq!(links.len(), 2, "got {links:?}");

        // Below it, the same URL is not covered, so it is added.
        let outside = vec![glyph("https://example.com/b", line(0.2, 0.5, 0.8))];
        let links = page_links(&pdf, 0, &outside);
        assert_eq!(links.len(), 3, "got {links:?}");
        assert_eq!(
            links[2].target,
            LinkTarget::Uri("https://example.com/b".to_string())
        );
    }
}
