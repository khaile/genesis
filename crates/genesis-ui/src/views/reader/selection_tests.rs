//! Regression tests for CR-D-54: a drag selection must extend across the
//! boundaries of a tiled page, not stall at the tile that holds its anchor.
//!
//! The page is painted as one `selectable_page` per tile and every tile
//! registers the same window-level mouse handlers. These tests build the
//! real app, load the reader state a tall page produces, stack the tiles
//! exactly as `render_reader` does, and drag with native GPUI mouse events.

use std::path::PathBuf;
use std::sync::Arc;

use genesis_core::{
    config::BucketConfig,
    db::{AnnotationStyle, Db, HighlightColor},
    library::{Library, LibraryPaths},
    preferences::Preferences,
};
use genesis_pdf::page_layout::PageLayout;
use genesis_pdf::text_layer::{PageRect, TextGlyph};
use gpui_kit::{
    Context, Entity, Pixels, Point, Render, RenderImage, TestAppContext, VisualTestContext, Window,
    div, point, prelude::*, px, test::TestWindowExt as _,
};
use image::{Frame, RgbaImage};

use super::page::{PageMarks, TileSpan, selectable_page};
use crate::app::{AppServices, BuildInfo, GenesisApp, PageSize, Selection};

/// Width of the page on screen in these tests, in logical pixels.
const DISPLAY_WIDTH: f32 = 300.0;
/// Height of the page on screen in these tests.
const DISPLAY_HEIGHT: f32 = 1000.0;

/// A scratch directory tree for one test, removed on drop.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("genesis-cross-tile-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("library")).unwrap();
        std::fs::create_dir_all(root.join("covers")).unwrap();
        Self { root }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// The layout the reader builds for a tall page at a 3200px render width,
/// the page the bug report cites (`PageLayout::new(3200, 15.0)`).
fn tall_layout() -> PageLayout {
    PageLayout::new(3200, 15.0)
}

/// 100 one-line glyphs spread evenly down the page: glyph `k` is centred at
/// page fraction `(k + 0.5) / 100`, the shape of a real text layer.
fn make_glyphs() -> Arc<Vec<TextGlyph>> {
    Arc::new(
        (0..100)
            .map(|k| {
                let center = (k as f32 + 0.5) / 100.0;
                TextGlyph {
                    text: format!("g{k}"),
                    rect: PageRect::new(0.1, center - 0.004, 0.9, center + 0.004),
                }
            })
            .collect(),
    )
}

/// A tiny opaque image: the page bitmap is irrelevant to selection, but the
/// canvas needs one to paint.
fn make_image() -> Arc<RenderImage> {
    let buffer = RgbaImage::from_pixel(1, 1, image::Rgba([255, 255, 255, 255]));
    Arc::new(RenderImage::new(vec![Frame::new(buffer)]))
}

/// The window root: the whole page, one `selectable_page` per tile, exactly
/// as `render_reader` stacks them for a multi-tile page.
struct PageHarness {
    app: Entity<GenesisApp>,
    glyphs: Arc<Vec<TextGlyph>>,
    image: Arc<RenderImage>,
}

impl Render for PageHarness {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let layout = tall_layout();
        let mut column = div().flex().flex_col();
        for (top, bottom) in layout.spans() {
            let tile_height = (DISPLAY_HEIGHT * (bottom - top)).max(1.0);
            column = column.child(selectable_page(
                self.image.clone(),
                DISPLAY_WIDTH,
                tile_height,
                self.glyphs.clone(),
                PageMarks::default(),
                TileSpan::new(top, bottom),
                self.app.clone(),
            ));
        }
        column
    }
}

/// The real app with a tall page's reader state loaded and its tiles painted.
struct Fixture {
    app: Entity<GenesisApp>,
    library: Library,
    document_id: String,
    glyphs: Arc<Vec<TextGlyph>>,
    /// The page's tile spans in page fractions, top to bottom.
    spans: Vec<(f32, f32)>,
    vcx: VisualTestContext,
    _scratch: Scratch,
}

impl Fixture {
    /// Build the app, import a document, open it, and load the state
    /// `request_page_render` produces for the tall page: the multi-tile
    /// layout, its display size, the text layer, and one rendered tile per
    /// span.
    fn open(cx: &mut TestAppContext, name: &str) -> Self {
        // The app starts its PDF, thumbnail and LLM workers on their own
        // threads; let their wake-ups reach the test executor (Linux CI).
        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        cx.update(crate::theme::init);

        let scratch = Scratch::new(name);
        let db = Db::open_in_memory().unwrap();
        let (library, library_events) = Library::open(
            db.clone(),
            LibraryPaths::new(scratch.root.join("library"), scratch.root.join("covers")),
            BucketConfig::default(),
        )
        .unwrap();
        let prefs = Preferences::new(db);
        // Import a placeholder file: it only has to exist as a document row
        // (so highlights can be stored); its bytes never get rendered because
        // the test loads the page state itself.
        let pdf = scratch.root.join("tall.pdf");
        std::fs::write(&pdf, b"%PDF-1.4\n% CR-D-54 placeholder\n").unwrap();
        let document = library.import_file(&pdf).unwrap();
        let document_id = document.id.clone();
        let (_url_tx, url_rx) = tokio::sync::mpsc::unbounded_channel();

        let glyphs = make_glyphs();
        let image = make_image();
        let harness_glyphs = glyphs.clone();
        let harness_image = image.clone();
        let (harness, vcx) = cx.add_window_view(|window, cx| {
            let app = cx.new(|cx| {
                GenesisApp::new(
                    AppServices {
                        library: library.clone(),
                        prefs,
                        library_events,
                        build: BuildInfo {
                            version: "0.0.0",
                            commit: "cr-d54",
                        },
                    },
                    None,
                    url_rx,
                    window,
                    cx,
                )
            });
            app.update(cx, |app, cx| app.open_document(document, window, cx));
            PageHarness {
                app,
                glyphs: harness_glyphs,
                image: harness_image,
            }
        });
        let mut vcx = vcx.clone();
        let app = harness.read_with(&vcx, |harness, _| harness.app.clone());
        let spans: Vec<(f32, f32)> = tall_layout().spans().collect();
        assert!(
            spans.len() >= 3,
            "the tall layout must split into several tiles, got {}",
            spans.len()
        );
        let tiles = (0..spans.len()).map(|_| Some(image.clone())).collect();
        app.update(&mut vcx, |app, _| {
            let reader = app.reader.as_mut().expect("a document is open");
            reader.layout = tall_layout();
            reader.display = PageSize {
                width: DISPLAY_WIDTH,
                height: DISPLAY_HEIGHT,
            };
            reader.page_aspect = 15.0;
            reader.text = glyphs.clone();
            reader.tiles = tiles;
            reader.loading = false;
            reader.error = None;
        });
        Self {
            app,
            library,
            document_id,
            glyphs,
            spans,
            vcx,
            _scratch: scratch,
        }
    }

    fn selection(&self) -> Option<Selection> {
        self.app.read_with(&self.vcx, |app, _| {
            app.reader.as_ref().and_then(|reader| reader.selection)
        })
    }
}

/// Every glyph whose centre lies inside the tile `span` (top, bottom).
fn glyphs_in_span(glyphs: &[TextGlyph], span: (f32, f32)) -> Vec<usize> {
    glyphs
        .iter()
        .enumerate()
        .filter(|(_, glyph)| {
            let (_, center) = glyph.center();
            center > span.0 && center < span.1
        })
        .map(|(index, _)| index)
        .collect()
}

/// The window position of a glyph's centre; the page starts at the window
/// origin in the harness.
fn glyph_point(glyphs: &[TextGlyph], index: usize) -> Point<Pixels> {
    let (x, y) = glyphs[index].center();
    point(px(x * DISPLAY_WIDTH), px(y * DISPLAY_HEIGHT))
}

/// Drag the selection from one glyph to another with real mouse events.
fn drag(fixture: &mut Fixture, from: usize, to: usize) {
    let from = glyph_point(&fixture.glyphs, from);
    let to = glyph_point(&fixture.glyphs, to);
    fixture.vcx.update(|window, cx| window.drag(from, to, cx));
}

/// The glyphs in the middle of each of the page's first tiles.
fn tile_glyphs(fixture: &Fixture, tile: usize) -> Vec<usize> {
    let glyphs = glyphs_in_span(&fixture.glyphs, fixture.spans[tile]);
    assert!(
        !glyphs.is_empty(),
        "tile {tile} spans {:?} and holds no glyph centre",
        fixture.spans[tile]
    );
    glyphs
}

/// CR-D-54: the head follows the pointer into the next tile (and beyond),
/// instead of stalling at the anchor tile's boundary.
#[gpui_kit::test]
fn dragging_into_a_neighbouring_tile_extends_the_selection(cx: &mut TestAppContext) {
    let mut fixture = Fixture::open(cx, "neighbour");
    let first_tile = tile_glyphs(&fixture, 0);
    let second_tile = tile_glyphs(&fixture, 1);
    let third_tile = tile_glyphs(&fixture, 2);
    let anchor = first_tile[0];
    let inside = *first_tile.last().unwrap();
    let next = second_tile[second_tile.len() / 2];
    let farther = third_tile[third_tile.len() / 2];

    // Control: the drag plumbing works inside the anchor tile.
    drag(&mut fixture, anchor, inside);
    assert_eq!(
        fixture.selection().map(|s| (s.anchor, s.head)),
        Some((anchor, inside)),
        "a drag inside the anchor tile extends the selection"
    );

    // Dragging into tile 1 moves the head to the glyph under the pointer.
    drag(&mut fixture, anchor, next);
    assert_eq!(
        fixture.selection().map(|s| (s.anchor, s.head)),
        Some((anchor, next)),
        "the head follows the pointer across the tile boundary"
    );

    // Dragging on into tile 2 keeps following it.
    drag(&mut fixture, anchor, farther);
    assert_eq!(
        fixture.selection().map(|s| (s.anchor, s.head)),
        Some((anchor, farther)),
        "the head follows the pointer across more than one boundary"
    );
}

/// Dragging upward from an anchor in a later tile selects back into the
/// earlier tile just the same.
#[gpui_kit::test]
fn dragging_back_into_the_anchor_tile_extends_the_selection(cx: &mut TestAppContext) {
    let mut fixture = Fixture::open(cx, "reverse");
    let first_tile = tile_glyphs(&fixture, 0);
    let second_tile = tile_glyphs(&fixture, 1);
    let anchor = second_tile[second_tile.len() / 2];
    let target = first_tile[first_tile.len() / 2];

    drag(&mut fixture, anchor, target);
    let selection = fixture.selection().expect("the drag made a selection");
    assert_eq!(selection.anchor, anchor);
    assert_eq!(selection.head, target);
    assert_eq!(selection.range(), (target, anchor));
}

/// The actions that consume a selection (copy, highlight) act on the whole
/// passage dragged over, not just the part inside the anchor tile.
#[gpui_kit::test]
fn copy_and_highlight_cover_a_selection_that_spans_tiles(cx: &mut TestAppContext) {
    let mut fixture = Fixture::open(cx, "consume");
    let first_tile = tile_glyphs(&fixture, 0);
    let second_tile = tile_glyphs(&fixture, 1);
    let anchor = first_tile[0];
    let target = second_tile[second_tile.len() / 2];

    drag(&mut fixture, anchor, target);
    let selection = fixture.selection().expect("the drag made a selection");
    assert_eq!(selection.range(), (anchor, target));

    fixture
        .app
        .update(&mut fixture.vcx, |app, cx| app.copy_selection(cx));
    let copied = fixture
        .vcx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default();
    let expected = (anchor..=target)
        .map(|index| fixture.glyphs[index].text.clone())
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        copied, expected,
        "copy includes the glyphs in the other tiles"
    );

    fixture.app.update(&mut fixture.vcx, |app, cx| {
        app.toggle_highlight(HighlightColor::Yellow, cx)
    });
    let highlights = fixture.library.highlights(&fixture.document_id).unwrap();
    assert_eq!(highlights.len(), 1, "one highlight covers the selection");
    assert_eq!(highlights[0].start, anchor);
    assert_eq!(highlights[0].end, target);
    assert_eq!(highlights[0].color, HighlightColor::Yellow);
    assert_eq!(highlights[0].style, AnnotationStyle::Highlight);
    assert_eq!(highlights[0].text, expected);
}

/// Dragging past the top or bottom of the page clamps the head to the first
/// or last glyph, as the single-page gesture did before the page was tiled.
#[gpui_kit::test]
fn dragging_past_the_page_edge_selects_to_that_edge(cx: &mut TestAppContext) {
    let mut fixture = Fixture::open(cx, "edges");
    let first_tile = tile_glyphs(&fixture, 0);
    let last_tile = tile_glyphs(&fixture, fixture.spans.len() - 1);
    let first = first_tile[0];
    let last = *last_tile.last().unwrap();
    assert_eq!(first, 0);
    assert_eq!(last, fixture.glyphs.len() - 1);

    let from = glyph_point(&fixture.glyphs, first);
    let below = point(px(DISPLAY_WIDTH / 2.0), px(DISPLAY_HEIGHT + 80.0));
    fixture
        .vcx
        .update(|window, cx| window.drag(from, below, cx));
    assert_eq!(
        fixture.selection().map(|s| s.head),
        Some(last),
        "dragging below the page selects up to the last glyph"
    );

    let from = glyph_point(&fixture.glyphs, last);
    let above = point(px(DISPLAY_WIDTH / 2.0), px(-80.0));
    fixture
        .vcx
        .update(|window, cx| window.drag(from, above, cx));
    assert_eq!(
        fixture.selection().map(|s| s.head),
        Some(first),
        "dragging above the page selects back to the first glyph"
    );
}
