//! Regression tests for CR-D-46 (sync and saving must keep transient values
//! out of preferences), CR-D-45 (Test connection must not apply the form
//! it probes), and CR-D-52 (a failed settings save must not leave partial
//! writes behind or let the running app diverge from the store).

use std::{
    env,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
    time::Duration,
};

use genesis_core::{
    config::BucketConfig,
    db::Db,
    library::{Library, LibraryPaths},
    llm::LlmConfig,
    preferences::Preferences,
};
use gpui_kit::{
    AppContext, Entity, TestAppContext, VisualTestContext, component::input::InputState,
};

use crate::app::{AppServices, BuildInfo, GenesisApp, SettingsTab, StatusKind};
use crate::appearance::ThemePreference;
use crate::fonts::FontConfig;
use crate::update::{load_auto_update, save_auto_update};

/// Environment variables are process-global; the tests here take this lock so
/// none of them reads or writes the environment while another mutates it.
static ENV_LOCK: Mutex<()> = Mutex::new(());

pub(super) fn env_lock() -> MutexGuard<'static, ()> {
    ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Sets environment variables for one test and restores the previous values
/// when dropped.
struct EnvGuard {
    saved: Vec<(&'static str, Option<String>)>,
}

impl EnvGuard {
    fn set(vars: &[(&'static str, &str)]) -> Self {
        let saved = vars
            .iter()
            .map(|(name, _)| (*name, env::var(name).ok()))
            .collect();
        for (name, value) in vars {
            // SAFETY: every test in this module holds ENV_LOCK while it
            // changes the environment, so no test thread races on it.
            unsafe { env::set_var(name, value) };
        }
        Self { saved }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (name, value) in self.saved.drain(..) {
            // SAFETY: as above; the lock is still held.
            unsafe {
                match value {
                    Some(value) => env::set_var(name, value),
                    None => env::remove_var(name),
                }
            }
        }
    }
}

/// A scratch directory tree for one test, removed on drop.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        let root = env::temp_dir().join(format!("genesis-settings-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("mount")).unwrap();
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

/// Initialise the GPUI kit, i18n and theme for one test's app context.
fn init_app(cx: &mut TestAppContext) {
    static INIT: std::sync::Once = std::sync::Once::new();
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        INIT.call_once(crate::i18n::init);
        crate::theme::init(cx);
    });
}

/// Build the real `GenesisApp` in a headless test window on top of `db`.
fn build_app(
    cx: &mut TestAppContext,
    scratch: &Scratch,
    db: Db,
) -> (Entity<GenesisApp>, Preferences, VisualTestContext) {
    let prefs = Preferences::new(db.clone());
    // What the app loads at startup: stored values plus env overrides.
    let config = BucketConfig::load(&prefs).unwrap_or_default();
    let (library, library_events) = Library::open(
        db,
        LibraryPaths::new(scratch.root.join("library"), scratch.root.join("covers")),
        config,
    )
    .unwrap();
    let (_open_tx, open_rx) = tokio::sync::mpsc::unbounded_channel();
    let (app, vcx) = cx.add_window_view(|window, cx| {
        GenesisApp::new(
            AppServices {
                library,
                prefs: prefs.clone(),
                library_events,
                build: BuildInfo {
                    version: "test",
                    commit: "test",
                },
            },
            None,
            open_rx,
            window,
            cx,
        )
    });
    let vcx = vcx.clone();
    vcx.run_until_parked();
    (app, prefs, vcx)
}

/// Build the real `GenesisApp` in a headless test window over an in-memory
/// database seeded with `stored` preferences.
fn open_app(
    cx: &mut TestAppContext,
    scratch: &Scratch,
    stored: BucketConfig,
) -> (Entity<GenesisApp>, Preferences, VisualTestContext) {
    init_app(cx);
    let db = Db::open_in_memory().unwrap();
    let prefs = Preferences::new(db.clone());
    stored.save(&prefs).unwrap();
    build_app(cx, scratch, db)
}

/// Open `db` with a fresh test window and app, as a launch would.
fn open_app_on_db(
    cx: &mut TestAppContext,
    scratch: &Scratch,
    db: Db,
) -> (Entity<GenesisApp>, Preferences, VisualTestContext) {
    init_app(cx);
    build_app(cx, scratch, db)
}

/// A minimal one-page PDF; `label` makes each file's bytes (and content id)
/// unique.
fn tiny_pdf(label: &str) -> Vec<u8> {
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>",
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
    out.extend_from_slice(label.as_bytes());
    out
}

/// CR-D-45: Test connection probes the edited Settings form without applying
/// it. Closing without saving must keep the saved bucket in effect and must
/// not stamp unscoped documents with the tested bucket's scope, so they stay
/// visible once the user saves the bucket they actually meant.
#[gpui_kit::test]
fn test_connection_does_not_apply_the_unsaved_form(cx: &mut TestAppContext) {
    let _env = env_lock();
    cx.executor().allow_parking();
    let scratch = Scratch::new("test-connection");
    let mount_a = scratch.root.join("mount-a");
    let mount_b = scratch.root.join("mount-b");
    for dir in [&mount_a, &mount_b] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(mount_b.join("remote.pdf"), tiny_pdf("remote")).unwrap();
    let stored = BucketConfig::default();
    let (app, prefs, mut vcx) = open_app(cx, &scratch, stored.clone());

    // A local-only document imported before any bucket is configured: the
    // state `assign_bucket_scopes` exists to migrate.
    let legacy_pdf = scratch.root.join("legacy.pdf");
    std::fs::write(&legacy_pdf, tiny_pdf("legacy")).unwrap();
    let legacy = app.update(&mut vcx, |app, _| {
        app.library.import_file(&legacy_pdf).unwrap()
    });
    assert_eq!(legacy.bucket, None, "no bucket is configured yet");

    // The user enables the mount toggle, points it at bucket B and clicks
    // Test connection.
    let mount_b_value = mount_b.display().to_string();
    vcx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.open_settings_tab(SettingsTab::Sync, window, cx);
            let settings = app.settings.as_mut().unwrap();
            settings.use_mount = true;
            settings.mount_path.update(cx, |input, cx| {
                input.set_value(mount_b_value.clone(), window, cx);
            });
        });
    });
    vcx.update(|_window, cx| {
        app.update(cx, |app, cx| app.test_connection(cx));
    });

    // The probe reports success for the mount folder on the form...
    let mut tested = false;
    for _ in 0..200 {
        vcx.run_until_parked();
        tested = app.update(&mut vcx, |app, _| {
            app.status.as_ref().is_some_and(|status| {
                status.kind == StatusKind::Success && status.text.contains(&mount_b_value)
            })
        });
        if tested {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        tested,
        "Test connection did not report success for the form's mount folder"
    );

    // ...without saving or applying the bucket it tested.
    assert_eq!(
        BucketConfig::from_preferences(&prefs).unwrap(),
        stored,
        "Test connection persisted the unsaved form"
    );
    app.update(&mut vcx, |app, _| {
        assert_eq!(
            app.bucket_config, stored,
            "Test connection applied the unsaved form"
        );
    });

    // Closing without saving leaves the saved (empty) bucket in effect.
    vcx.update(|window, cx| {
        app.update(cx, |app, cx| app.close_settings(window, cx));
    });
    vcx.run_until_parked();
    app.update(&mut vcx, |app, _| {
        assert!(app.settings.is_none());
        assert_eq!(app.bucket_config, stored);
    });
    assert_eq!(
        BucketConfig::from_preferences(&prefs).unwrap(),
        stored,
        "closing Settings changed the saved bucket"
    );

    // Later the user saves the bucket they actually meant, A. The library is
    // scoped to A; the legacy document must still be part of it.
    let mount_a_value = mount_a.display().to_string();
    vcx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.open_settings_tab(SettingsTab::Sync, window, cx);
            let settings = app.settings.as_mut().unwrap();
            settings.use_mount = true;
            settings.mount_path.update(cx, |input, cx| {
                input.set_value(mount_a_value.clone(), window, cx);
            });
            app.save_settings(window, cx).unwrap();
        });
    });
    vcx.run_until_parked();

    app.update(&mut vcx, |app, _| {
        assert!(app.settings.is_none(), "Save closes Settings");
        assert_eq!(
            app.bucket_config.scope_id(),
            format!("mount:{}", mount_a.display()),
            "the saved bucket A must be in effect"
        );
        let visible: Vec<String> = app
            .library
            .entries()
            .unwrap()
            .into_iter()
            .map(|entry| entry.document.id)
            .collect();
        assert!(
            visible.contains(&legacy.id),
            "the legacy document was stamped with the tested bucket's scope and hidden: {visible:?}"
        );
    });
}

/// A stored, valid mount configuration: no network is needed to sync, and
/// `validate()` passes.
fn stored_mount_config(scratch: &Scratch) -> BucketConfig {
    BucketConfig {
        namespace: "stored-ns".into(),
        bucket: "stored-bucket".into(),
        prefix: "pdfs".into(),
        mount: true,
        mount_path: scratch.root.join("mount").display().to_string(),
        access_key: "stored-key".into(),
        secret_key: "stored-secret".into(),
        auto_sync: false,
    }
}

/// Wait for the library worker to finish its sync and the app to handle the
/// final event. The worker runs on its own thread; tests that trigger a sync
/// call `allow_parking` on the test executor so its event wake-up is allowed.
fn wait_for_sync_to_finish(app: &Entity<GenesisApp>, vcx: &mut VisualTestContext) {
    for _ in 0..200 {
        vcx.run_until_parked();
        if !app.update(vcx, |app, _| app.sync_running) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("the sync did not finish");
}

/// The user opens Settings, replaces the text of the prefix field (standing in
/// for typing into it) and leaves the modal open without pressing Save.
fn edit_prefix_without_saving(app: &Entity<GenesisApp>, vcx: &mut VisualTestContext, prefix: &str) {
    let prefix = prefix.to_string();
    vcx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.open_settings_tab(SettingsTab::Sync, window, cx);
            // The same widget the view builds, holding the text the user typed.
            let edited = cx.new(|cx| InputState::new(window, cx).default_value(prefix.clone()));
            app.settings.as_mut().unwrap().prefix = edited;
        });
    });
}

#[gpui_kit::test]
fn auto_sync_tick_does_not_persist_unsaved_settings_form(cx: &mut TestAppContext) {
    let _env = env_lock();
    cx.executor().allow_parking();
    let scratch = Scratch::new("tick");
    let stored = stored_mount_config(&scratch);
    let (app, prefs, mut vcx) = open_app(cx, &scratch, stored.clone());

    edit_prefix_without_saving(&app, &mut vcx, "edited-but-never-saved");

    // The user already has auto-sync on (set here after opening Settings,
    // which reloads the config from preferences); no sync is running.
    app.update(&mut vcx, |app, _| {
        app.bucket_config.auto_sync = true;
    });

    // Five minutes pass: the periodic auto-sync tick fires while Settings is
    // open with the unsaved edit.
    vcx.executor()
        .advance_clock(Duration::from_secs(5 * 60 + 1));
    vcx.run_until_parked();
    wait_for_sync_to_finish(&app, &mut vcx);

    assert_eq!(
        BucketConfig::from_preferences(&prefs).unwrap(),
        stored,
        "an auto-sync tick persisted the unsaved Settings form"
    );
    app.update(&mut vcx, |app, _| {
        assert_eq!(
            app.bucket_config.prefix, "pdfs",
            "an auto-sync tick applied the unsaved prefix"
        );
        assert_eq!(app.bucket_config.bucket_id(), stored.bucket_id());
        assert!(app.settings.is_some(), "Settings should stay open");
    });
    vcx.update(|_window, cx| {
        app.update(cx, |app, cx| {
            let settings = app.settings.as_ref().expect("Settings is still open");
            assert_eq!(
                settings.prefix.read(cx).value().to_string(),
                "edited-but-never-saved",
                "the form should still hold the user's text"
            );
        });
    });
}

#[gpui_kit::test]
fn sync_now_in_settings_does_not_persist_unsaved_form(cx: &mut TestAppContext) {
    let _env = env_lock();
    cx.executor().allow_parking();
    let scratch = Scratch::new("form-sync");
    let stored = stored_mount_config(&scratch);
    let (app, prefs, mut vcx) = open_app(cx, &scratch, stored.clone());

    edit_prefix_without_saving(&app, &mut vcx, "edited-but-never-saved");

    // The Sync now button in Settings (and ⌘S while the modal is open).
    vcx.update(|window, cx| {
        app.update(cx, |app, cx| app.start_sync(window, cx));
    });
    wait_for_sync_to_finish(&app, &mut vcx);

    assert_eq!(
        BucketConfig::from_preferences(&prefs).unwrap(),
        stored,
        "Sync now persisted the unsaved Settings form"
    );
    app.update(&mut vcx, |app, _| {
        assert_eq!(
            app.bucket_config, stored,
            "the effective settings must stay the saved ones"
        );
    });

    // Closing without saving discards the previewed form values too.
    vcx.update(|window, cx| {
        app.update(cx, |app, cx| app.close_settings(window, cx));
    });
    vcx.run_until_parked();
    app.update(&mut vcx, |app, _| {
        assert!(app.settings.is_none());
        assert_eq!(app.bucket_config, stored);
    });
}

#[gpui_kit::test]
fn sync_now_does_not_persist_environment_overrides(cx: &mut TestAppContext) {
    let _env = env_lock();
    cx.executor().allow_parking();
    let scratch = Scratch::new("env-sync");
    let stored = stored_mount_config(&scratch);
    let _env_vars = EnvGuard::set(&[
        ("HF_BUCKET", "env-ns/env-bucket"),
        ("HF_S3_ACCESS_KEY", "env-access-key"),
        ("HF_S3_SECRET_KEY", "env-secret-key"),
    ]);
    let (app, prefs, mut vcx) = open_app(cx, &scratch, stored.clone());

    // The app loaded the environment override into its effective config.
    app.update(&mut vcx, |app, _| {
        assert_eq!(app.bucket_config.namespace, "env-ns");
        assert_eq!(app.bucket_config.access_key, "env-access-key");
    });

    // "Sync now" (cmd-s / header button) while Settings is closed.
    vcx.update(|window, cx| {
        app.update(cx, |app, cx| app.start_sync(window, cx));
    });
    wait_for_sync_to_finish(&app, &mut vcx);

    assert_eq!(
        BucketConfig::from_preferences(&prefs).unwrap(),
        stored,
        "Sync now copied environment overrides into preferences"
    );
}

#[gpui_kit::test]
fn saving_settings_does_not_copy_environment_overrides(cx: &mut TestAppContext) {
    let _env = env_lock();
    cx.executor().allow_parking();
    let scratch = Scratch::new("env-save");
    let stored = stored_mount_config(&scratch);
    let _env_vars = EnvGuard::set(&[
        ("HF_BUCKET", "env-ns/env-bucket"),
        ("HF_S3_ACCESS_KEY", "env-access-key"),
        ("HF_S3_SECRET_KEY", "env-secret-key"),
    ]);
    let (app, prefs, mut vcx) = open_app(cx, &scratch, stored.clone());

    // Settings opens showing the effective values, with the environment
    // overlaid, and the user edits the prefix and turns auto-sync on.
    edit_prefix_without_saving(&app, &mut vcx, "library");
    vcx.update(|_window, cx| {
        app.update(cx, |app, cx| {
            let settings = app.settings.as_ref().expect("Settings is open");
            assert_eq!(settings.namespace.read(cx).value().to_string(), "env-ns");
            assert_eq!(
                settings.access_key.read(cx).value().to_string(),
                "env-access-key"
            );
            app.settings.as_mut().unwrap().auto_sync = true;
        });
    });

    vcx.update(|window, cx| {
        app.update(cx, |app, cx| app.save_settings(window, cx).unwrap());
    });
    vcx.run_until_parked();

    let saved = BucketConfig::from_preferences(&prefs).unwrap();
    // Form-only fields are saved.
    assert_eq!(saved.prefix, "library");
    assert!(saved.auto_sync);
    // Environment-supplied fields keep their stored values instead of the
    // transient override.
    assert_eq!(saved.namespace, "stored-ns");
    assert_eq!(saved.bucket, "stored-bucket");
    assert_eq!(saved.access_key, "stored-key");
    assert_eq!(saved.secret_key, "stored-secret");
    assert_eq!(saved.mount_path, stored.mount_path);
    assert!(saved.mount);

    // The environment still wins at runtime after a save.
    app.update(&mut vcx, |app, _| {
        assert_eq!(app.bucket_config.namespace, "env-ns");
        assert_eq!(app.bucket_config.bucket, "env-bucket");
        assert_eq!(app.bucket_config.access_key, "env-access-key");
        assert_eq!(app.bucket_config.secret_key, "env-secret-key");
        assert_eq!(app.bucket_config.prefix, "library");
        assert!(app.settings.is_none());
    });
}

/// CR-D-60: a stored `ui.font_size` of "NaN" parses as a float and used to
/// pass through `clamp` into the window's rem size, poisoning every length.
#[gpui_kit::test]
fn opening_settings_with_a_nan_font_size_uses_the_default(cx: &mut TestAppContext) {
    let _env = env_lock();
    cx.executor().allow_parking();
    let scratch = Scratch::new("nan-font");
    let stored = stored_mount_config(&scratch);
    let (app, prefs, mut vcx) = open_app(cx, &scratch, stored);

    prefs.set("ui.font_size", "NaN").unwrap();
    vcx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.open_settings_tab(crate::app::SettingsTab::Appearance, window, cx);
        });
    });
    vcx.run_until_parked();

    app.update(&mut vcx, |app, _| {
        assert_eq!(app.font.size, crate::fonts::DEFAULT_SIZE);
        assert!(app.font.size.is_finite());
    });

    // Stepping from the recovered size moves to the next size, not NaN.
    vcx.update(|_window, cx| {
        app.update(cx, |app, cx| {
            app.change_font_size(crate::fonts::SIZE_STEP, cx);
        });
    });
    app.update(&mut vcx, |app, _| {
        assert_eq!(
            app.font.size,
            crate::fonts::DEFAULT_SIZE + crate::fonts::SIZE_STEP
        );
    });
}

/// CR-D-52: one Settings Save writes every value through a single
/// transaction. A failure after the values were staged leaves none of them
/// visible; on success they all commit together.
#[test]
fn a_settings_save_is_all_or_nothing_across_every_value() {
    use crate::appearance::ThemePreference;
    use crate::fonts::FontConfig;
    use crate::update::{load_auto_update, save_auto_update};
    use genesis_core::llm::LlmConfig;

    let dir = tempfile::tempdir().unwrap();
    let mount_dir = dir.path().join("mount");
    std::fs::create_dir_all(&mount_dir).unwrap();
    let path = dir.path().join("prefs.db");
    let prefs = Preferences::new(Db::open(&path).unwrap());

    let old_bucket = BucketConfig {
        namespace: "old-ns".into(),
        bucket: "old-bucket".into(),
        prefix: "pdfs".into(),
        mount: true,
        mount_path: mount_dir.display().to_string(),
        access_key: "old-key".into(),
        secret_key: "old-secret".into(),
        auto_sync: false,
    };
    old_bucket.save(&prefs).unwrap();
    let old_font = FontConfig {
        family: "Old".into(),
        size: 14.0,
    };
    old_font.save(&prefs).unwrap();
    ThemePreference::Light.save(&prefs).unwrap();
    let old_llm = LlmConfig {
        endpoint: "http://old".into(),
        model: "old-model".into(),
        ..Default::default()
    };
    old_llm.save(&prefs).unwrap();
    save_auto_update(&prefs, false).unwrap();

    let new_bucket = BucketConfig {
        namespace: "new-ns".into(),
        bucket: "new-bucket".into(),
        prefix: "library".into(),
        mount: true,
        mount_path: mount_dir.display().to_string(),
        access_key: "new-key".into(),
        secret_key: "new-secret".into(),
        auto_sync: true,
    };
    let new_font = FontConfig {
        family: "New".into(),
        size: 18.0,
    };
    let new_llm = LlmConfig {
        endpoint: "http://new".into(),
        model: "new-model".into(),
        api_key: "new-api".into(),
        ..Default::default()
    };

    // A failure after every value was written into the batch must leave none
    // of the new values visible.
    let result: anyhow::Result<()> = prefs.write_batch(|batch| {
        new_bucket.save(batch)?;
        new_font.save(batch)?;
        ThemePreference::Dark.save(batch)?;
        new_llm.save(batch)?;
        save_auto_update(batch, true)?;
        anyhow::bail!("simulated failure before commit")
    });
    assert!(result.is_err());
    assert_eq!(BucketConfig::from_preferences(&prefs).unwrap(), old_bucket);
    assert_eq!(FontConfig::load(&prefs).unwrap(), old_font);
    assert_eq!(ThemePreference::load(&prefs), ThemePreference::Light);
    assert_eq!(LlmConfig::load(&prefs).unwrap(), old_llm);
    assert!(!load_auto_update(&prefs));

    // And the same values commit together through the real save function.
    super::save_settings_values(
        &prefs,
        &new_bucket,
        &new_font,
        ThemePreference::Dark,
        &new_llm,
        true,
    )
    .unwrap();
    assert_eq!(BucketConfig::from_preferences(&prefs).unwrap(), new_bucket);
    assert_eq!(FontConfig::load(&prefs).unwrap(), new_font);
    assert_eq!(ThemePreference::load(&prefs), ThemePreference::Dark);
    assert_eq!(LlmConfig::load(&prefs).unwrap(), new_llm);
    assert!(load_auto_update(&prefs));
}

/// Every persisted setting one Save click can change, as the app loads it.
#[derive(Clone, Debug, PartialEq)]
struct SettingsSnapshot {
    bucket: BucketConfig,
    font: FontConfig,
    theme: ThemePreference,
    llm: LlmConfig,
    auto_update: bool,
}

impl SettingsSnapshot {
    /// Read the whole snapshot back through the same loaders the startup path
    /// and the app use.
    fn loaded(prefs: &Preferences) -> Self {
        Self {
            bucket: BucketConfig::from_preferences(prefs).unwrap(),
            font: FontConfig::load(prefs).unwrap(),
            theme: ThemePreference::load(prefs),
            llm: LlmConfig::load(prefs).unwrap(),
            auto_update: load_auto_update(prefs),
        }
    }

    /// Write every setting the way an existing install has them stored.
    fn seed(&self, prefs: &Preferences) {
        self.bucket.save(prefs).unwrap();
        self.font.save(prefs).unwrap();
        self.theme.save(prefs).unwrap();
        self.llm.save(prefs).unwrap();
        save_auto_update(prefs, self.auto_update).unwrap();
    }
}

/// A complete pre-save configuration stored in preferences.
fn stored_settings(scratch: &Scratch) -> SettingsSnapshot {
    SettingsSnapshot {
        bucket: stored_mount_config(scratch),
        font: FontConfig {
            family: "Stored Face".into(),
            size: 14.0,
        },
        theme: ThemePreference::Light,
        llm: LlmConfig {
            endpoint: "http://127.0.0.1:11434/v1".into(),
            model: "stored-model".into(),
            api_key: "stored-llm-key".into(),
            ..LlmConfig::default()
        },
        auto_update: false,
    }
}

/// The new values the user enters into Settings before clicking Save: every
/// one of them differs from [`stored_settings`].
fn changed_settings(stored: &SettingsSnapshot) -> SettingsSnapshot {
    SettingsSnapshot {
        bucket: BucketConfig {
            namespace: "changed-ns".into(),
            bucket: "changed-bucket".into(),
            prefix: "changed-prefix".into(),
            mount: false,
            mount_path: String::new(),
            access_key: "changed-access-key".into(),
            secret_key: "changed-secret-key".into(),
            auto_sync: false,
        },
        font: FontConfig {
            family: stored.font.family.clone(),
            size: 18.0,
        },
        theme: ThemePreference::Dark,
        llm: LlmConfig {
            endpoint: "http://127.0.0.1:11435/v1".into(),
            model: "changed-model".into(),
            api_key: "changed-llm-key".into(),
            ..stored.llm.clone()
        },
        auto_update: !stored.auto_update,
    }
}

/// Make writes to `key` fail inside SQLite, deterministically and regardless
/// of how the persistence layer writes the row (INSERT upsert or UPDATE).
/// The error surfaces like a storage failure mid-save.
fn inject_write_fault(db_path: &Path, key: &str) {
    let conn = rusqlite::Connection::open(db_path).unwrap();
    let key = key.replace('\'', "''");
    conn.execute_batch(&format!(
        "CREATE TRIGGER fail_settings_insert
         BEFORE INSERT ON settings
         WHEN NEW.key = '{key}'
         BEGIN SELECT RAISE(ABORT, 'SQLITE_FULL: injected write failure'); END;
         CREATE TRIGGER fail_settings_update
         BEFORE UPDATE ON settings
         WHEN NEW.key = '{key}'
         BEGIN SELECT RAISE(ABORT, 'SQLITE_FULL: injected write failure'); END;"
    ))
    .unwrap();
}

/// Remove the injected write fault, as a storage problem clearing would.
fn clear_write_fault(db_path: &Path) {
    let conn = rusqlite::Connection::open(db_path).unwrap();
    conn.execute_batch(
        "DROP TRIGGER IF EXISTS fail_settings_insert;
         DROP TRIGGER IF EXISTS fail_settings_update;",
    )
    .unwrap();
}

/// Type every changed value into an open Settings form, as the user would,
/// leaving the modal open with the edits unsaved.
fn fill_settings_form(
    app: &Entity<GenesisApp>,
    vcx: &mut VisualTestContext,
    changed: &SettingsSnapshot,
) {
    let bucket = changed.bucket.clone();
    let font = changed.font.clone();
    let theme = changed.theme;
    let llm = changed.llm.clone();
    let auto_update = changed.auto_update;
    vcx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.open_settings_tab(SettingsTab::Sync, window, cx);
            // Appearance previews apply immediately, before Save. The font
            // stepper is the real form path; it keeps the draft and the
            // applied preview in step.
            app.preview_theme(theme, window, cx);
            let font_delta = font.size - app.font.size;
            app.change_font_size(font_delta, cx);
            let settings = app.settings.as_mut().expect("Settings is open");
            settings.namespace.update(cx, |input, cx| {
                input.set_value(bucket.namespace.clone(), window, cx);
            });
            settings.bucket.update(cx, |input, cx| {
                input.set_value(bucket.bucket.clone(), window, cx);
            });
            settings.prefix.update(cx, |input, cx| {
                input.set_value(bucket.prefix.clone(), window, cx);
            });
            settings.use_mount = bucket.mount;
            settings.mount_path.update(cx, |input, cx| {
                input.set_value(bucket.mount_path.clone(), window, cx);
            });
            settings.access_key.update(cx, |input, cx| {
                input.set_value(bucket.access_key.clone(), window, cx);
            });
            settings.secret_key.update(cx, |input, cx| {
                input.set_value(bucket.secret_key.clone(), window, cx);
            });
            settings.auto_sync = bucket.auto_sync;
            settings.llm_endpoint.update(cx, |input, cx| {
                input.set_value(llm.endpoint.clone(), window, cx);
            });
            settings.llm_model.update(cx, |input, cx| {
                input.set_value(llm.model.clone(), window, cx);
            });
            settings.llm_api_key.update(cx, |input, cx| {
                input.set_value(llm.api_key.clone(), window, cx);
            });
            settings.auto_update = auto_update;
        });
    });
    vcx.run_until_parked();
}

/// The running app's applied (not form) settings match `expected`.
fn assert_app_settings(
    app: &Entity<GenesisApp>,
    vcx: &mut VisualTestContext,
    expected: &SettingsSnapshot,
    context: &str,
) {
    app.update(vcx, |app, _| {
        assert_eq!(
            app.bucket_config, expected.bucket,
            "{context}: in-memory bucket config diverged from the store"
        );
        assert_eq!(
            app.font, expected.font,
            "{context}: in-memory font diverged from the store"
        );
        assert_eq!(
            app.theme_preference, expected.theme,
            "{context}: in-memory theme diverged from the store"
        );
        assert_eq!(
            app.auto_update, expected.auto_update,
            "{context}: in-memory auto-update diverged from the store"
        );
    });
}

/// Open Settings and check the form fields the startup/load path fills in.
fn assert_loaded_form(
    app: &Entity<GenesisApp>,
    vcx: &mut VisualTestContext,
    expected: &SettingsSnapshot,
    context: &str,
) {
    vcx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.open_settings_tab(SettingsTab::Assistant, window, cx);
            let settings = app.settings.as_ref().expect("Settings is open");
            assert_eq!(
                settings.namespace.read(cx).value().to_string(),
                expected.bucket.namespace,
                "{context}: loaded namespace"
            );
            assert_eq!(
                settings.bucket.read(cx).value().to_string(),
                expected.bucket.bucket,
                "{context}: loaded bucket"
            );
            assert_eq!(
                settings.prefix.read(cx).value().to_string(),
                expected.bucket.prefix,
                "{context}: loaded prefix"
            );
            assert_eq!(
                settings.mount_path.read(cx).value().to_string(),
                expected.bucket.mount_path,
                "{context}: loaded mount path"
            );
            assert_eq!(
                settings.use_mount, expected.bucket.mount,
                "{context}: loaded mount toggle"
            );
            assert_eq!(
                settings.llm_endpoint.read(cx).value().to_string(),
                expected.llm.endpoint,
                "{context}: loaded LLM endpoint"
            );
            assert_eq!(
                settings.llm_model.read(cx).value().to_string(),
                expected.llm.model,
                "{context}: loaded LLM model"
            );
            assert_eq!(
                settings.llm_api_key.read(cx).value().to_string(),
                expected.llm.api_key,
                "{context}: loaded LLM API key"
            );
            assert_eq!(
                settings.auto_update, expected.auto_update,
                "{context}: loaded auto-update toggle"
            );
        });
    });
}

/// Re-run the startup load path over the same database file: a later launch
/// opens the database and builds a fresh `GenesisApp`.
fn open_fresh_launch(
    cx: &mut TestAppContext,
    scratch: &Scratch,
    db_path: &Path,
) -> (Entity<GenesisApp>, Preferences, VisualTestContext) {
    let db = Db::open(db_path).unwrap();
    build_app(cx, scratch, db)
}

/// CR-D-52: one Save click persists many settings. If a write in the middle
/// of the chain fails (here an injected SQLITE_FULL-style abort on the theme
/// key), the whole save must roll back — no earlier key may stay committed —
/// and the running app must keep matching the pre-save stored state, through
/// closing the modal and the next launch's startup load.
#[gpui_kit::test]
fn failed_settings_save_rolls_back_every_key_and_keeps_app_state_in_sync(cx: &mut TestAppContext) {
    let _env = env_lock();
    cx.executor().allow_parking();
    let scratch = Scratch::new("atomic-fail");
    let db_path = scratch.root.join("genesis.db");

    let stored = stored_settings(&scratch);
    let changed = changed_settings(&stored);
    assert_ne!(stored, changed, "the test must change every setting");

    let db = Db::open(&db_path).unwrap();
    let prefs = Preferences::new(db.clone());
    stored.seed(&prefs);
    assert_eq!(
        SettingsSnapshot::loaded(&prefs),
        stored,
        "the seeded settings must round-trip through the store"
    );

    // Fail the write for the theme, which is after the bucket and font
    // writes in the save chain, so a non-atomic save leaves them behind.
    inject_write_fault(&db_path, "ui.theme");

    let (app, prefs, mut vcx) = open_app_on_db(cx, &scratch, db);
    assert_app_settings(&app, &mut vcx, &stored, "at startup");
    fill_settings_form(&app, &mut vcx, &changed);
    // The Appearance edits are previewed before Save.
    app.update(&mut vcx, |app, _| {
        assert_eq!(app.font, changed.font);
        assert_eq!(app.theme_preference, changed.theme);
    });

    vcx.update(|window, cx| {
        app.update(cx, |app, cx| {
            let _ = app.save_settings(window, cx);
        });
    });
    vcx.run_until_parked();

    // The save reports failure and keeps the modal open.
    app.update(&mut vcx, |app, _| {
        assert!(
            app.settings.is_some(),
            "a failed save must keep the Settings modal open"
        );
        let status = app.status.as_ref().expect("a failure status is shown");
        assert_eq!(status.kind, StatusKind::Error, "status: {}", status.text);
        assert!(
            status.text.contains("Could not save settings"),
            "unexpected failure status: {}",
            status.text
        );
    });

    // Full rollback: the database still holds exactly the pre-save values and
    // none of the new ones.
    assert_eq!(
        SettingsSnapshot::loaded(&prefs),
        stored,
        "a failed save left partial writes in the database"
    );
    assert_ne!(
        BucketConfig::from_preferences(&prefs).unwrap(),
        changed.bucket
    );
    assert_ne!(FontConfig::load(&prefs).unwrap(), changed.font);
    assert_ne!(ThemePreference::load(&prefs), changed.theme);
    assert_ne!(LlmConfig::load(&prefs).unwrap(), changed.llm);
    assert_ne!(load_auto_update(&prefs), changed.auto_update);

    // The applied in-memory settings still match the pre-save stored state,
    // not the previewed edits or any partially persisted value.
    assert_app_settings(&app, &mut vcx, &stored, "after the failed save");

    // Closing the modal after the failure must not apply stale previews or
    // mixed persisted values.
    vcx.update(|window, cx| {
        app.update(cx, |app, cx| app.close_settings(window, cx));
    });
    vcx.run_until_parked();
    app.update(&mut vcx, |app, _| {
        assert!(app.settings.is_none(), "Close must dismiss Settings");
    });
    assert_app_settings(&app, &mut vcx, &stored, "after closing the modal");

    // Re-running the startup load path reads the same values: no divergence
    // between a saved state, a failed save, and a fresh launch.
    let restart_scratch = Scratch::new("atomic-fail-restart");
    let (restarted, restarted_prefs, mut restart_vcx) =
        open_fresh_launch(cx, &restart_scratch, &db_path);
    assert_eq!(
        SettingsSnapshot::loaded(&restarted_prefs),
        stored,
        "the startup load path read a mixed store after the failed save"
    );
    assert_app_settings(&restarted, &mut restart_vcx, &stored, "on a fresh launch");
    assert_loaded_form(&restarted, &mut restart_vcx, &stored, "on a fresh launch");
}

/// Companion happy path for CR-D-52: when every write succeeds, one Save
/// persists all of the changed settings together and the next launch reads
/// the same values back.
#[gpui_kit::test]
fn successful_settings_save_persists_every_key_together(cx: &mut TestAppContext) {
    let _env = env_lock();
    cx.executor().allow_parking();
    let scratch = Scratch::new("atomic-ok");
    let db_path = scratch.root.join("genesis.db");

    // A successful save with auto-update enabled kicks off an update check.
    // Point ureq at a dead local proxy so that check fails immediately and
    // deterministically instead of reaching GitHub.
    let _proxy = EnvGuard::set(&[
        ("ALL_PROXY", "http://127.0.0.1:1"),
        ("HTTPS_PROXY", "http://127.0.0.1:1"),
        ("HTTP_PROXY", "http://127.0.0.1:1"),
        ("NO_PROXY", ""),
    ]);

    let stored = stored_settings(&scratch);
    let changed = changed_settings(&stored);
    assert_ne!(stored, changed, "the test must change every setting");

    let db = Db::open(&db_path).unwrap();
    let prefs = Preferences::new(db.clone());
    stored.seed(&prefs);
    let (app, prefs, mut vcx) = open_app_on_db(cx, &scratch, db);

    fill_settings_form(&app, &mut vcx, &changed);
    vcx.update(|window, cx| {
        app.update(cx, |app, cx| {
            let _ = app.save_settings(window, cx);
        });
    });
    vcx.run_until_parked();

    // A successful save closes the modal and reports success.
    app.update(&mut vcx, |app, _| {
        assert!(
            app.settings.is_none(),
            "a successful save must close the Settings modal"
        );
        let status = app.status.as_ref().expect("a success status is shown");
        assert_eq!(status.kind, StatusKind::Success, "status: {}", status.text);
        assert_eq!(status.text.as_ref(), "Settings saved.");
    });

    // Every changed value landed in the store.
    assert_eq!(
        SettingsSnapshot::loaded(&prefs),
        changed,
        "a successful save did not persist every setting"
    );
    assert_app_settings(&app, &mut vcx, &changed, "after a successful save");

    // The next launch loads the same complete set of values.
    let restart_scratch = Scratch::new("atomic-ok-restart");
    let (restarted, restarted_prefs, mut restart_vcx) =
        open_fresh_launch(cx, &restart_scratch, &db_path);
    assert_eq!(
        SettingsSnapshot::loaded(&restarted_prefs),
        changed,
        "the startup load path did not read back the saved settings"
    );
    assert_app_settings(&restarted, &mut restart_vcx, &changed, "on a fresh launch");
    assert_loaded_form(&restarted, &mut restart_vcx, &changed, "on a fresh launch");
}

/// CR-D-52 failure recovery: a failed save keeps the user's edit in the form
/// (while the applied state matches what the store committed), so once the
/// storage problem clears Save can be pressed again and the whole change
/// lands atomically.
#[gpui_kit::test]
fn failed_settings_save_keeps_the_form_edits_for_a_retry(cx: &mut TestAppContext) {
    let _env = env_lock();
    cx.executor().allow_parking();
    let scratch = Scratch::new("atomic-retry");
    let db_path = scratch.root.join("genesis.db");
    // The retry succeeds with auto-update enabled, which kicks off an update
    // check; keep it off the network like the happy-path test does.
    let _proxy = EnvGuard::set(&[
        ("ALL_PROXY", "http://127.0.0.1:1"),
        ("HTTPS_PROXY", "http://127.0.0.1:1"),
        ("HTTP_PROXY", "http://127.0.0.1:1"),
        ("NO_PROXY", ""),
    ]);

    let stored = stored_settings(&scratch);
    let changed = changed_settings(&stored);
    let db = Db::open(&db_path).unwrap();
    let prefs = Preferences::new(db.clone());
    stored.seed(&prefs);
    inject_write_fault(&db_path, "ui.theme");

    let (app, prefs, mut vcx) = open_app_on_db(cx, &scratch, db);
    fill_settings_form(&app, &mut vcx, &changed);
    vcx.update(|window, cx| {
        app.update(cx, |app, cx| {
            let _ = app.save_settings(window, cx);
        });
    });
    vcx.run_until_parked();

    app.update(&mut vcx, |app, _| {
        let status = app.status.as_ref().expect("a failure status is shown");
        assert_eq!(status.kind, StatusKind::Error, "status: {}", status.text);
    });
    assert_eq!(
        SettingsSnapshot::loaded(&prefs),
        stored,
        "the failed save left partial writes before the retry"
    );
    assert_app_settings(&app, &mut vcx, &stored, "after the failed save");

    // The modal kept the edits the user typed.
    vcx.update(|_window, cx| {
        app.update(cx, |app, cx| {
            let settings = app
                .settings
                .as_ref()
                .expect("a failed save keeps Settings open for a retry");
            assert_eq!(
                settings.namespace.read(cx).value().to_string(),
                changed.bucket.namespace,
                "the namespace edit was lost"
            );
            assert_eq!(
                settings.prefix.read(cx).value().to_string(),
                changed.bucket.prefix,
                "the prefix edit was lost"
            );
            assert_eq!(
                settings.llm_endpoint.read(cx).value().to_string(),
                changed.llm.endpoint,
                "the LLM endpoint edit was lost"
            );
            assert_eq!(
                settings.auto_update, changed.auto_update,
                "the auto-update edit was lost"
            );
        });
    });

    // Storage recovers; the same Save now commits everything together.
    clear_write_fault(&db_path);
    vcx.update(|window, cx| {
        app.update(cx, |app, cx| {
            let _ = app.save_settings(window, cx);
        });
    });
    vcx.run_until_parked();

    app.update(&mut vcx, |app, _| {
        assert!(
            app.settings.is_none(),
            "a successful retry must close Settings"
        );
        let status = app.status.as_ref().expect("a status is shown");
        assert_eq!(status.kind, StatusKind::Success, "status: {}", status.text);
    });
    assert_eq!(
        SettingsSnapshot::loaded(&prefs),
        changed,
        "the retried save did not persist every setting"
    );
    assert_app_settings(&app, &mut vcx, &changed, "after the successful retry");
}
