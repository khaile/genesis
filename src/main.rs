use std::{borrow::Cow, path::PathBuf};

use gpui_kit::{
    App, Bounds, Menu, MenuItem, SystemMenuType, TitlebarOptions, WindowBounds, WindowOptions,
    prelude::*, px, size,
};

use genesis_core::{
    config::BucketConfig,
    db::Db,
    library::{Library, LibraryPaths},
    paths::AppPaths,
    preferences::Preferences,
};

use genesis_ui::app::{
    About, AppServices, BackToLibrary, BuildInfo, GenesisApp, OpenFile, OpenSettings, Quit,
    SyncNow, ToggleFullscreen, key_bindings,
};

mod build_info;

fn load_fonts(cx: &mut App) {
    let fonts: Vec<Cow<'static, [u8]>> = vec![
        Cow::Borrowed(include_bytes!("../assets/fonts/IBMPlexMono-Regular.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/IBMPlexMono-Medium.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/IBMPlexMono-SemiBold.ttf")),
        Cow::Borrowed(include_bytes!(
            "../assets/fonts/InstrumentSerif-Regular.ttf"
        )),
        Cow::Borrowed(include_bytes!("../assets/fonts/InstrumentSerif-Italic.ttf")),
    ];
    if let Err(error) = cx.text_system().add_fonts(fonts) {
        tracing::error!(%error, "failed to load application fonts");
    }
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let initial_pdf = std::env::args().nth(1).map(PathBuf::from);
    let (open_tx, open_rx) = tokio::sync::mpsc::unbounded_channel();
    let paths = AppPaths::discover().expect("could not set up application directories");
    let db = Db::open(&paths.db_path).expect("could not open the library database");
    let prefs = Preferences::new(db.clone());
    let config = BucketConfig::load(&prefs).unwrap_or_default();
    let library_paths = LibraryPaths::new(paths.library_dir.clone(), paths.covers_dir.clone());
    let (library, library_events) =
        Library::open(db, library_paths, config).expect("could not open the library");

    let platform = gpui_kit::application().with_assets(genesis_ui::assets::AppAssets);
    platform.on_open_urls(move |urls| {
        for url in urls {
            let _ = open_tx.send(url);
        }
    });

    platform.run(move |cx: &mut App| {
        load_fonts(cx);
        gpui_kit::init(cx);
        genesis_ui::theme::init(cx);

        let font = genesis_ui::fonts::FontConfig::load(&prefs).unwrap_or_default();
        genesis_ui::theme::set_font(font.family, font.size, cx);

        cx.bind_keys(key_bindings());

        cx.set_menus([
            Menu::new("Genesis").items([
                MenuItem::action("About Genesis", About),
                MenuItem::separator(),
                MenuItem::os_submenu("Services", SystemMenuType::Services),
                MenuItem::separator(),
                MenuItem::action("Settings…", OpenSettings),
                MenuItem::separator(),
                MenuItem::action("Quit Genesis", Quit),
            ]),
            Menu::new("File").items([
                MenuItem::action("Open PDF…", OpenFile),
                MenuItem::action("Sync Bucket", SyncNow),
            ]),
            Menu::new("View").items([
                MenuItem::action("Back to Library", BackToLibrary),
                MenuItem::separator(),
                MenuItem::action("Toggle Full Screen", ToggleFullscreen),
            ]),
        ]);

        cx.on_window_closed(|cx, _window_id| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let bounds = Bounds::centered(None, size(px(1120.), px(780.)), cx);
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Genesis".into()),
                    appears_transparent: false,
                    traffic_light_position: None,
                }),
                ..Default::default()
            },
            cx,
            move |window, cx| {
                cx.new(|cx| {
                    GenesisApp::new(
                        AppServices {
                            library,
                            prefs,
                            library_events,
                            build: BuildInfo {
                                version: build_info::VERSION,
                                commit: build_info::COMMIT,
                            },
                        },
                        initial_pdf.clone(),
                        open_rx,
                        window,
                        cx,
                    )
                })
            },
        )
        .detach_and_log_err(cx);

        cx.activate(true);
    });
}
