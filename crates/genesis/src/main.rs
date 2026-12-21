use std::{borrow::Cow, path::PathBuf};

use gpui_kit::{App, Bounds, TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size};
use tokio::sync::mpsc::UnboundedReceiver;

use genesis_core::{
    brand,
    config::BucketConfig,
    db::Db,
    library::{Library, LibraryPaths},
    paths::AppPaths,
    preferences::Preferences,
};
use genesis_ui::{
    app::{AppServices, BuildInfo, GenesisApp, key_bindings, menus},
    appearance::ThemePreference,
    assets::AppAssets,
    fonts::FontConfig,
    i18n::{LocaleConfig, apply},
    theme,
};

mod build_info;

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

fn main() {
    let paths = AppPaths::discover().expect("could not set up application directories");
    init_tracing(&paths.data_dir);

    let initial_pdf = std::env::args().nth(1).map(PathBuf::from);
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
    cx.on_window_closed(|cx, _| {
        if cx.windows().is_empty() {
            cx.quit();
        }
    })
    .detach();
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
        cx.new(|cx| GenesisApp::new(services, initial_pdf, open_urls, window, cx))
    })
    .detach_and_log_err(cx);
}
