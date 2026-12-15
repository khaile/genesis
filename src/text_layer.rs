//! Extracting a selectable text layer from a rendered PDF page.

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

/// One glyph placed on a page, in normalized page coordinates.
#[derive(Clone, Debug, PartialEq)]
pub struct TextGlyph {
    /// Unicode text for the glyph (may be empty or multiple characters).
    pub text: String,
    /// `[x0, y0, x1, y1]`, with `(0, 0)` at the top-left of the page and
    /// `(1, 1)` at the bottom-right.
    pub rect: [f32; 4],
}

impl TextGlyph {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.rect[0] && x <= self.rect[2] && y >= self.rect[1] && y <= self.rect[3]
    }

    pub fn center(&self) -> (f32, f32) {
        (
            (self.rect[0] + self.rect[2]) / 2.0,
            (self.rect[1] + self.rect[3]) / 2.0,
        )
    }
}

/// Collect every glyph of a page with its position.
pub fn extract_text(page: &Page<'_>) -> Vec<TextGlyph> {
    let (width, height) = page.render_dimensions();
    let mut collector = TextCollector {
        glyphs: Vec::new(),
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
            let rect = [
                (min_x / width).clamp(0.0, 1.0) as f32,
                (min_y / height).clamp(0.0, 1.0) as f32,
                (max_x / width).clamp(0.0, 1.0) as f32,
                (max_y / height).clamp(0.0, 1.0) as f32,
            ];
            if rect[2] <= rect[0] && rect[3] <= rect[1] {
                continue;
            }
            // Some PDFs paint the same text twice (shadow + fill). Drop exact
            // duplicates so copying does not repeat words.
            if let Some(previous) = self.glyphs.last()
                && previous.text == text
                && previous
                    .rect
                    .iter()
                    .zip(rect.iter())
                    .all(|(a, b)| (a - b).abs() < 0.0005)
            {
                continue;
            }
            self.glyphs.push(TextGlyph { text, rect });
        }
    }

    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}

    fn pop_clip(&mut self) {}

    fn pop_transparency_group(&mut self) {}
}

/// The text between two glyph indices, with rough line and word breaks.
/// Find `query` in the glyphs, case-insensitively, returning inclusive glyph
/// ranges. Spaces that the text layer only implies (gaps between words or
/// lines) are inserted so multi-word queries match.
pub fn find_matches(glyphs: &[TextGlyph], query: &str) -> Vec<(usize, usize)> {
    let query: Vec<char> = query
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .collect();
    if query.is_empty() {
        return Vec::new();
    }

    let mut haystack: Vec<char> = Vec::new();
    let mut glyph_of_char: Vec<usize> = Vec::new();
    let mut previous: Option<&TextGlyph> = None;
    for (index, glyph) in glyphs.iter().enumerate() {
        if let Some(previous) = previous {
            let height = (previous.rect[3] - previous.rect[1]).max(0.001);
            let line_changed = (glyph.rect[1] - previous.rect[1]).abs() > height * 0.6;
            let gap = glyph.rect[0] - previous.rect[2] > height * 0.25;
            if (line_changed || gap)
                && haystack.last() != Some(&' ')
                && !glyph.text.starts_with(char::is_whitespace)
            {
                haystack.push(' ');
                glyph_of_char.push(index.saturating_sub(1));
            }
        }
        for ch in glyph.text.chars() {
            if ch.is_whitespace() {
                if haystack.last() != Some(&' ') {
                    haystack.push(' ');
                    glyph_of_char.push(index);
                }
            } else {
                for lower in ch.to_lowercase() {
                    haystack.push(lower);
                    glyph_of_char.push(index);
                }
            }
        }
        previous = Some(glyph);
    }

    let mut matches = Vec::new();
    let mut index = 0;
    while index + query.len() <= haystack.len() {
        if haystack[index..index + query.len()] == query[..] {
            matches.push((glyph_of_char[index], glyph_of_char[index + query.len() - 1]));
            index += query.len();
        } else {
            index += 1;
        }
    }
    matches
}

pub fn selection_text(glyphs: &[TextGlyph], start: usize, end: usize) -> String {
    let (start, end) = if start <= end {
        (start, end)
    } else {
        (end, start)
    };
    let end = end.min(glyphs.len().saturating_sub(1));
    if glyphs.is_empty() || start > end {
        return String::new();
    }

    let mut out = String::new();
    let mut previous: Option<&TextGlyph> = None;
    for glyph in &glyphs[start..=end] {
        if let Some(previous) = previous {
            let previous_height = (previous.rect[3] - previous.rect[1]).max(0.001);
            let line_changed = (glyph.rect[1] - previous.rect[1]).abs() > previous_height * 0.6;
            if line_changed {
                if !out.ends_with('\n') {
                    out.push('\n');
                }
            } else if glyph.rect[0] - previous.rect[2] > previous_height * 0.25
                && !out.ends_with(' ')
                && !glyph.text.starts_with(' ')
            {
                out.push(' ');
            }
        }
        out.push_str(&glyph.text);
        previous = Some(glyph);
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A one-page PDF with a Helvetica text run.
    fn pdf_with_text() -> Vec<u8> {
        let content = "BT /F1 24 Tf 20 250 Td (Hello world) Tj ET";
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
            assert!(glyph.rect[0] >= 0.0 && glyph.rect[2] <= 1.0);
            assert!(glyph.rect[1] >= 0.0 && glyph.rect[3] <= 1.0);
            assert!(glyph.rect[2] >= glyph.rect[0]);
            assert!(glyph.rect[3] >= glyph.rect[1]);
        }
    }

    fn glyph(text: &str, x: f32) -> TextGlyph {
        TextGlyph {
            text: text.to_string(),
            rect: [x, 0.1, x + 0.05, 0.12],
        }
    }

    #[test]
    fn finds_matches_across_implied_spaces() {
        let glyphs = vec![glyph("Hello", 0.1), glyph("World", 0.2)];
        assert_eq!(find_matches(&glyphs, "hello world"), vec![(0, 1)]);
        assert_eq!(find_matches(&glyphs, "WORLD"), vec![(1, 1)]);
        assert!(find_matches(&glyphs, "goodbye").is_empty());
        assert!(find_matches(&glyphs, "   ").is_empty());
    }

    #[test]
    fn finds_text_in_the_glyph_layer() {
        let pdf = hayro::hayro_syntax::Pdf::new(pdf_with_text()).unwrap();
        let glyphs = extract_text(&pdf.pages()[0]);
        let matches = find_matches(&glyphs, "hello world");
        assert_eq!(matches.len(), 1);
        let (start, end) = matches[0];
        assert_eq!(selection_text(&glyphs, start, end).trim(), "Hello world");
    }

    #[test]
    fn copies_a_selection_with_spaces() {
        let glyphs = vec![
            TextGlyph {
                text: "Hel".into(),
                rect: [0.1, 0.1, 0.2, 0.12],
            },
            TextGlyph {
                text: "lo".into(),
                rect: [0.2, 0.1, 0.25, 0.12],
            },
            TextGlyph {
                text: "world".into(),
                rect: [0.4, 0.1, 0.5, 0.12],
            },
        ];
        assert_eq!(selection_text(&glyphs, 0, 2), "Hello world");
        assert_eq!(selection_text(&glyphs, 2, 0), "Hello world");
    }
}
