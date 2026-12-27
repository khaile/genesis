use std::{
    borrow::Cow,
    path::{Path, PathBuf},
    time::Duration,
};

use gpui_kit::{
    App, Bounds, QuitMode, TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size,
};

use mimalloc::MiMalloc;
use tokio::sync::mpsc::UnboundedReceiver;

use genesis_core::{
    brand,
    config::BucketConfig,
    db::Db,
    library::{Library, LibraryPaths},
    lock::{InstanceLock, WAIT_FOR_INSTANCE_ARG},
    paths::AppPaths,
    preferences::Preferences,
};
use genesis_ui::{
    QuitWhen,
    app::{AppServices, BuildInfo, GenesisApp, key_bindings, menus},
    appearance::ThemePreference,
    assets::AppAssets,
    fonts::FontConfig,
    i18n::{LocaleConfig, apply},
    request_quit, theme,
};

mod build_info;

/// mimalloc keeps fragmentation low and returns freed pages to the OS, which
/// keeps the resident footprint small for a process that churns through many
/// short-lived allocations while rendering and indexing PDFs.
#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

/// Purge freed pages after 400 ms instead of mimalloc's 1-second default, so
/// closing a document or finishing a render releases its memory promptly.
/// Pages recycled by active rendering are still reused from the cache.
const MIMALLOC_PURGE_DELAY_MS: std::ffi::c_long = 400;

/// A file under the repository `assets/` directory, relative to this source file.
macro_rules! asset {
    ($path:literal) => {
        include_bytes!(concat!("../../../assets/", $path))
    };
}

const FONTS: &[&[u8]] = &[
    asset!("fonts/Inter-Regular.ttf"),
    asset!("fonts/Inter-Medium.ttf"),
    asset!("fonts/Inter-SemiBold.ttf"),
    asset!("fonts/Literata-Regular.ttf"),
    asset!("fonts/Literata-Italic.ttf"),
];

/// How long a relaunched instance waits for the outgoing process to exit and
/// release the single-instance lock before giving up.
const RESTART_LOCK_WAIT: Duration = Duration::from_secs(10);

fn main() {
    mimalloc::option_set(
        mimalloc::sys::mi_option_purge_delay,
        MIMALLOC_PURGE_DELAY_MS,
    );
    let paths = AppPaths::discover().expect("could not set up application directories");
    init_tracing(&paths.data_dir);

    let args: Vec<String> = std::env::args().skip(1).collect();
    let restarting = args.iter().any(|arg| arg == WAIT_FOR_INSTANCE_ARG);
    let _instance_lock = match acquire_instance_lock(&paths.data_dir, restarting) {
        Startup::Run(lock) => lock,
        Startup::AlreadyRunning => {
            tracing::info!(
                "{} is already running; activating the existing instance",
                brand::DISPLAY_NAME
            );
            activate_running_instance();
            return;
        }
    };

    let initial_pdf = args
        .into_iter()
        .find(|arg| arg != WAIT_FOR_INSTANCE_ARG)
        .map(PathBuf::from);
    let (open_tx, open_rx) = tokio::sync::mpsc::unbounded_channel();

    let db = Db::open(&paths.db_path).expect("could not open the library database");
    let prefs = Preferences::new(db.clone());
    let config = BucketConfig::load(&prefs).unwrap_or_default();
    let library_paths = LibraryPaths::new(paths.library_dir, paths.covers_dir);
    let (library, library_events) =
        Library::open(db, library_paths, config).expect("could not open the library");

    let platform = gpui_kit::application().with_assets(AppAssets);
    platform.on_open_urls(move |urls| {
        for url in urls {
            let _ = open_tx.send(url);
        }
    });

    platform.run(move |cx| {
        init(cx, &prefs);
        let services = AppServices {
            library,
            prefs,
            library_events,
            build: BuildInfo {
                version: build_info::VERSION,
                commit: build_info::COMMIT,
            },
        };
        open_main_window(cx, services, initial_pdf, open_rx);
        cx.activate(true);
    });
}

/// The outcome of trying to become the one running instance.
enum Startup {
    /// This process may run; it holds the single-instance lock when available.
    Run(Option<InstanceLock>),
    /// Another instance already holds the lock.
    AlreadyRunning,
}

/// Take the single-instance lock, or report that another instance owns it.
///
/// A process launched by the updater waits briefly for the outgoing instance to
/// exit so a restart is not mistaken for a duplicate launch. If the lock cannot
/// be checked at all, the app still starts rather than refusing to run.
fn acquire_instance_lock(data_dir: &Path, restarting: bool) -> Startup {
    let acquired = if restarting {
        InstanceLock::acquire_within(data_dir, RESTART_LOCK_WAIT)
    } else {
        InstanceLock::try_acquire(data_dir)
    };
    match acquired {
        Ok(Some(lock)) => Startup::Run(Some(lock)),
        Ok(None) => Startup::AlreadyRunning,
        Err(error) => {
            tracing::warn!(%error, "could not take the single-instance lock; continuing without it");
            Startup::Run(None)
        }
    }
}

/// Bring the already-running copy of the app to the front when a second launch
/// is refused.
#[cfg(target_os = "macos")]
fn activate_running_instance() {
    let Some(bundle) = std::env::current_exe().ok().and_then(|exe| {
        exe.ancestors()
            .find(|path| path.extension().is_some_and(|ext| ext == "app"))
            .map(Path::to_path_buf)
    }) else {
        return;
    };
    let mut command = std::process::Command::new("open");
    command
        .arg(&bundle)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if let Err(error) = command.spawn() {
        tracing::warn!(%error, "could not activate the running instance");
    }
}

#[cfg(not(target_os = "macos"))]
fn activate_running_instance() {}

/// Log to stderr and to `genesis.log` in the data directory, so a problem can
/// be inspected after the window is gone.
fn init_tracing(data_dir: &std::path::Path) {
    use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

    let filter = tracing_subscriber::EnvFilter::builder()
        .with_default_directive(tracing_subscriber::filter::LevelFilter::INFO.into())
        .from_env_lossy();
    let stderr_layer = tracing_subscriber::fmt::layer().with_writer(std::io::stderr);
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(data_dir.join("genesis.log"))
        .ok()
        .map(std::sync::Mutex::new);

    match log {
        Some(file) => tracing_subscriber::registry()
            .with(filter)
            .with(stderr_layer)
            .with(
                tracing_subscriber::fmt::layer()
                    .with_ansi(false)
                    .with_writer(file),
            )
            .init(),
        None => tracing_subscriber::registry()
            .with(filter)
            .with(stderr_layer)
            .init(),
    }
}

/// Load the bundled fonts, apply the saved theme, and install menus and keys.
fn init(cx: &mut App, prefs: &Preferences) {
    let fonts: Vec<Cow<'static, [u8]>> = FONTS.iter().map(|font| Cow::Borrowed(*font)).collect();
    if let Err(error) = cx.text_system().add_fonts(fonts) {
        tracing::error!(%error, "failed to load application fonts");
    }

    genesis_ui::i18n::init();
    let locale = LocaleConfig::load(prefs).unwrap_or_default().locale;
    apply(locale);
    gpui_kit::init(cx);
    theme::init(cx);
    let preference = ThemePreference::load(prefs);
    theme::set_mode(preference.mode(cx.window_appearance()), cx);

    let font = FontConfig::load(prefs).unwrap_or_default();
    theme::set_font(font.family, font.size, cx);

    cx.bind_keys(key_bindings());
    cx.set_menus(menus(locale));
    // GPUI Fast's macOS platform only hooks `applicationWillTerminate:`, so
    // install an `applicationShouldTerminate:` hook that sends Dock ▸ Quit and
    // Apple `quit` events through the same quit gate as ⌘Q.
    #[cfg(target_os = "macos")]
    genesis_ui::install_macos_terminate_hook();
    // GPUI Fast quits on its own when the last window closes outside macOS.
    // Take that decision over so closing the last window goes through the
    // same quit gate as ⌘Q on every platform.
    cx.set_quit_mode(QuitMode::Explicit);
    cx.on_window_closed(|cx, _| {
        if cx.windows().is_empty() {
            quit_when_idle(cx);
        }
    })
    .detach();
}

/// Quit the app, unless an update install is running: then the request is
/// remembered and the update controller quits once the install finishes.
///
/// Native macOS terminate requests (Dock ▸ Quit, Apple events) do not reach
/// this function; `install_macos_terminate_hook` routes them through the same
/// quit gate.
fn quit_when_idle(cx: &mut App) {
    match request_quit() {
        QuitWhen::Now => cx.quit(),
        QuitWhen::AfterInstall => {
            tracing::info!("deferring quit until the update install finishes");
        }
    }
}

fn open_main_window(
    cx: &mut App,
    services: AppServices,
    initial_pdf: Option<PathBuf>,
    open_urls: UnboundedReceiver<String>,
) {
    let bounds = Bounds::centered(None, size(px(1120.), px(780.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some(brand::DISPLAY_NAME.into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    gpui_kit::open_window(options, cx, move |window, cx| {
        let app = cx.new(|cx| GenesisApp::new(services, initial_pdf, open_urls, window, cx));
        #[cfg(target_os = "macos")]
        limit_metal_drawables(window);
        #[cfg(target_os = "macos")]
        prime_accessibility(window);
        app
    })
    .detach_and_log_err(cx);
}

/// Activate the accessibility tree once the window exists. AccessKit builds it
/// lazily on the first accessibility query, and that first query gets only a
/// placeholder tree, so the system's Speak Selection (Option+Esc) would miss
/// the first selected passage. Asking the view for its children now primes the
/// tree before the user selects anything.
#[cfg(target_os = "macos")]
fn prime_accessibility(window: &gpui_kit::Window) {
    use objc2::msg_send;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return;
    };
    // SAFETY: the AppKit handle wraps a live NSView owned by the platform
    // window, and AccessKit has installed `accessibilityChildren` on it.
    unsafe {
        let view: &objc2::runtime::AnyObject = &*handle.ns_view.as_ptr().cast();
        let _: *mut objc2::runtime::AnyObject = msg_send![view, accessibilityChildren];
    }
}

/// Keep two window drawables instead of Metal's default three. The third is
/// only needed to keep presenting while two frames are still on the GPU, and
/// each one costs a full window-sized surface.
#[cfg(target_os = "macos")]
fn limit_metal_drawables(window: &gpui_kit::Window) {
    use objc2::msg_send;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return;
    };
    // SAFETY: the AppKit handle wraps a live NSView owned by the platform
    // window, and the layer is its CAMetalLayer.
    unsafe {
        let view: &objc2::runtime::AnyObject = &*handle.ns_view.as_ptr().cast();
        let layer: Option<&objc2::runtime::AnyObject> = msg_send![view, layer];
        if let Some(layer) = layer {
            let _: () = msg_send![layer, setMaximumDrawableCount: 2u64];
        }
    }
}
