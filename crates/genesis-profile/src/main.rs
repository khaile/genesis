//! Before/after memory profiles for Genesis.
//!
//! Every scenario runs twice in a fresh child process: `before` freezes the
//! pre-optimization implementation (whole-file import and mount buffers,
//! buffered update download, unbounded page text cache, and copied RGBA
//! pixels), and `after` exercises the current production code. Peak resident
//! memory comes from `getrusage(RUSAGE_SELF)`, so allocator state from one
//! run cannot influence another.

use std::{
    collections::HashMap,
    env,
    fs::File,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use genesis_core::{
    config::BucketConfig,
    db::Db,
    library::{Library, LibraryEvent, LibraryPaths},
};
use genesis_pdf::{
    page_layout::PageLayout,
    pdf::{PdfRenderer, RenderOutcome},
    text_layer::{TextGlyph, extract_text},
};
use genesis_ui::profile_hooks::fetch_update_to_file;
use gpui_kit::RenderImage;
use hayro::{
    RenderCache, RenderSettings,
    hayro_interpret::{InterpreterSettings, TransformExt},
    hayro_syntax::{Pdf, page::Page},
    kurbo::Affine,
};
use image::RgbaImage;
use sha2::{Digest, Sha256};
use vello_cpu::{
    Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit, color::palette::css::WHITE,
};

/// Size of the large synthetic PDF, which is also served as the update payload.
const LARGE_BYTES: usize = 64 * 1024 * 1024;
/// Pages in the text-cache fixture.
const TEXT_PAGES: usize = 32;
/// Lines of text per page in the text-cache fixture.
const TEXT_LINES: usize = 60;
/// Characters per line in the text-cache fixture.
const TEXT_CHARS: usize = 120;
/// Render width used while walking the text-cache fixture.
const TEXT_RENDER_WIDTH: u32 = 64;
/// Render width used for the tile pixel-conversion profile.
const RENDER_WIDTH: u32 = 1600;
/// Same ceiling the updater applies to a downloaded release archive.
const MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;

/// One profile scenario.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scenario {
    Import,
    SyncMount,
    UpdateDownload,
    TextCache,
    RenderCopy,
}

impl Scenario {
    const ALL: [Self; 5] = [
        Self::Import,
        Self::SyncMount,
        Self::UpdateDownload,
        Self::TextCache,
        Self::RenderCopy,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Import => "import",
            Self::SyncMount => "sync-mount",
            Self::UpdateDownload => "update-download",
            Self::TextCache => "text-cache",
            Self::RenderCopy => "render-copy",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "import" => Some(Self::Import),
            "sync-mount" => Some(Self::SyncMount),
            "update-download" => Some(Self::UpdateDownload),
            "text-cache" => Some(Self::TextCache),
            "render-copy" => Some(Self::RenderCopy),
            _ => None,
        }
    }
}

/// Which implementation a child process runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Before,
    After,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Self::Before => "before",
            Self::After => "after",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "before" => Some(Self::Before),
            "after" => Some(Self::After),
            _ => None,
        }
    }
}

/// Metrics reported by one child process.
struct Measurement {
    peak_rss_bytes: u64,
    elapsed: Duration,
    checksum: String,
}

/// Aggregated metrics for one mode.
#[derive(Clone, Copy)]
struct Summary {
    peak_rss_bytes: u64,
    elapsed: Duration,
}

/// Run the before/after memory profiles.
///
/// With `GENESIS_PROFILE_CHILD` set, this executes one child scenario. Otherwise
/// it prepares synthetic fixtures and prints the comparison table.
fn run() -> Result<()> {
    if env::var_os("GENESIS_PROFILE_CHILD").is_some() {
        return run_child();
    }
    run_parent()
}

fn run_parent() -> Result<()> {
    let (runs, selected) = parse_args()?;
    let temp = tempfile::tempdir().context("creating profile fixture directory")?;
    let root = temp.path();
    let large_pdf = root.join("large.pdf");
    write_large_pdf(&large_pdf, LARGE_BYTES)?;

    let mount_dir = root.join("mount");
    std::fs::create_dir(&mount_dir).context("creating mount fixture")?;
    if std::fs::hard_link(&large_pdf, mount_dir.join("book.pdf")).is_err() {
        std::fs::copy(&large_pdf, mount_dir.join("book.pdf")).context("copying mount fixture")?;
    }
    write_text_pdf(&root.join("text.pdf"), TEXT_PAGES, TEXT_LINES, TEXT_CHARS)?;
    write_render_pdf(&root.join("render.pdf"))?;
    let work_root = root.join("work");
    std::fs::create_dir(&work_root).context("creating profile work directory")?;

    let server = if selected.is_none() || selected == Some(Scenario::UpdateDownload) {
        Some(HttpServer::start(&large_pdf)?)
    } else {
        None
    };
    let url = server
        .as_ref()
        .map_or_else(String::new, |server| server.url.clone());

    println!("Genesis memory profiles (peak RSS per isolated process)");
    println!(
        "  fixtures: large.pdf {:.1} MiB, text.pdf {TEXT_PAGES} pages x {} glyphs, render.pdf {RENDER_WIDTH}px wide",
        LARGE_BYTES as f64 / (1024.0 * 1024.0),
        TEXT_PAGES * TEXT_LINES * TEXT_CHARS
    );
    println!("  runs per mode: {runs}");
    println!();

    let scenarios: Vec<Scenario> = match selected {
        Some(scenario) => vec![scenario],
        None => Scenario::ALL.to_vec(),
    };
    let mut rows = Vec::new();
    for scenario in scenarios {
        let mut before = Vec::with_capacity(runs);
        let mut after = Vec::with_capacity(runs);
        for run in 0..runs {
            let before_run = spawn_child(scenario, Mode::Before, root, &work_root, run, &url)?;
            let after_run = spawn_child(scenario, Mode::After, root, &work_root, run, &url)?;
            if before_run.checksum != after_run.checksum {
                bail!(
                    "{} checksum mismatch: before={} after={}",
                    scenario.name(),
                    before_run.checksum,
                    after_run.checksum
                );
            }
            before.push(before_run);
            after.push(after_run);
        }
        rows.push((scenario, summarize(&before), summarize(&after)));
    }

    if let Some(server) = server {
        server.stop()?;
    }

    print_table(&rows);
    Ok(())
}

fn parse_args() -> Result<(usize, Option<Scenario>)> {
    let mut runs = 3usize;
    let mut selected = None;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--runs" => {
                let value = args.next().context("--runs expects a value")?;
                runs = value
                    .parse()
                    .with_context(|| format!("invalid --runs value: {value}"))?;
                if runs == 0 {
                    bail!("--runs must be at least 1");
                }
            }
            "--scenario" => {
                let value = args.next().context("--scenario expects a value")?;
                selected = Some(
                    Scenario::parse(&value).ok_or_else(|| anyhow!("unknown scenario: {value}"))?,
                );
            }
            "--help" | "-h" => {
                println!(
                    "Usage: cargo run --release -p genesis-profile -- [--runs N] [--scenario NAME]\n\
                     Scenarios: import, sync-mount, update-download, text-cache, render-copy"
                );
                std::process::exit(0);
            }
            other => bail!("unknown argument: {other}"),
        }
    }
    Ok((runs, selected))
}

fn print_table(rows: &[(Scenario, Summary, Summary)]) {
    println!(
        "{:<18} {:>11} {:>11} {:>10} {:>8} {:>11} {:>11}",
        "scenario", "before MiB", "after MiB", "saved MiB", "saved %", "before ms", "after ms"
    );
    for (scenario, before, after) in rows {
        let before_mib = mib(before.peak_rss_bytes);
        let after_mib = mib(after.peak_rss_bytes);
        let saved = before.peak_rss_bytes.saturating_sub(after.peak_rss_bytes);
        let saved_percent = if before.peak_rss_bytes == 0 {
            0.0
        } else {
            saved as f64 / before.peak_rss_bytes as f64 * 100.0
        };
        println!(
            "{:<18} {:>11.1} {:>11.1} {:>10.1} {:>7.1}% {:>11.1} {:>11.1}",
            scenario.name(),
            before_mib,
            after_mib,
            mib(saved),
            saved_percent,
            before.elapsed.as_secs_f64() * 1000.0,
            after.elapsed.as_secs_f64() * 1000.0
        );
    }
}

fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn summarize(runs: &[Measurement]) -> Summary {
    let mut rss: Vec<u64> = runs.iter().map(|run| run.peak_rss_bytes).collect();
    let mut elapsed: Vec<Duration> = runs.iter().map(|run| run.elapsed).collect();
    rss.sort_unstable();
    elapsed.sort_unstable();
    Summary {
        peak_rss_bytes: rss[rss.len() / 2],
        elapsed: elapsed[elapsed.len() / 2],
    }
}

fn spawn_child(
    scenario: Scenario,
    mode: Mode,
    root: &Path,
    work_root: &Path,
    run: usize,
    url: &str,
) -> Result<Measurement> {
    let work = work_root.join(format!("{}-{}-{run}", scenario.name(), mode.name()));
    std::fs::create_dir_all(&work).context("creating child work directory")?;
    let exe = env::current_exe().context("locating profile executable")?;
    let output = Command::new(exe)
        .env(
            "GENESIS_PROFILE_CHILD",
            format!("{}:{}", scenario.name(), mode.name()),
        )
        .env("GENESIS_PROFILE_ROOT", root)
        .env("GENESIS_PROFILE_WORK", &work)
        .env("GENESIS_PROFILE_URL", url)
        .output()
        .with_context(|| format!("spawning {} {} child", scenario.name(), mode.name()))?;
    if !output.status.success() {
        bail!(
            "{} {} child failed: {}",
            scenario.name(),
            mode.name(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_metrics(&stdout)
        .with_context(|| format!("reading {} {} metrics", scenario.name(), mode.name()))
}

fn parse_metrics(stdout: &str) -> Result<Measurement> {
    let line = stdout
        .lines()
        .rev()
        .find(|line| line.starts_with("PROFILE_METRICS "))
        .ok_or_else(|| anyhow!("child produced no PROFILE_METRICS line"))?;
    let mut peak_rss = None;
    let mut elapsed_ns = None;
    let mut checksum = None;
    for field in line.split_whitespace().skip(1) {
        let Some((key, value)) = field.split_once('=') else {
            continue;
        };
        match key {
            "peak_rss" => {
                peak_rss = Some(value.parse::<u64>().context("parsing peak_rss")?);
            }
            "elapsed_ns" => {
                elapsed_ns = Some(value.parse::<u64>().context("parsing elapsed_ns")?);
            }
            "checksum" => checksum = Some(value.to_string()),
            _ => {}
        }
    }
    Ok(Measurement {
        peak_rss_bytes: peak_rss.ok_or_else(|| anyhow!("missing peak_rss"))?,
        elapsed: Duration::from_nanos(elapsed_ns.ok_or_else(|| anyhow!("missing elapsed_ns"))?),
        checksum: checksum.ok_or_else(|| anyhow!("missing checksum"))?,
    })
}

fn run_child() -> Result<()> {
    let spec = env::var("GENESIS_PROFILE_CHILD").context("missing GENESIS_PROFILE_CHILD")?;
    let (scenario, mode) = spec.split_once(':').context("invalid child scenario")?;
    let scenario =
        Scenario::parse(scenario).ok_or_else(|| anyhow!("unknown scenario: {scenario}"))?;
    let mode = Mode::parse(mode).ok_or_else(|| anyhow!("unknown mode: {mode}"))?;
    let root = PathBuf::from(env::var_os("GENESIS_PROFILE_ROOT").context("missing fixture root")?);
    let work = PathBuf::from(env::var_os("GENESIS_PROFILE_WORK").context("missing work dir")?);
    let url = env::var("GENESIS_PROFILE_URL").unwrap_or_default();
    std::fs::create_dir_all(&work).context("creating work directory")?;

    let started = Instant::now();
    let checksum = match (scenario, mode) {
        (Scenario::Import, Mode::Before) => import_before(&root, &work)?,
        (Scenario::Import, Mode::After) => import_after(&root, &work)?,
        (Scenario::SyncMount, Mode::Before) => sync_mount_before(&root)?,
        (Scenario::SyncMount, Mode::After) => sync_mount_after(&root, &work)?,
        (Scenario::UpdateDownload, Mode::Before) => update_before(&work, &url)?,
        (Scenario::UpdateDownload, Mode::After) => update_after(&work, &url)?,
        (Scenario::TextCache, Mode::Before) => text_cache_before(&root)?,
        (Scenario::TextCache, Mode::After) => text_cache_after(&root)?,
        (Scenario::RenderCopy, Mode::Before) => render_copy_before(&root)?,
        (Scenario::RenderCopy, Mode::After) => render_copy_after(&root)?,
    };
    let elapsed = started.elapsed();
    let peak_rss = peak_rss_bytes();
    println!(
        "PROFILE_METRICS peak_rss={peak_rss} elapsed_ns={} checksum={checksum}",
        elapsed.as_nanos()
    );
    Ok(())
}

fn peak_rss_bytes() -> u64 {
    #[cfg(unix)]
    {
        // SAFETY: getrusage writes only into the provided rusage struct.
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
        let status = unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) };
        if status != 0 {
            return 0;
        }
        // SAFETY: getrusage initialised the struct on success.
        let usage = unsafe { usage.assume_init() };
        let value = u64::try_from(usage.ru_maxrss).unwrap_or(0);
        if cfg!(target_os = "macos") {
            value
        } else {
            value.saturating_mul(1024)
        }
    }
    #[cfg(not(unix))]
    {
        0
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex_digest(&Sha256::digest(bytes))
}

fn hex_digest(digest: &[u8]) -> String {
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn hash_glyphs(hasher: &mut Sha256, glyphs: &[TextGlyph]) {
    let count = u64::try_from(glyphs.len()).unwrap_or(u64::MAX);
    hasher.update(count.to_le_bytes());
    for glyph in glyphs {
        let length = u64::try_from(glyph.text.len()).unwrap_or(u64::MAX);
        hasher.update(length.to_le_bytes());
        hasher.update(glyph.text.as_bytes());
        let rect = glyph.rect;
        for value in [
            rect.top_left_x,
            rect.top_left_y,
            rect.bottom_right_x,
            rect.bottom_right_y,
        ] {
            hasher.update(value.to_bits().to_le_bytes());
        }
    }
}

// ---------------------------------------------------------------------------
// Import profile
// ---------------------------------------------------------------------------

fn import_before(root: &Path, work: &Path) -> Result<String> {
    let bytes = std::fs::read(root.join("large.pdf")).context("reading import fixture")?;
    let id = sha256_hex(&bytes);
    let size_bytes = bytes.len() as u64;
    let target = work.join(format!("{id}.pdf"));
    if !target.exists() {
        let temporary = work.join(format!(".{id}.part"));
        std::fs::write(&temporary, &bytes).context("writing import target")?;
        std::fs::rename(&temporary, &target).context("moving import target into place")?;
    }
    let page_count = Pdf::new(bytes).ok().map(|pdf| pdf.pages().len() as u32);
    Ok(format!("{id}:{size_bytes}:{page_count:?}"))
}

fn import_after(root: &Path, work: &Path) -> Result<String> {
    let library_dir = work.join("library");
    let covers_dir = work.join("covers");
    std::fs::create_dir_all(&library_dir).context("creating library fixture")?;
    std::fs::create_dir_all(&covers_dir).context("creating covers fixture")?;
    let (library, _events) = Library::open(
        Db::open_in_memory().context("opening in-memory library database")?,
        LibraryPaths::new(library_dir, covers_dir),
        BucketConfig::default(),
    )?;
    let document = library
        .import_file(&root.join("large.pdf"))
        .context("importing profile PDF")?;
    Ok(format!(
        "{}:{}:{:?}",
        document.id, document.size_bytes, document.page_count
    ))
}

// ---------------------------------------------------------------------------
// Mounted bucket sync profile
// ---------------------------------------------------------------------------

fn sync_mount_before(root: &Path) -> Result<String> {
    let bytes =
        std::fs::read(root.join("mount").join("book.pdf")).context("reading mounted object")?;
    let id = sha256_hex(&bytes);
    let size_bytes = bytes.len() as u64;
    let page_count = Pdf::new(bytes).ok().map(|pdf| pdf.pages().len() as u32);
    Ok(format!("{id}:{size_bytes}:{page_count:?}"))
}

fn sync_mount_after(root: &Path, work: &Path) -> Result<String> {
    let library_dir = work.join("library");
    let covers_dir = work.join("covers");
    std::fs::create_dir_all(&library_dir).context("creating library fixture")?;
    std::fs::create_dir_all(&covers_dir).context("creating covers fixture")?;
    let mount_dir = root.join("mount");
    let config = BucketConfig {
        mount: true,
        mount_path: mount_dir.to_string_lossy().into_owned(),
        ..BucketConfig::default()
    };
    let (library, mut events) = Library::open(
        Db::open_in_memory().context("opening in-memory library database")?,
        LibraryPaths::new(library_dir, covers_dir),
        config,
    )?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .context("creating tokio runtime")?;
    runtime.block_on(async {
        library.sync();
        loop {
            match events.next().await.context("library worker stopped")? {
                LibraryEvent::Finished(summary) => {
                    if summary.failed != 0 || summary.downloaded != 1 {
                        bail!("unexpected sync summary: {summary:?}");
                    }
                    break;
                }
                LibraryEvent::Failed(message) => bail!("sync failed: {message}"),
                _ => {}
            }
        }
        Ok::<(), anyhow::Error>(())
    })?;
    let entries = library.entries()?;
    let entry = entries
        .first()
        .ok_or_else(|| anyhow!("synced document missing from library"))?;
    Ok(format!(
        "{}:{}:{:?}",
        entry.document.id, entry.document.size_bytes, entry.document.page_count
    ))
}

// ---------------------------------------------------------------------------
// Update download profile
// ---------------------------------------------------------------------------

fn profile_http_agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(600)))
        .build();
    ureq::Agent::new_with_config(config)
}

fn update_before(work: &Path, url: &str) -> Result<String> {
    let agent = profile_http_agent();
    let mut response = agent
        .get(url)
        .call()
        .map_err(|error| anyhow!("download failed: {error}"))?;
    let total = response.body().content_length();
    let mut reader = response
        .body_mut()
        .with_config()
        .limit(MAX_DOWNLOAD_BYTES)
        .reader();
    let capacity = usize::try_from(total.unwrap_or(0)).unwrap_or(0);
    let mut bytes = Vec::with_capacity(capacity);
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let read = reader.read(&mut chunk).context("reading update download")?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
    let digest = sha256_hex(&bytes);
    let destination = work.join("update.bin");
    std::fs::write(&destination, &bytes)
        .with_context(|| format!("writing {}", destination.display()))?;
    Ok(digest)
}

fn update_after(work: &Path, url: &str) -> Result<String> {
    fetch_update_to_file(url, &work.join("update.bin")).context("streaming update download")
}

// ---------------------------------------------------------------------------
// PDF text cache profile
// ---------------------------------------------------------------------------

fn text_cache_before(root: &Path) -> Result<String> {
    let path = root.join("text.pdf");
    let file = File::open(&path).with_context(|| format!("opening {}", path.display()))?;
    // SAFETY: the profile fixture is immutable for the lifetime of the map.
    let mmap = unsafe { memmap2::Mmap::map(&file) }.context("mapping text fixture")?;
    let pdf = Pdf::new(Arc::new(mmap)).map_err(|error| anyhow!("parsing PDF: {error}"))?;
    let pages = pdf.pages();
    let page_count = pages.len();
    let interpreter_settings = InterpreterSettings::default();
    let render_settings = RenderSettings::default();
    // Pre-optimization caches: every rendered page's text and tile lifetimes.
    let mut texts: HashMap<u32, Arc<Vec<TextGlyph>>> = HashMap::new();
    let mut bitmaps: HashMap<u32, Arc<RenderImage>> = HashMap::new();
    let mut glyph_count = 0usize;
    let mut digest = Sha256::new();
    for index in 0..page_count {
        let page = pages
            .get(index)
            .ok_or_else(|| anyhow!("page {index} missing"))?;
        let glyphs = Arc::new(extract_text(page));
        glyph_count += glyphs.len();
        hash_glyphs(&mut digest, &glyphs);
        texts.insert(index as u32, glyphs);

        let aspect = page_aspect(page)?;
        let layout = PageLayout::new(TEXT_RENDER_WIDTH, aspect);
        let span = layout
            .tile(0)
            .ok_or_else(|| anyhow!("page {index} has no tile"))?;
        let (page_width, _) = page.render_dimensions();
        let scale = TEXT_RENDER_WIDTH as f32 / page_width;
        let height = (span.bottom_px - span.top_px).ceil().max(1.0) as u16;
        let pixmap = render_page_slice(
            page,
            &RenderCache::new(),
            &interpreter_settings,
            &render_settings,
            scale,
            (TEXT_RENDER_WIDTH as u16, height),
            span.top_px,
        );
        let width = u32::from(pixmap.width());
        let height = u32::from(pixmap.height());
        let image = old_render_image_from_rgba(width, height, pixmap.data_as_u8_slice())
            .ok_or_else(|| anyhow!("invalid page pixels"))?;
        bitmaps.insert(index as u32, image);
    }
    Ok(format!(
        "{glyph_count}:{page_count}:{}",
        hex_digest(&digest.finalize())
    ))
}

fn text_cache_after(root: &Path) -> Result<String> {
    let path = root.join("text.pdf");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .context("creating tokio runtime")?;
    let (renderer, mut events) = PdfRenderer::start();
    runtime.block_on(async move {
        renderer.open("profile", path, 1);
        let page_count = loop {
            match events
                .next()
                .await
                .ok_or_else(|| anyhow!("renderer stopped"))?
            {
                RenderOutcome::Loaded { page_count, .. } => break page_count,
                RenderOutcome::Failed { message, .. } => bail!("{message}"),
                _ => {}
            }
        };
        let mut glyph_count = 0usize;
        let mut digest = Sha256::new();
        for page in 0..page_count {
            renderer.render("profile", 1, page, TEXT_RENDER_WIDTH, 0);
            loop {
                match events
                    .next()
                    .await
                    .ok_or_else(|| anyhow!("renderer stopped"))?
                {
                    RenderOutcome::Rendered {
                        page: rendered_page,
                        text,
                        ..
                    } if rendered_page == page => {
                        glyph_count += text.len();
                        hash_glyphs(&mut digest, &text);
                        break;
                    }
                    RenderOutcome::Failed { message, .. } => bail!("{message}"),
                    _ => {}
                }
            }
        }
        Ok::<String, anyhow::Error>(format!(
            "{glyph_count}:{page_count}:{}",
            hex_digest(&digest.finalize())
        ))
    })
}

// ---------------------------------------------------------------------------
// Tile pixel conversion profile
// ---------------------------------------------------------------------------

fn render_copy_before(root: &Path) -> Result<String> {
    let path = root.join("render.pdf");
    let file = File::open(&path).with_context(|| format!("opening {}", path.display()))?;
    // SAFETY: the profile fixture is immutable for the lifetime of the map.
    let mmap = unsafe { memmap2::Mmap::map(&file) }.context("mapping render fixture")?;
    let pdf = Pdf::new(Arc::new(mmap)).map_err(|error| anyhow!("parsing PDF: {error}"))?;
    let pages = pdf.pages();
    let page = pages
        .first()
        .ok_or_else(|| anyhow!("render fixture has no pages"))?;
    let aspect = page_aspect(page)?;
    let layout = PageLayout::new(RENDER_WIDTH, aspect);
    let span = layout
        .tile(0)
        .ok_or_else(|| anyhow!("render fixture has no tile"))?;
    let (page_width, _) = page.render_dimensions();
    let scale = RENDER_WIDTH as f32 / page_width;
    let height = (span.bottom_px - span.top_px).ceil().max(1.0) as u16;
    let pixmap = render_page_slice(
        page,
        &RenderCache::new(),
        &InterpreterSettings::default(),
        &RenderSettings::default(),
        scale,
        (RENDER_WIDTH as u16, height),
        span.top_px,
    );
    let width = u32::from(pixmap.width());
    let height = u32::from(pixmap.height());
    let image = old_render_image_from_rgba(width, height, pixmap.data_as_u8_slice())
        .ok_or_else(|| anyhow!("invalid page pixels"))?;
    image_description(&image)
}

fn render_copy_after(root: &Path) -> Result<String> {
    let path = root.join("render.pdf");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .context("creating tokio runtime")?;
    let (renderer, mut events) = PdfRenderer::start();
    runtime.block_on(async move {
        renderer.open("profile", path, 1);
        loop {
            match events
                .next()
                .await
                .ok_or_else(|| anyhow!("renderer stopped"))?
            {
                RenderOutcome::Loaded { .. } => break,
                RenderOutcome::Failed { message, .. } => bail!("{message}"),
                _ => {}
            }
        }
        renderer.render("profile", 1, 0, RENDER_WIDTH, 0);
        loop {
            match events
                .next()
                .await
                .ok_or_else(|| anyhow!("renderer stopped"))?
            {
                RenderOutcome::Rendered { page: 0, tile, .. } => {
                    return image_description(&tile.image);
                }
                RenderOutcome::Failed { message, .. } => bail!("{message}"),
                _ => {}
            }
        }
    })
}

fn image_description(image: &RenderImage) -> Result<String> {
    let size = image.size(0);
    let width = u32::from(size.width);
    let height = u32::from(size.height);
    let pixels = image
        .as_bytes(0)
        .ok_or_else(|| anyhow!("rendered image has no pixels"))?;
    Ok(format!("{width}x{height}:{}", sha256_hex(pixels)))
}

fn page_aspect(page: &Page<'_>) -> Result<f32> {
    let (width, height) = page.render_dimensions();
    if width <= 0.0 || height <= 0.0 {
        bail!("page has an empty size");
    }
    Ok(height / width)
}

// ---------------------------------------------------------------------------
// Pre-optimization pixel helpers (frozen from commit 295e9c0)
// ---------------------------------------------------------------------------

fn render_page_slice<'a>(
    page: &'a Page<'a>,
    cache: &RenderCache<'a>,
    interpreter_settings: &InterpreterSettings,
    render_settings: &RenderSettings,
    scale: f32,
    (width, height): (u16, u16),
    top: f32,
) -> Pixmap {
    let mut ctx = RenderContext::new(width, height);
    let transform = Affine::translate((0.0, -f64::from(top)))
        * Affine::scale(f64::from(scale))
        * page.initial_transform(true).to_kurbo();
    hayro::render_into(
        page,
        cache,
        interpreter_settings,
        render_settings,
        &mut ctx,
        transform,
    );
    ctx.flush();
    let mut pixmap = Pixmap::new(ctx.width(), ctx.height());
    ctx.render_with(
        &mut pixmap,
        &mut Resources::default(),
        RasterizerSettings {
            target_init: TargetInit::Clear(WHITE),
            ..Default::default()
        },
    );
    pixmap
}

fn old_render_image_from_rgba(width: u32, height: u32, rgba: &[u8]) -> Option<Arc<RenderImage>> {
    let mut bgra = rgba.to_vec();
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let buffer = RgbaImage::from_raw(width, height, bgra)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

// ---------------------------------------------------------------------------
// Local HTTP server for the update download profile
// ---------------------------------------------------------------------------

struct HttpServer {
    url: String,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<Result<()>>>,
}

impl HttpServer {
    fn start(path: &Path) -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).context("binding profile server")?;
        listener
            .set_nonblocking(true)
            .context("configuring profile server")?;
        let address = listener
            .local_addr()
            .context("reading profile server address")?;
        let path = path.to_path_buf();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("genesis-profile-http".to_string())
            .spawn(move || -> Result<()> {
                while !stop_thread.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            if let Err(error) = serve_connection(stream, &path) {
                                eprintln!("profile HTTP server error: {error:#}");
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(2));
                        }
                        Err(error) => return Err(error).context("accepting profile request"),
                    }
                }
                Ok(())
            })
            .context("spawning profile HTTP server")?;
        Ok(Self {
            url: format!("http://{address}/payload"),
            stop,
            handle: Some(handle),
        })
    }

    fn stop(mut self) -> Result<()> {
        self.shutdown()
    }

    fn shutdown(&mut self) -> Result<()> {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            match handle.join() {
                Ok(result) => result?,
                Err(_) => bail!("profile HTTP server thread panicked"),
            }
        }
        Ok(())
    }
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

fn serve_connection(mut stream: TcpStream, path: &Path) -> Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut request = Vec::with_capacity(1024);
    let mut buffer = [0u8; 1024];
    while !request
        .windows(4)
        .any(|window| window == b"\r\n\r\n".as_slice())
    {
        let read = stream.read(&mut buffer)?;
        if read == 0 {
            return Ok(());
        }
        request.extend_from_slice(&buffer[..read]);
        if request.len() > 16 * 1024 {
            bail!("profile HTTP request too large");
        }
    }
    let length = std::fs::metadata(path)?.len();
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Length: {length}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n"
    )?;
    let mut file = File::open(path)?;
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        stream.write_all(&chunk[..read])?;
    }
    stream.flush()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Synthetic PDF fixtures
// ---------------------------------------------------------------------------

fn write_large_pdf(path: &Path, stream_bytes: usize) -> Result<()> {
    let mut file = File::create(path).with_context(|| format!("creating {}", path.display()))?;
    let mut position = 0u64;
    write_at(&mut file, &mut position, b"%PDF-1.4\n")?;
    let mut offsets = Vec::with_capacity(4);
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>",
    ];
    for (index, object) in objects.iter().enumerate() {
        offsets.push(position);
        let body = format!("{} 0 obj\n{object}\nendobj\n", index + 1);
        write_at(&mut file, &mut position, body.as_bytes())?;
    }

    offsets.push(position);
    let stream_object = format!(
        "{} 0 obj\n<< /Length {stream_bytes} >>\nstream\n",
        offsets.len()
    );
    write_at(&mut file, &mut position, stream_object.as_bytes())?;
    let chunk = [b'x'; 64 * 1024];
    let mut remaining = stream_bytes;
    while remaining > 0 {
        let take = remaining.min(chunk.len());
        write_at(&mut file, &mut position, &chunk[..take])?;
        remaining -= take;
    }
    write_at(&mut file, &mut position, b"\nendstream\nendobj\n")?;

    let xref_offset = position;
    let size = offsets.len() + 1;
    write_at(
        &mut file,
        &mut position,
        format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes(),
    )?;
    for offset in offsets {
        write_at(
            &mut file,
            &mut position,
            format!("{offset:010} 00000 n \n").as_bytes(),
        )?;
    }
    let trailer =
        format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n");
    write_at(&mut file, &mut position, trailer.as_bytes())?;
    file.flush().context("flushing large PDF fixture")?;
    Ok(())
}

fn write_at(file: &mut File, position: &mut u64, bytes: &[u8]) -> Result<()> {
    file.write_all(bytes)?;
    *position += bytes.len() as u64;
    Ok(())
}

fn write_text_pdf(path: &Path, pages: usize, lines: usize, chars: usize) -> Result<()> {
    let page_ids: Vec<String> = (0..pages)
        .map(|index| format!("{} 0 R", index + 3))
        .collect();
    let content_start = 3 + pages;
    let font_id = 3 + 2 * pages;
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        format!(
            "<< /Type /Pages /Kids [{}] /Count {pages} >>",
            page_ids.join(" ")
        ),
    ];
    for index in 0..pages {
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] \
             /Resources << /Font << /F1 {font_id} 0 R >> >> /Contents {} 0 R >>",
            content_start + index
        ));
    }
    for page in 0..pages {
        let mut content = String::new();
        for line in 0..lines {
            let y = 780 - line * 12;
            // Shift each page so a cache returning another page's text fails
            // the before/after checksum comparison.
            let character = (b'A' + ((line + page * 7) % 26) as u8) as char;
            let text = character.to_string().repeat(chars);
            content.push_str(&format!("BT /F1 7 Tf 10 {y} Td ({text}) Tj ET\n"));
        }
        objects.push(format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ));
    }
    objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string());
    write_pdf_objects(path, &objects)
}

fn write_render_pdf(path: &Path) -> Result<()> {
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 800 1600] >>".to_string(),
    ];
    write_pdf_objects(path, &objects)
}

fn write_pdf_objects(path: &Path, objects: &[String]) -> Result<()> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::with_capacity(objects.len());
    for (index, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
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
    std::fs::write(path, out).with_context(|| format!("writing {}", path.display()))
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error:#}");
        std::process::exit(1);
    }
}
