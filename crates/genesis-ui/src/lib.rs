#![warn(missing_docs)]

//! The Genesis application layer: views, theme, and shared UI state.
//!
//! This crate composes `genesis-core` (documents and library state) and
//! `genesis-pdf` (rendering and text) into the Rune app. The binary stays at
//! the workspace root and only wires services together.

pub mod app;
pub mod appearance;
pub mod assets;
pub mod components;
pub mod fonts;
pub mod i18n;
mod library_view;
pub mod theme;
mod update;
pub mod views;

pub use app::{AppServices, BuildInfo, GenesisApp};

use std::path::PathBuf;

use genesis_core::{
    config::BucketConfig,
    db::Db,
    library::{Library, LibraryPaths},
    paths::AppPaths,
    preferences::Preferences,
};
use rune::{App, AppSpec, MenuItem};

/// The bundled typefaces, replacing Rune's default Inter.
static FONTS: &[&[u8]] = &[
    include_bytes!("../../../assets/fonts/Inter-Regular.ttf"),
    include_bytes!("../../../assets/fonts/Inter-Medium.ttf"),
    include_bytes!("../../../assets/fonts/Inter-SemiBold.ttf"),
    include_bytes!("../../../assets/fonts/Literata-Regular.ttf"),
    include_bytes!("../../../assets/fonts/Literata-Italic.ttf"),
];

/// Open the app's services and run the Genesis window.
pub fn run(initial_pdf: Option<PathBuf>, build: BuildInfo) {
    let paths = AppPaths::discover().expect("could not set up application directories");
    let db = Db::open(&paths.db_path).expect("could not open the library database");
    let prefs = Preferences::new(db.clone());
    let config = BucketConfig::load(&prefs).unwrap_or_default();
    let library_paths = LibraryPaths::new(paths.library_dir.clone(), paths.covers_dir.clone());
    let (library, library_events) =
        Library::open(db, library_paths, config).expect("could not open the library");
    let services = AppServices {
        library,
        prefs,
        library_events,
        build,
    };

    let spec = AppSpec::<GenesisApp> {
        fonts: FONTS,
        families: (theme::SANS, theme::SANS),
        poll: Some(app::poll),
        on_key: Some(app::on_key),
        ..AppSpec::without_init("Genesis", (1120.0, 780.0), views::view)
    };
    let mut app = App::new(spec);
    let handle = app.handle();
    app = app.on_key_capture(app::on_key_capture);
    app = app.init(move || GenesisApp::new(services, handle, initial_pdf));
    for item in menu_items() {
        app = app.menu_item(item);
    }
    app = app.on_open_files(|state: &mut GenesisApp, paths: &[PathBuf], tx| {
        state.import_paths(paths.to_vec(), tx)
    });
    app.run();
}

/// The native menu bar.
fn menu_items() -> Vec<MenuItem<GenesisApp>> {
    let shortcut = |chord: &str| chord.parse().expect("valid menu shortcut");
    vec![
        MenuItem::about("About Genesis", |app: &mut GenesisApp, _| app.show_about()).id("about"),
        MenuItem::new("Check for Updates…", |app: &mut GenesisApp, tx| {
            app.show_about();
            app.check_for_updates(tx);
        })
        .id("check-for-updates")
        .menu("Genesis"),
        MenuItem::new("Settings…", |app: &mut GenesisApp, tx| {
            app.open_settings(tx)
        })
        .id("settings")
        .menu("Genesis")
        .key_equivalent(shortcut("cmd+,")),
        MenuItem::new("Quit Genesis", |_: &mut GenesisApp, tx| tx.quit())
            .id("quit")
            .menu("Genesis")
            .key_equivalent(shortcut("cmd+q")),
        MenuItem::new("Open PDF…", |app: &mut GenesisApp, tx| app.pick_pdf(tx))
            .id("open-pdf")
            .menu("File")
            .key_equivalent(shortcut("cmd+o")),
        MenuItem::new("Sync Bucket", |app: &mut GenesisApp, tx| app.start_sync(tx))
            .id("sync")
            .menu("File")
            .key_equivalent(shortcut("cmd+s")),
        MenuItem::new("Explain Selection", |app: &mut GenesisApp, tx| {
            app.explain_selection(tx)
        })
        .id("explain")
        .menu("View")
        .key_equivalent(shortcut("shift+cmd+e")),
        MenuItem::new("Back to Library", |app: &mut GenesisApp, tx| {
            app.back_to_library(tx)
        })
        .id("back")
        .menu("View"),
        MenuItem::new("Toggle Full Screen", |_: &mut GenesisApp, tx| {
            tx.toggle_full_screen()
        })
        .id("fullscreen")
        .menu("View")
        .key_equivalent(shortcut("ctrl+cmd+f")),
    ]
}
