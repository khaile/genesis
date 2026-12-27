//! Regression tests for CR-D-46 (sync and saving must keep transient values
//! out of preferences) and CR-D-45 (Test connection must not apply the form
//! it probes).

use std::{
    env,
    path::PathBuf,
    sync::{Mutex, MutexGuard},
    time::Duration,
};

use genesis_core::{
    config::BucketConfig,
    db::Db,
    library::{Library, LibraryPaths},
    preferences::Preferences,
};
use gpui_kit::{
    AppContext, Entity, TestAppContext, VisualTestContext, component::input::InputState,
};

use crate::app::{AppServices, BuildInfo, GenesisApp, SettingsTab, StatusKind};

/// Environment variables are process-global; the tests here take this lock so
/// none of them reads or writes the environment while another mutates it.
static ENV_LOCK: Mutex<()> = Mutex::new(());

fn env_lock() -> MutexGuard<'static, ()> {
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

/// Build the real `GenesisApp` in a headless test window over an in-memory
/// database seeded with `stored` preferences.
fn open_app(
    cx: &mut TestAppContext,
    scratch: &Scratch,
    stored: BucketConfig,
) -> (Entity<GenesisApp>, Preferences, VisualTestContext) {
    static INIT: std::sync::Once = std::sync::Once::new();
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        INIT.call_once(crate::i18n::init);
        crate::theme::init(cx);
    });

    let db = Db::open_in_memory().unwrap();
    let prefs = Preferences::new(db.clone());
    stored.save(&prefs).unwrap();
    // What the app loads at startup: stored values plus env overrides.
    let config = BucketConfig::load(&prefs).unwrap();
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
