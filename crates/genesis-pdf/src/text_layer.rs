//! Extracting a selectable text layer from a rendered PDF page.

use std::collections::HashMap;
use std::sync::Arc;

use hayro::hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps,
    InterpreterCache, InterpreterSettings, SoftMask,
    font::{FontQuery, Glyph, GlyphRun},
    hayro_cmap::BfString,
    hayro_syntax::page::Page,
    interpret_page,
    kurbo::{BezPath, Point, Rect},
    util::TransformExt,
};

pub use genesis_types::{PageRect, TextGlyph};

/// Collect every glyph of a page with its position.
pub fn extract_text(page: &Page<'_>) -> Vec<TextGlyph> {
    let (width, height) = page.render_dimensions();
    let mut collector = TextCollector {
        glyphs: Vec::new(),
        seen: HashMap::new(),
        width,
        height,
    };
    let cache = InterpreterCache::new();
    let transform = page.initial_transform(true).to_kurbo();
    let mut context = Context::new(
        transform,
        Rect::new(0.0, 0.0, width as f64, height as f64),
        &cache,
        page.xref(),
        interpreter_settings(),
    );
    interpret_page(page, &mut context, &mut collector);
    collector.glyphs
}

fn interpreter_settings() -> InterpreterSettings {
    InterpreterSettings {
        font_resolver: Arc::new(|query| match query {
            FontQuery::Standard(font) => Some(font.get_font_data()),
            FontQuery::Fallback(fallback) => Some(fallback.pick_standard_font().get_font_data()),
        }),
        ..Default::default()
    }
}

struct TextCollector {
    glyphs: Vec<TextGlyph>,
    /// Rects already recorded for each glyph text, so a second paint pass is
    /// recognized no matter how many glyphs came between it and the first.
    seen: HashMap<String, Vec<PageRect>>,
    width: f32,
    height: f32,
}

impl<'a> Device<'a> for TextCollector {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}

    fn push_clip_path(&mut self, _: &ClipPath) {}

    fn push_transparency_group(
        &mut self,
        _: f32,
        _: Option<SoftMask<'a>>,
        _: BlendMode,
        _: bool,
        _: bool,
    ) {
    }

    fn draw_glyph_run(&mut self, glyph_run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, _: &DrawMode) {
        for glyph in glyph_run.glyphs() {
            let Some(unicode) = glyph.as_unicode() else {
                continue;
            };
            let text = match unicode {
                BfString::Char(character) => character.to_string(),
                BfString::String(string) => string,
            };
            if text.is_empty() {
                continue;
            }
            let advance = match &**glyph {
                Glyph::Outline(outline) => outline.advance_width().unwrap_or(500.0),
                Glyph::Type3(type3) => type3.advance_width().unwrap_or(500.0),
            };
            let transform = props.transform * glyph.transform();
            let corners = [
                transform * Point::new(0.0, 0.0),
                transform * Point::new(advance as f64, 0.0),
                transform * Point::new(advance as f64, 800.0),
                transform * Point::new(0.0, 800.0),
                transform * Point::new(0.0, -200.0),
                transform * Point::new(advance as f64, -200.0),
            ];
            let mut min_x = f64::INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            for point in corners {
                min_x = min_x.min(point.x);
                min_y = min_y.min(point.y);
                max_x = max_x.max(point.x);
                max_y = max_y.max(point.y);
            }
            let width = self.width as f64;
            let height = self.height as f64;
            if width <= 0.0 || height <= 0.0 {
                continue;
            }
            let rect = PageRect::new(
                (min_x / width).clamp(0.0, 1.0) as f32,
                (min_y / height).clamp(0.0, 1.0) as f32,
                (max_x / width).clamp(0.0, 1.0) as f32,
                (max_y / height).clamp(0.0, 1.0) as f32,
            );
            if rect.bottom_right_x <= rect.top_left_x && rect.bottom_right_y <= rect.top_left_y {
                continue;
            }
            // Some PDFs paint the same text twice (fill + stroke, shadow +
            // fill). Drop every glyph already recorded at the same position,
            // not just one matching the previous glyph: a repeated run paints
            // its first glyph again after the first pass ended on its last.
            let already_recorded = self
                .seen
                .get(&text)
                .is_some_and(|rects| rects.iter().any(|earlier| earlier.approx_eq(rect, 0.0005)));
            if already_recorded {
                continue;
            }
            self.seen.entry(text.clone()).or_default().push(rect);
            self.glyphs.push(TextGlyph { text, rect });
        }
    }

    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}

    fn pop_clip(&mut self) {}

    fn pop_transparency_group(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text_flow::TextFlow;

    /// A one-page PDF with a single Helvetica text run.
    fn pdf_with_text() -> Vec<u8> {
        pdf_with_content("BT /F1 24 Tf 20 250 Td (Hello world) Tj ET")
    }

    /// A one-page PDF whose content stream is `content`.
    fn pdf_with_content(content: &str) -> Vec<u8> {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] \
             /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>"
                .to_string(),
            format!(
                "<< /Length {} >>\nstream\n{}\nendstream",
                content.len(),
                content
            ),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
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
    fn extracts_glyphs_with_positions() {
        let pdf = hayro::hayro_syntax::Pdf::new(pdf_with_text()).unwrap();
        let glyphs = extract_text(&pdf.pages()[0]);
        assert!(!glyphs.is_empty(), "expected some glyphs");
        let text: String = glyphs.iter().map(|glyph| glyph.text.as_str()).collect();
        assert!(text.contains("Hello world"), "got {text:?}");
        for glyph in &glyphs {
            assert!(glyph.rect.top_left_x >= 0.0 && glyph.rect.bottom_right_x <= 1.0);
            assert!(glyph.rect.top_left_y >= 0.0 && glyph.rect.bottom_right_y <= 1.0);
            assert!(glyph.rect.bottom_right_x >= glyph.rect.top_left_x);
            assert!(glyph.rect.bottom_right_y >= glyph.rect.top_left_y);
        }
    }

    #[test]
    fn finds_text_in_the_glyph_layer() {
        let pdf = hayro::hayro_syntax::Pdf::new(pdf_with_text()).unwrap();
        let glyphs = extract_text(&pdf.pages()[0]);
        let flow = TextFlow::new(&glyphs);
        let matches = flow.find("hello world");
        assert_eq!(matches.len(), 1);
        let (start, end) = matches[0];
        assert_eq!(flow.text(start, end), "Hello world");
    }

    /// CR-D-43: text rendered in fill+stroke mode (`2 Tr`) reaches the device
    /// twice with the same transform. Every glyph of the repeated run must
    /// collapse, not only one matching the immediately preceding glyph.
    #[test]
    fn fill_and_stroke_run_is_not_duplicated() {
        let pdf = hayro::hayro_syntax::Pdf::new(pdf_with_content(
            "BT /F1 24 Tf 2 Tr 20 250 Td (Hello world) Tj ET",
        ))
        .unwrap();
        let glyphs = extract_text(&pdf.pages()[0]);
        let text: String = glyphs.iter().map(|glyph| glyph.text.as_str()).collect();
        assert_eq!(text, "Hello world");
        assert_eq!(glyphs.len(), 11);
        assert_eq!(TextFlow::new(&glyphs).find("hello world").len(), 1);
    }

    /// CR-D-43: painting the same run again in a separate text object (shadow
    /// + fill) repeats every glyph, not just the final one.
    #[test]
    fn twice_painted_run_is_not_duplicated() {
        let content = concat!(
            "BT /F1 24 Tf 20 250 Td (Hello world) Tj ET\n",
            "BT /F1 24 Tf 20 250 Td (Hello world) Tj ET"
        );
        let pdf = hayro::hayro_syntax::Pdf::new(pdf_with_content(content)).unwrap();
        let glyphs = extract_text(&pdf.pages()[0]);
        let text: String = glyphs.iter().map(|glyph| glyph.text.as_str()).collect();
        assert_eq!(text, "Hello world");
        assert_eq!(glyphs.len(), 11);
    }

    /// CR-D-43 control: the same text at a distinct position is a real second
    /// occurrence and must survive duplicate suppression.
    #[test]
    fn repeated_text_at_another_position_is_kept() {
        let content = concat!(
            "BT /F1 24 Tf 20 250 Td (Hello world) Tj ET\n",
            "BT /F1 24 Tf 20 200 Td (Hello world) Tj ET"
        );
        let pdf = hayro::hayro_syntax::Pdf::new(pdf_with_content(content)).unwrap();
        let glyphs = extract_text(&pdf.pages()[0]);
        assert_eq!(glyphs.len(), 22);
        assert_eq!(TextFlow::new(&glyphs).find("hello world").len(), 2);
    }

    /// CR-D-43 control: an immediately repeated single glyph was already
    /// suppressed before this fix and must stay suppressed.
    #[test]
    fn adjacent_duplicate_single_glyph_is_still_suppressed() {
        let content = concat!(
            "BT /F1 24 Tf 20 250 Td (A) Tj ET\n",
            "BT /F1 24 Tf 20 250 Td (A) Tj ET"
        );
        let pdf = hayro::hayro_syntax::Pdf::new(pdf_with_content(content)).unwrap();
        let glyphs = extract_text(&pdf.pages()[0]);
        assert_eq!(glyphs.len(), 1);
        assert_eq!(glyphs[0].text, "A");
    }
}
