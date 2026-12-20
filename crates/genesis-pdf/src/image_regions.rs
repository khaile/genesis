//! Which parts of a page are images, so a themed render can leave them in
//! their printed colors.
//!
//! The page content stream is walked with the same graphics state the
//! renderer uses, so every image placement is known without rasterizing the
//! page a second time. Clip paths and optional-content visibility are not
//! followed: a clipped or hidden image protects its whole placement, which
//! over-protects slightly but never tones part of an image.

use hayro::{
    hayro_interpret::RectExt as _,
    hayro_syntax::{
        Pdf,
        content::{TypedIter, ops::TypedInstruction},
        object::{Dict, Name, dict::keys::*},
        page::Resources,
    },
    kurbo::{Affine, Rect},
};

/// Deepest Form XObject nesting that is followed. Documents rarely nest
/// forms deeply, and a limit keeps a cyclic one from recursing forever.
const MAX_FORM_DEPTH: u32 = 12;

/// Share of the page an image may cover before it is treated as the page
/// itself (a scan) rather than as a figure placed on it.
const PAGE_IMAGE_SHARE: f64 = 0.9;

/// The unit square PDF paints an image into, in user space.
const UNIT_SQUARE: Rect = Rect::new(0.0, 0.0, 1.0, 1.0);

/// Regions of `page_index` covered by images that should keep their printed
/// colors, in PDF user space.
///
/// A region covering nearly the whole page is a scan of the page itself, not
/// a figure on it, so it is left out: the theme should tone it like text.
pub(crate) fn protected_regions(pdf: &Pdf, page_index: u32) -> Vec<Rect> {
    let pages = pdf.pages();
    let Some(page) = pages.get(page_index as usize) else {
        return Vec::new();
    };
    let page_box = page.intersected_crop_box().to_kurbo();
    let page_area = page_box.width() * page_box.height();
    let mut regions = Vec::new();
    scan(
        page.typed_operations(),
        page.resources(),
        Affine::IDENTITY,
        &mut regions,
        0,
    );
    regions.retain(|region| region.width() * region.height() < page_area * PAGE_IMAGE_SHARE);
    regions
}

/// Walk `ops`, recording the device-independent area of every image drawn,
/// and recursing into Form XObjects.
fn scan<'a>(
    mut ops: TypedIter<'a>,
    resources: &Resources<'a>,
    mut ctm: Affine,
    regions: &mut Vec<Rect>,
    depth: u32,
) {
    if depth > MAX_FORM_DEPTH {
        return;
    }
    let mut saved = Vec::new();
    while let Some(op) = ops.next() {
        match op {
            TypedInstruction::SaveState(_) => saved.push(ctm),
            TypedInstruction::RestoreState(_) => {
                if let Some(state) = saved.pop() {
                    ctm = state;
                }
            }
            TypedInstruction::Transform(t) => {
                ctm *= Affine::new([
                    t.0.as_f64(),
                    t.1.as_f64(),
                    t.2.as_f64(),
                    t.3.as_f64(),
                    t.4.as_f64(),
                    t.5.as_f64(),
                ]);
            }
            TypedInstruction::XObject(x) => {
                let Some(stream) = resources.get_x_object(x.0) else {
                    continue;
                };
                let dict = stream.dict();
                match dict.get::<Name<'_>>(SUBTYPE).as_deref() {
                    Some(IMAGE) => regions.push(ctm.transform_rect_bbox(UNIT_SQUARE)),
                    Some(FORM) => {
                        let Ok(decoded) = stream.decoded_data() else {
                            continue;
                        };
                        let matrix = dict
                            .get::<[f64; 6]>(MATRIX)
                            .map(Affine::new)
                            .unwrap_or(Affine::IDENTITY);
                        let form_resources = dict.get::<Dict<'_>>(RESOURCES).map(Resources::new);
                        scan(
                            TypedIter::new(decoded.as_ref()),
                            form_resources.as_ref().unwrap_or(resources),
                            ctm * matrix,
                            regions,
                            depth + 1,
                        );
                    }
                    _ => {}
                }
            }
            TypedInstruction::InlineImage(_) => regions.push(ctm.transform_rect_bbox(UNIT_SQUARE)),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    /// Assemble a PDF with a correct cross-reference table from raw objects.
    fn build_pdf(objects: &[String]) -> Vec<u8> {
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

    fn parse(objects: &[String]) -> Pdf {
        Pdf::new(Arc::new(build_pdf(objects))).unwrap()
    }

    /// A one-page 200x300 document with `content` and `xobjects` as the
    /// page's XObject resources. Objects start at number 5.
    fn page_pdf(content: &str, xobjects: &str, extra: &[String]) -> Pdf {
        let mut objects = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] \
                 /Resources << /XObject << {xobjects} >> >> /Contents 4 0 R >>"
            ),
            format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            ),
        ];
        objects.extend_from_slice(extra);
        parse(&objects)
    }

    fn image_object() -> String {
        "<< /Type /XObject /Subtype /Image /Width 1 /Height 1 \
         /ColorSpace /DeviceRGB /BitsPerComponent 8 /Length 3 >>\nstream\nabc\nendstream"
            .to_string()
    }

    #[test]
    fn finds_where_an_image_is_drawn() {
        let pdf = page_pdf(
            "q 100 0 0 100 10 20 cm /Im1 Do Q",
            "/Im1 5 0 R",
            &[image_object()],
        );
        assert_eq!(
            protected_regions(&pdf, 0),
            vec![Rect::new(10.0, 20.0, 110.0, 120.0)]
        );
    }

    #[test]
    fn a_whole_page_image_is_left_to_the_theme() {
        // A scanned page is the page itself, not a figure on it.
        let pdf = page_pdf(
            "q 200 0 0 300 0 0 cm /Im1 Do Q",
            "/Im1 5 0 R",
            &[image_object()],
        );
        assert!(protected_regions(&pdf, 0).is_empty());
    }

    #[test]
    fn follows_form_xobjects() {
        let form_content = "q 10 0 0 10 0 0 cm /Im2 Do Q";
        let form = format!(
            "<< /Type /XObject /Subtype /Form /BBox [0 0 200 300] \
             /Matrix [2 0 0 2 0 0] /Resources << /XObject << /Im2 6 0 R >> >> \
             /Length {} >>\nstream\n{form_content}\nendstream",
            form_content.len()
        );
        let pdf = page_pdf(
            "q 1 0 0 1 5 5 cm /Fm1 Do Q",
            "/Fm1 5 0 R",
            &[form, image_object()],
        );
        assert_eq!(
            protected_regions(&pdf, 0),
            vec![Rect::new(5.0, 5.0, 25.0, 25.0)]
        );
    }

    #[test]
    fn pages_without_images_have_no_regions() {
        let pdf = page_pdf("0 0 200 300 re f", "", &[]);
        assert!(protected_regions(&pdf, 0).is_empty());
    }
}
