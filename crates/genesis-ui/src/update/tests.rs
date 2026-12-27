use super::install::*;
use super::quit::DeferredQuit;
use super::*;
use sha2::{Digest as _, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn release(tag: &str, assets: &[(&str, &str)]) -> GitHubRelease {
    GitHubRelease {
        tag_name: tag.to_string(),
        draft: false,
        prerelease: false,
        assets: assets
            .iter()
            .map(|(name, url)| GitHubAsset {
                name: (*name).to_string(),
                browser_download_url: (*url).to_string(),
            })
            .collect(),
    }
}

#[test]
fn asset_names_match_the_release_workflow() {
    let macos = vec![
        "genesis-1.2.3-macos-universal.zip".to_string(),
        "genesis-v1.2.3-macos-universal.zip".to_string(),
    ];
    assert_eq!(
        platform_asset_names_for("macos", "aarch64", "v1.2.3").unwrap(),
        macos
    );
    assert_eq!(
        platform_asset_names_for("macos", "x86_64", "v1.2.3").unwrap(),
        macos
    );
    // A tag without the leading v yields a single name.
    assert_eq!(
        platform_asset_names_for("macos", "aarch64", "1.2.3").unwrap(),
        vec!["genesis-1.2.3-macos-universal.zip".to_string()]
    );
    assert_eq!(
        platform_asset_names_for("linux", "x86_64", "v1.2.3").unwrap(),
        vec!["genesis-1.2.3-x86_64-unknown-linux-gnu.tar.gz".to_string()]
    );
    assert_eq!(
        platform_asset_names_for("linux", "aarch64", "v1.2.3").unwrap(),
        vec!["genesis-1.2.3-aarch64-unknown-linux-gnu.tar.gz".to_string()]
    );
    assert!(platform_asset_names_for("linux", "riscv64", "v1.2.3").is_err());
    assert!(platform_asset_names_for("windows", "x86_64", "v1.2.3").is_err());
}

#[test]
fn legacy_macos_asset_names_are_still_accepted() {
    let names = platform_asset_names_for("macos", "aarch64", "v9.9.9").unwrap();
    let legacy = [GitHubAsset {
        name: "genesis-v9.9.9-macos-universal.zip".into(),
        browser_download_url: "https://example.com/legacy".into(),
    }];
    assert_eq!(
        select_asset(&legacy, &names).unwrap().browser_download_url,
        "https://example.com/legacy"
    );

    let current = [GitHubAsset {
        name: "genesis-9.9.9-macos-universal.zip".into(),
        browser_download_url: "https://example.com/current".into(),
    }];
    assert_eq!(
        select_asset(&current, &names).unwrap().browser_download_url,
        "https://example.com/current"
    );
}

#[test]
fn only_newer_releases_offer_an_update() {
    let asset = platform_asset_names("v9.9.9")
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    let assets = [
        (asset.as_str(), "https://example.com/asset"),
        ("SHA256SUMS", "https://example.com/SHA256SUMS"),
    ];
    let current = Version::parse("1.0.0").unwrap();

    let info = release_update(&release("v9.9.9", &assets), &current)
        .unwrap()
        .expect("newer release should offer an update");
    assert_eq!(info.version, Version::parse("9.9.9").unwrap());
    assert_eq!(info.asset_name, asset);
    assert_eq!(info.checksums_url, "https://example.com/SHA256SUMS");

    assert!(
        release_update(&release("v1.0.0", &assets), &current)
            .unwrap()
            .is_none()
    );
    assert!(
        release_update(&release("v0.9.0", &assets), &current)
            .unwrap()
            .is_none()
    );
}

#[test]
fn releases_without_a_checksum_or_asset_are_rejected() {
    let asset = platform_asset_names("v9.9.9")
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    let current = Version::parse("1.0.0").unwrap();
    let no_checksum = [(asset.as_str(), "https://example.com/asset")];
    assert!(release_update(&release("v9.9.9", &no_checksum), &current).is_err());
    let no_asset = [("SHA256SUMS", "https://example.com/SHA256SUMS")];
    assert!(release_update(&release("v9.9.9", &no_asset), &current).is_err());
}

#[test]
fn checksums_are_found_by_asset_name() {
    let hash_a = "a".repeat(64);
    let hash_b = "B".repeat(64);
    let checksums = format!(
        "0000000000000000000000000000000000000000000000000000000000000000  other.zip\n\
         {hash_a}  Genesis-mac.zip\n\
         {hash_b} *genesis-linux.tar.gz\n"
    );
    assert_eq!(
        checksum_for(&checksums, "genesis-linux.tar.gz"),
        Some("b".repeat(64))
    );
    assert_eq!(checksum_for(&checksums, "Genesis-mac.zip"), Some(hash_a));
    assert_eq!(checksum_for(&checksums, "missing.zip"), None);
}

#[test]
fn sha256_matches_the_known_digest_of_abc() {
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn temp_workspaces_are_cleaned_up() {
    let path = {
        let workspace = TempWorkspace::new().unwrap();
        let path = workspace.path.clone();
        fs::write(path.join("file"), b"data").unwrap();
        assert!(path.exists());
        path
    };
    assert!(!path.exists());
}

#[cfg(target_os = "macos")]
#[test]
fn app_bundle_is_located_from_the_executable() {
    assert_eq!(
        bundle_from_exe(Path::new(
            "/Applications/Genesis.app/Contents/MacOS/genesis"
        ))
        .unwrap(),
        PathBuf::from("/Applications/Genesis.app")
    );
    assert!(bundle_from_exe(Path::new("/tmp/target/debug/genesis")).is_err());
}

#[cfg(target_os = "macos")]
fn swap_fixture(tag: &str) -> std::io::Result<(PathBuf, PathBuf, PathBuf)> {
    use std::time::{SystemTime, UNIX_EPOCH};

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(std::io::Error::other)?
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "genesis-bundle-swap-{tag}-{}-{nonce}",
        std::process::id()
    ));
    let bundle = root.join("Genesis.app");
    let stage = root.join(format!(".genesis-update-{tag}.app"));
    fs::create_dir_all(bundle.join("Contents/MacOS"))?;
    fs::create_dir_all(stage.join("Contents/MacOS"))?;
    fs::write(bundle.join("Contents/MacOS/genesis"), b"old app")?;
    fs::write(stage.join("Contents/MacOS/genesis"), b"new app")?;
    Ok((root, bundle, stage))
}

#[cfg(target_os = "macos")]
#[test]
fn swapping_a_staged_app_keeps_the_installed_path_populated() {
    let (root, bundle, stage) = swap_fixture("swap").unwrap();

    swap_app_bundle(&bundle, &stage).unwrap();

    assert_eq!(
        fs::read(bundle.join("Contents/MacOS/genesis"))
            .unwrap()
            .as_slice(),
        b"new app".as_slice()
    );
    assert_eq!(
        fs::read(stage.join("Contents/MacOS/genesis"))
            .unwrap()
            .as_slice(),
        b"old app".as_slice()
    );
    fs::remove_dir_all(root).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn swapping_an_in_use_app_bundle_leaves_both_copies_usable() {
    use std::io::Read as _;

    let (root, bundle, stage) = swap_fixture("in-use").unwrap();
    let mut launched = fs::File::open(bundle.join("Contents/MacOS/genesis")).unwrap();

    swap_app_bundle(&bundle, &stage).unwrap();

    // The running process keeps the old bundle it opened...
    let mut running = Vec::new();
    launched.read_to_end(&mut running).unwrap();
    assert_eq!(running.as_slice(), b"old app".as_slice());
    // ...while the installed path already offers the new bundle.
    assert_eq!(
        fs::read(bundle.join("Contents/MacOS/genesis"))
            .unwrap()
            .as_slice(),
        b"new app".as_slice()
    );
    fs::remove_dir_all(root).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn a_failed_bundle_swap_leaves_the_installed_app_in_place() {
    let (root, bundle, stage) = swap_fixture("missing-stage").unwrap();
    fs::remove_dir_all(&stage).unwrap();

    assert!(swap_app_bundle(&bundle, &stage).is_err());

    // Nothing moved the installed bundle aside before the swap failed.
    assert_eq!(
        fs::read(bundle.join("Contents/MacOS/genesis"))
            .unwrap()
            .as_slice(),
        b"old app".as_slice()
    );
    assert!(!stage.exists());
    fs::remove_dir_all(root).unwrap();
}

#[cfg(target_os = "macos")]
fn assert_bundle_contents(bundle: &Path, expected: &[u8]) {
    assert_eq!(
        fs::read(bundle.join("Contents/MacOS/genesis"))
            .unwrap()
            .as_slice(),
        expected,
        "unexpected contents at {}",
        bundle.display()
    );
}

#[cfg(target_os = "macos")]
#[test]
fn an_unsupported_swap_refuses_the_update_and_leaves_the_original_bundle_installed() {
    // ENOTSUP and EXDEV are the errors that mean RENAME_SWAP cannot be used.
    for code in [45, 18] {
        let (root, bundle, stage) = swap_fixture(&format!("unsupported-{code}")).unwrap();

        let error = replace_app_bundle(&bundle, &stage, |_, _| {
            Err(std::io::Error::from_raw_os_error(code))
        })
        .expect_err("an unsupported filesystem must refuse the in-place update");

        let message = format!("{error:#}");
        assert!(
            message.contains("does not support atomic app updates"),
            "the refusal must explain the filesystem limitation: {message}"
        );
        assert!(
            message.contains("install.sh"),
            "the refusal must say how to update instead: {message}"
        );
        assert_bundle_contents(&bundle, b"old app");
        assert_bundle_contents(&stage, b"new app");
        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_swap_error_other_than_unsupported_leaves_the_bundle_in_place() {
    let (root, bundle, stage) = swap_fixture("swap-error").unwrap();

    let result = replace_app_bundle(&bundle, &stage, |_, _| {
        Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
    });

    assert!(result.is_err());
    assert_bundle_contents(&bundle, b"old app");
    assert_bundle_contents(&stage, b"new app");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn cargo_builds_are_not_overwritten_in_place() {
    assert!(is_cargo_build(Path::new("/repo/target/debug/genesis")));
    assert!(is_cargo_build(Path::new("/repo/target/release/genesis")));
    assert!(is_cargo_build(Path::new(
        "/repo/target/x86_64-unknown-linux-gnu/release/genesis"
    )));
    assert!(!is_cargo_build(Path::new("/home/me/.local/bin/genesis")));
    assert!(!is_cargo_build(Path::new("/opt/genesis/bin/genesis")));
}

#[test]
fn managed_installs_are_not_updated_in_place() {
    // The AppImage runtime mounts the payload under /tmp/.mount_*.
    assert_eq!(
        managed_install(
            Path::new("/tmp/.mount_Genesis123/usr/bin/genesis"),
            false,
            false,
            false
        ),
        Some(ManagedInstall::AppImage)
    );
    assert_eq!(
        managed_install(Path::new("/home/me/Genesis.AppImage"), true, false, false),
        Some(ManagedInstall::AppImage)
    );
    assert_eq!(
        managed_install(Path::new("/app/bin/genesis"), false, false, false),
        Some(ManagedInstall::Flatpak)
    );
    assert_eq!(
        managed_install(
            Path::new("/snap/genesis/12/bin/genesis"),
            false,
            false,
            false
        ),
        Some(ManagedInstall::Snap)
    );
    // A plain per-user (or system) install is left for the normal path.
    assert_eq!(
        managed_install(
            Path::new("/home/me/.local/bin/genesis"),
            false,
            false,
            false
        ),
        None
    );
    assert_eq!(
        managed_install(Path::new("/usr/local/bin/genesis"), false, false, false),
        None
    );
}

#[test]
fn auto_update_is_off_by_default_and_round_trips() {
    let prefs = Preferences::open_in_memory().unwrap();
    assert!(!load_auto_update(&prefs));
    save_auto_update(&prefs, true).unwrap();
    assert!(load_auto_update(&prefs));
    save_auto_update(&prefs, false).unwrap();
    assert!(!load_auto_update(&prefs));
}

#[test]
fn progress_is_reported_as_a_clamped_percentage() {
    let mut controller = UpdateController::new(BuildInfo {
        version: "0.1.0",
        commit: "test",
    });
    assert_eq!(controller.progress_percent(), None);
    controller.progress = Some((50, Some(100)));
    assert_eq!(controller.progress_percent(), Some(50.));
    controller.progress = Some((120, Some(100)));
    assert_eq!(controller.progress_percent(), Some(100.));
    controller.progress = Some((10, None));
    assert_eq!(controller.progress_percent(), None);
    controller.progress = Some((10, Some(0)));
    assert_eq!(controller.progress_percent(), None);
}

use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};

use gpui_kit::{AppContext, Entity, TestAppContext};

/// An update source that answers from memory, never touching the network
/// or the running binary.
#[derive(Default)]
struct FakeSource {
    release: Mutex<Option<UpdateInfo>>,
    install_error: Mutex<Option<String>>,
    permanent_error: Mutex<Option<String>>,
    /// Executable returned in the installed `Relaunch`; defaults to a path
    /// that does not exist so a restart fails unless a test provides one.
    relaunch_executable: Mutex<Option<PathBuf>>,
    checks: AtomicUsize,
    installs: AtomicUsize,
    /// Run at the start of `install`, standing in for the user asking to quit
    /// while the install runs.
    during_install: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

fn release_info(version: &str) -> UpdateInfo {
    UpdateInfo {
        version: Version::parse(version).unwrap(),
        asset_name: "app.zip".into(),
        asset_url: "https://example.com/app.zip".into(),
        checksums_url: "https://example.com/SHA256SUMS".into(),
    }
}

impl FakeSource {
    fn with_release(version: &str) -> Self {
        Self {
            release: Mutex::new(Some(release_info(version))),
            ..Self::default()
        }
    }

    fn failing_install(error: &str) -> Self {
        Self {
            install_error: Mutex::new(Some(error.to_string())),
            ..Self::with_release("0.2.0")
        }
    }

    fn permanently_failing_install(error: &str) -> Self {
        Self {
            permanent_error: Mutex::new(Some(error.to_string())),
            ..Self::with_release("0.2.0")
        }
    }

    /// A source whose installed update relaunches the given executable.
    fn relaunching(executable: PathBuf) -> Self {
        Self {
            relaunch_executable: Mutex::new(Some(executable)),
            ..Self::with_release("0.2.0")
        }
    }

    /// Change the release the next check reports, as GitHub would after a
    /// newer version is published.
    fn set_release(&self, version: &str) {
        *self.release.lock().unwrap() = Some(release_info(version));
    }

    /// Stop failing installs so a later release can succeed.
    fn clear_install_errors(&self) {
        *self.install_error.lock().unwrap() = None;
        *self.permanent_error.lock().unwrap() = None;
    }

    /// A source whose install asks `gate` to quit while it runs, recording
    /// the answer the gate gave.
    fn asking_to_quit_during_install(
        version: &str,
        gate: &'static QuitGate,
    ) -> (Self, Arc<Mutex<Option<QuitWhen>>>) {
        let answer = Arc::new(Mutex::new(None));
        let recorded = answer.clone();
        let source = Self {
            during_install: Mutex::new(Some(Box::new(move || {
                *recorded.lock().unwrap() = Some(gate.request_quit());
            }))),
            ..Self::with_release(version)
        };
        (source, answer)
    }
}

impl UpdateSource for FakeSource {
    fn check(&self, _current: &Version) -> Result<Option<UpdateInfo>> {
        self.checks.fetch_add(1, Ordering::SeqCst);
        Ok(self.release.lock().unwrap().clone())
    }

    fn install(&self, _info: &UpdateInfo, progress: Progress) -> Result<Relaunch> {
        self.installs.fetch_add(1, Ordering::SeqCst);
        if let Some(during) = self.during_install.lock().unwrap().as_ref() {
            during();
        }
        if let Some(error) = self.permanent_error.lock().unwrap().as_deref() {
            return Err(permanent_install_error(error.to_string()));
        }
        if let Some(error) = self.install_error.lock().unwrap().as_deref() {
            return Err(anyhow!(error.to_string()));
        }
        let _ = progress.send((50, Some(100)));
        let _ = progress.send((100, Some(100)));
        let executable = self
            .relaunch_executable
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| PathBuf::from("/nonexistent/genesis"));
        Ok(Relaunch {
            executable,
            installed_version: None,
        })
    }
}

fn update_controller_in(
    cx: &mut TestAppContext,
    source: &Arc<FakeSource>,
    environment: InstallEnvironment,
) -> Entity<UpdateController> {
    // Every controller gets its own gate so parallel tests never share
    // install state. A test that inspects the gate uses
    // `update_controller_with_gate` instead.
    update_controller_with_gate_and_environment(
        cx,
        source,
        environment,
        Box::leak(Box::new(QuitGate::new())),
    )
    .0
}

fn update_controller_with_gate(
    cx: &mut TestAppContext,
    source: &Arc<FakeSource>,
    gate: &'static QuitGate,
) -> (Entity<UpdateController>, &'static QuitGate) {
    update_controller_with_gate_and_environment(cx, source, updatable_environment(), gate)
}

fn update_controller_with_gate_and_environment(
    cx: &mut TestAppContext,
    source: &Arc<FakeSource>,
    environment: InstallEnvironment,
    gate: &'static QuitGate,
) -> (Entity<UpdateController>, &'static QuitGate) {
    let source: Arc<dyn UpdateSource> = source.clone();
    let controller = cx.new(move |_| {
        UpdateController::with_source_and_gate(
            BuildInfo {
                version: "0.1.0",
                commit: "test",
            },
            source,
            environment,
            gate,
        )
    });
    (controller, gate)
}

fn update_controller(
    cx: &mut TestAppContext,
    source: &Arc<FakeSource>,
) -> Entity<UpdateController> {
    update_controller_in(cx, source, updatable_environment())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ToastRecord {
    message: String,
    kind: StatusKind,
    action: Option<UpdateAction>,
}

fn record_toasts(
    controller: &Entity<UpdateController>,
    cx: &mut TestAppContext,
) -> Arc<Mutex<Vec<ToastRecord>>> {
    let toasts = Arc::new(Mutex::new(Vec::new()));
    let sink = toasts.clone();
    cx.update(|cx| {
        cx.subscribe(controller, move |_, event: &UpdateEvent, _| {
            let UpdateEvent::Toast {
                message,
                kind,
                action,
            } = event;
            sink.lock().unwrap().push(ToastRecord {
                message: message.to_string(),
                kind: *kind,
                action: *action,
            });
        })
        .detach();
    });
    toasts
}

#[gpui_kit::test]
fn automatic_update_checks_installs_and_restarts_end_to_end(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let source = Arc::new(FakeSource::with_release("0.2.0"));
    let controller = update_controller(cx, &source);
    let toasts = record_toasts(&controller, cx);

    controller.update(cx, |controller, cx| {
        controller.check(CheckNotice::Toast, true, cx)
    });
    cx.run_until_parked();

    assert_eq!(source.checks.load(Ordering::SeqCst), 1);
    assert_eq!(source.installs.load(Ordering::SeqCst), 1);
    controller.update(cx, |controller, _| {
        assert!(matches!(controller.status, UpdateStatus::Ready { .. }));
        assert_eq!(controller.progress_percent(), None);
    });
    {
        let toasts = toasts.lock().unwrap();
        assert!(
            toasts.len() >= 3,
            "expected progress and result toasts: {toasts:?}"
        );
        let last = toasts.last().unwrap();
        assert_eq!(last.kind, StatusKind::Success);
        assert_eq!(last.action, Some(UpdateAction::Restart));
        assert!(toasts.iter().any(|toast| toast.message.contains("0.2.0")));
    }

    // There is no such executable, so restarting fails and is reported
    // instead of quitting the test app. The installed update stays Ready
    // so the user can retry, and the toast offers Restart again.
    controller.update(cx, |controller, cx| controller.restart(cx));
    cx.run_until_parked();
    controller.update(cx, |controller, _| {
        assert!(matches!(controller.status, UpdateStatus::Ready { .. }));
    });
    let toasts = toasts.lock().unwrap();
    let last = toasts.last().unwrap();
    assert_eq!(last.kind, StatusKind::Error);
    assert_eq!(last.action, Some(UpdateAction::Restart));
}

/// A failed relaunch must not forget that the update is already installed.
/// Dropping `Ready` makes the next check compare the release with the still
/// running build and download it again.
#[gpui_kit::test]
fn failed_restart_keeps_ready_so_the_same_update_is_not_reinstalled(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let source = Arc::new(FakeSource::with_release("0.2.0"));
    let controller = update_controller(cx, &source);
    let toasts = record_toasts(&controller, cx);

    controller.update(cx, |controller, cx| {
        controller.check(CheckNotice::Silent, true, cx)
    });
    cx.run_until_parked();
    assert_eq!(source.installs.load(Ordering::SeqCst), 1);
    controller.update(cx, |controller, _| {
        assert!(matches!(controller.status, UpdateStatus::Ready { .. }));
    });

    // Positive control: re-checking while Ready does not install again.
    controller.update(cx, |controller, cx| {
        controller.check(CheckNotice::Silent, true, cx)
    });
    cx.run_until_parked();
    assert_eq!(source.checks.load(Ordering::SeqCst), 1);
    assert_eq!(source.installs.load(Ordering::SeqCst), 1);

    // The fake relaunch executable does not exist, so launch fails.
    controller.update(cx, |controller, cx| controller.restart(cx));
    cx.run_until_parked();
    controller.update(cx, |controller, _| {
        assert!(
            matches!(controller.status, UpdateStatus::Ready { .. }),
            "failed restart must keep the relaunch handle"
        );
    });
    {
        let toasts = toasts.lock().unwrap();
        let last = toasts.last().unwrap();
        assert_eq!(last.kind, StatusKind::Error);
        assert_eq!(last.action, Some(UpdateAction::Restart));
    }

    // The next auto-check still sees the installed release, not a new one.
    controller.update(cx, |controller, cx| {
        controller.check(CheckNotice::Silent, true, cx)
    });
    cx.run_until_parked();
    assert_eq!(source.checks.load(Ordering::SeqCst), 1);
    assert_eq!(source.installs.load(Ordering::SeqCst), 1);
    controller.update(cx, |controller, _| {
        assert!(matches!(controller.status, UpdateStatus::Ready { .. }));
    });

    // A manual check offers Restart again, not another install.
    controller.update(cx, |controller, cx| {
        controller.check(CheckNotice::Toast, false, cx)
    });
    cx.run_until_parked();
    assert_eq!(source.installs.load(Ordering::SeqCst), 1);
    controller.update(cx, |controller, _| {
        assert!(matches!(controller.status, UpdateStatus::Ready { .. }));
    });
    assert_eq!(
        toasts.lock().unwrap().last().unwrap().action,
        Some(UpdateAction::Restart)
    );

    // Retrying the failed launch still does not drop Ready or reinstall.
    controller.update(cx, |controller, cx| controller.restart(cx));
    cx.run_until_parked();
    assert_eq!(source.installs.load(Ordering::SeqCst), 1);
    controller.update(cx, |controller, _| {
        assert!(matches!(controller.status, UpdateStatus::Ready { .. }));
    });
}

#[gpui_kit::test]
fn manual_check_offers_install_then_restart(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let source = Arc::new(FakeSource::with_release("0.2.0"));
    let controller = update_controller(cx, &source);
    let toasts = record_toasts(&controller, cx);

    controller.update(cx, |controller, cx| {
        controller.check(CheckNotice::Toast, false, cx)
    });
    cx.run_until_parked();

    assert_eq!(source.installs.load(Ordering::SeqCst), 0);
    controller.update(cx, |controller, _| {
        assert!(matches!(controller.status, UpdateStatus::Available(_)))
    });
    assert_eq!(
        toasts.lock().unwrap().last().unwrap().action,
        Some(UpdateAction::Install)
    );

    controller.update(cx, |controller, cx| controller.install(cx));
    cx.run_until_parked();

    controller.update(cx, |controller, _| {
        assert!(matches!(controller.status, UpdateStatus::Ready { .. }));
    });
    let toasts = toasts.lock().unwrap();
    assert_eq!(toasts.last().unwrap().action, Some(UpdateAction::Restart));
}

#[gpui_kit::test]
fn checking_without_a_release_toasts_up_to_date(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let source = Arc::new(FakeSource::default());
    let controller = update_controller(cx, &source);
    let toasts = record_toasts(&controller, cx);

    controller.update(cx, |controller, cx| {
        controller.check(CheckNotice::Toast, false, cx)
    });
    cx.run_until_parked();

    controller.update(cx, |controller, _| {
        assert!(matches!(controller.status, UpdateStatus::UpToDate));
    });
    let toasts = toasts.lock().unwrap();
    let last = toasts.last().unwrap();
    assert_eq!(last.kind, StatusKind::Info);
    assert_eq!(last.action, None);
}

#[gpui_kit::test]
fn failed_install_toasts_an_error(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let source = Arc::new(FakeSource::failing_install("disk full"));
    let controller = update_controller(cx, &source);
    let toasts = record_toasts(&controller, cx);

    controller.update(cx, |controller, cx| {
        controller.check(CheckNotice::Toast, true, cx)
    });
    cx.run_until_parked();

    controller.update(cx, |controller, _| {
        assert!(matches!(controller.status, UpdateStatus::Error));
    });
    let toasts = toasts.lock().unwrap();
    let last = toasts.last().unwrap();
    assert_eq!(last.kind, StatusKind::Error);
    assert!(last.message.contains("disk full"));
}

#[cfg(test)]
fn sha256_hex(bytes: &[u8]) -> String {
    hex_digest(&Sha256::digest(bytes))
}

fn test_dir(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("genesis-update-test-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_newer_or_equal_installed_version_is_not_replaced_by_a_stale_download() {
    let installed = Version::parse("0.1.17").unwrap();
    assert_eq!(
        already_at_least(Some(&installed), &Version::parse("0.1.16").unwrap()),
        Some(installed.clone()),
        "a newer installed release must win over a stale download"
    );
    assert_eq!(
        already_at_least(Some(&installed), &Version::parse("0.1.17").unwrap()),
        Some(installed.clone()),
        "the same release is already installed"
    );
    assert_eq!(
        already_at_least(Some(&installed), &Version::parse("0.1.18").unwrap()),
        None,
        "a genuinely newer download still installs"
    );
    assert_eq!(
        already_at_least(None, &Version::parse("0.1.16").unwrap()),
        None,
        "an unknown installed version never blocks the install"
    );
}

#[test]
fn plist_string_reads_the_string_beside_a_key() {
    let plist = r#"<plist version="1.0"><dict>
        <key>CFBundleName</key>
        <string>Genesis</string>
        <key>CFBundleShortVersionString</key>
        <string>0.1.17</string>
    </dict></plist>"#;
    assert_eq!(
        plist_string(plist, "CFBundleShortVersionString").as_deref(),
        Some("0.1.17")
    );
    assert_eq!(
        plist_string(plist, "CFBundleName").as_deref(),
        Some("Genesis")
    );
    assert_eq!(plist_string(plist, "Missing"), None);
    // A key whose value is not a string yields nothing instead of stealing the
    // next key's string.
    let non_string =
        "<plist><dict><key>A</key><true/><key>B</key><string>1</string></dict></plist>";
    assert_eq!(plist_string(non_string, "A"), None);
}

#[test]
fn appdata_version_reads_the_newest_release() {
    let appdata = r#"<component><releases>
        <release version="0.1.16" date="2026-12-20"/>
        <release version="0.1.17" date="2026-12-22"/>
    </releases></component>"#;
    assert_eq!(
        appdata_version(appdata),
        Some(Version::parse("0.1.17").unwrap())
    );
    assert_eq!(appdata_version("<component/>"), None);
    assert_eq!(
        appdata_version("<release version=\"not-a-version\"/>"),
        None
    );
}

#[cfg(unix)]
fn executable_script(name: &str, body: &str) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = test_dir(name);
    let script = dir.join("genesis");
    fs::write(&script, format!("#!/bin/sh\n{body}")).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    (dir, script)
}

#[cfg(unix)]
#[test]
fn relaunch_asks_the_new_process_to_wait_for_the_instance_lock() {
    use std::time::{Duration, Instant};

    let dir = test_dir("relaunch");
    let record = dir.join("args.txt");
    let script = dir.join("genesis");
    fs::write(
        &script,
        format!("#!/bin/sh\nprintf '%s' \"$*\" > '{}'\n", record.display()),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    let relaunch = Relaunch {
        executable: script,
        installed_version: None,
    };
    relaunch.launch().unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut recorded = String::new();
    while Instant::now() < deadline {
        // The shell's redirect creates the file before printf writes, so wait
        // for the argument itself rather than for the file to appear.
        recorded = fs::read_to_string(&record).unwrap_or_default();
        if recorded == genesis_core::lock::WAIT_FOR_INSTANCE_ARG {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(recorded, genesis_core::lock::WAIT_FOR_INSTANCE_ARG);
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn relaunch_that_exits_cleanly_is_a_success() {
    let (dir, script) = executable_script("relaunch-exit-zero", "exit 0\n");
    let relaunch = Relaunch {
        executable: script,
        installed_version: None,
    };

    assert!(relaunch.launch().is_ok());
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn relaunch_that_exits_with_an_error_reports_status_and_stderr() {
    let (dir, script) = executable_script(
        "relaunch-exit-error",
        "printf '  dyld: missing library  \\n' >&2\nexit 3\n",
    );
    let relaunch = Relaunch {
        executable: script,
        installed_version: None,
    };

    let error = relaunch.launch().unwrap_err();
    match &error {
        LaunchError::Exited { status, stderr, .. } => {
            assert_eq!(status.code(), Some(3));
            assert_eq!(stderr, "dyld: missing library");
        }
        other => panic!("expected an early exit error, got {other:?}"),
    }
    let message = error.to_string();
    assert!(message.contains("exit status: 3"), "{message}");
    assert!(message.contains("dyld: missing library"), "{message}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn relaunch_that_cannot_spawn_reports_a_spawn_error() {
    let dir = test_dir("relaunch-spawn-error");
    let relaunch = Relaunch {
        executable: dir.join("missing-genesis"),
        installed_version: None,
    };

    let error = relaunch.launch().unwrap_err();
    match &error {
        LaunchError::Spawn { source, .. } => {
            assert_eq!(source.kind(), std::io::ErrorKind::NotFound);
        }
        other => panic!("expected a spawn error, got {other:?}"),
    }
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn relaunch_still_running_after_the_check_window_is_assumed_to_have_started() {
    let (dir, script) = executable_script("relaunch-still-running", "sleep 1\n");

    let result = launch_executable_within(&script, std::time::Duration::from_millis(100));
    assert!(result.is_ok());
    let _ = fs::remove_dir_all(&dir);
}

/// Manual repro of the original bug: after an update is installed, replace
/// `Contents/MacOS/genesis` inside the installed `Genesis.app` with a
/// non-executable file or a script that prints an error and exits non-zero,
/// then click Restart. The old app must stay open with the error toast instead
/// of quitting.
#[gpui_kit::test]
fn failed_restart_does_not_quit_and_offers_a_retry(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let source = Arc::new(FakeSource::with_release("0.2.0"));
    let controller = update_controller(cx, &source);
    let toasts = record_toasts(&controller, cx);

    controller.update(cx, |controller, cx| {
        controller.check(CheckNotice::Silent, true, cx)
    });
    cx.run_until_parked();
    controller.update(cx, |controller, _| {
        assert!(matches!(controller.status, UpdateStatus::Ready { .. }));
    });

    // FakeSource points the relaunch at a nonexistent executable, so launch
    // fails. The old app must keep running and report the failure.
    let mut quit_called = false;
    controller.update(cx, |controller, cx| {
        controller.restart_with(cx, |_| quit_called = true);
    });
    assert!(!quit_called, "a failed relaunch must not quit the app");
    controller.update(cx, |controller, _| {
        assert!(matches!(controller.status, UpdateStatus::Ready { .. }));
    });
    let toasts = toasts.lock().unwrap();
    let last = toasts.last().unwrap();
    assert_eq!(last.kind, StatusKind::Error);
    assert_eq!(last.action, Some(UpdateAction::Restart));
    assert!(
        last.message.contains("Please relaunch manually"),
        "{}",
        last.message
    );
}

#[cfg(unix)]
#[gpui_kit::test]
fn successful_restart_quits_and_shows_no_error(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let (dir, script) = executable_script("restart-quits", "exit 0\n");
    let source = Arc::new(FakeSource::relaunching(script));
    let controller = update_controller(cx, &source);
    let toasts = record_toasts(&controller, cx);

    controller.update(cx, |controller, cx| {
        controller.check(CheckNotice::Silent, true, cx)
    });
    cx.run_until_parked();
    controller.update(cx, |controller, _| {
        assert!(matches!(controller.status, UpdateStatus::Ready { .. }));
    });

    let mut quit_called = false;
    controller.update(cx, |controller, cx| {
        controller.restart_with(cx, |_| quit_called = true);
    });
    assert!(quit_called, "a confirmed relaunch must quit the old app");
    assert!(
        toasts
            .lock()
            .unwrap()
            .iter()
            .all(|toast| toast.kind != StatusKind::Error),
        "a successful restart must not show an error toast"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(target_os = "macos")]
fn fake_app_bundle(parent: &Path, name: &str, version: &str) -> PathBuf {
    let app = parent.join(name);
    fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
    fs::write(
        app.join("Contents/Info.plist"),
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <plist version=\"1.0\">\n<dict>\n\
             \t<key>CFBundleShortVersionString</key>\n\
             \t<string>{version}</string>\n\
             \t<key>CFBundleVersion</key>\n\
             \t<string>{version}</string>\n\
             </dict>\n</plist>\n"
        ),
    )
    .unwrap();
    fs::write(
        app.join("Contents/MacOS/genesis"),
        format!("genesis {version}\n"),
    )
    .unwrap();
    app
}

#[cfg(target_os = "macos")]
fn bundle_installed_version(bundle: &Path) -> Option<Version> {
    installed_app_version(bundle)
}

#[cfg(target_os = "macos")]
fn leftover_staging_dirs(parent: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(parent)
        .unwrap()
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.starts_with(".genesis-update"))
        .collect();
    names.sort();
    names
}

#[cfg(target_os = "macos")]
#[test]
fn installed_app_version_is_read_from_the_bundle_info_plist() {
    let dir = test_dir("plist-version");
    let bundle = fake_app_bundle(&dir, "Genesis.app", "0.1.17");
    assert_eq!(
        bundle_installed_version(&bundle),
        Some(Version::parse("0.1.17").unwrap())
    );
    assert_eq!(installed_app_version(&dir.join("missing.app")), None);
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(target_os = "macos")]
#[test]
fn stale_install_leaves_a_newer_bundle_untouched() {
    let dir = test_dir("stale");
    let bundle = fake_app_bundle(&dir, "Genesis.app", "0.1.17");
    let extracted = dir.join("extracted");
    let new_app = fake_app_bundle(&extracted, "Genesis.app", "0.1.16");
    // A sentinel proves the installed bundle itself was not rewritten.
    fs::write(bundle.join("Contents/sentinel"), b"keep me").unwrap();

    let result = install_app_bundle(&bundle, &new_app, &Version::parse("0.1.16").unwrap());

    assert_eq!(result.unwrap(), Version::parse("0.1.17").unwrap());
    assert_eq!(
        bundle_installed_version(&bundle),
        Some(Version::parse("0.1.17").unwrap())
    );
    assert_eq!(
        fs::read(bundle.join("Contents/sentinel")).unwrap(),
        b"keep me"
    );
    assert_eq!(leftover_staging_dirs(&dir), Vec::<String>::new());
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(target_os = "macos")]
#[test]
fn newer_install_replaces_an_older_bundle_and_cleans_up() {
    let dir = test_dir("newer");
    let bundle = fake_app_bundle(&dir, "Genesis.app", "0.1.15");
    let extracted = dir.join("extracted");
    let new_app = fake_app_bundle(&extracted, "Genesis.app", "0.1.17");

    let result = install_app_bundle(&bundle, &new_app, &Version::parse("0.1.17").unwrap());

    assert_eq!(result.unwrap(), Version::parse("0.1.17").unwrap());
    assert_eq!(
        bundle_installed_version(&bundle),
        Some(Version::parse("0.1.17").unwrap())
    );
    assert_eq!(
        fs::read_to_string(bundle.join("Contents/MacOS/genesis")).unwrap(),
        "genesis 0.1.17\n"
    );
    assert_eq!(leftover_staging_dirs(&dir), Vec::<String>::new());
    assert!(dir.join(".genesis-install.lock").exists());
    let _ = fs::remove_dir_all(&dir);
}

/// Two installers racing for the same bundle (an older release downloaded by a
/// stale instance and a newer one from a fresh check) must never leave the
/// older release installed, whichever gets the lock first.
#[cfg(target_os = "macos")]
#[test]
fn concurrent_installs_never_leave_the_older_bundle_installed() {
    use std::sync::{Arc, Barrier};

    for round in 0..5 {
        let dir = test_dir(&format!("concurrent-{round}"));
        let bundle = fake_app_bundle(&dir, "Genesis.app", "0.1.15");
        let extracted_old = dir.join("extracted-old");
        let new_old = fake_app_bundle(&extracted_old, "Genesis.app", "0.1.16");
        let extracted_new = dir.join("extracted-new");
        let new_new = fake_app_bundle(&extracted_new, "Genesis.app", "0.1.17");

        let barrier = Arc::new(Barrier::new(3));
        let mut handles = Vec::new();
        for (app, version) in [(new_old.clone(), "0.1.16"), (new_new.clone(), "0.1.17")] {
            let bundle = bundle.clone();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                let target = Version::parse(version).unwrap();
                barrier.wait();
                (
                    target.clone(),
                    install_app_bundle(&bundle, &app, &target).unwrap(),
                )
            }));
        }
        barrier.wait();
        let mut results = Vec::new();
        for handle in handles {
            results.push(handle.join().unwrap());
        }

        for (target, installed) in &results {
            assert!(
                installed >= target,
                "installing {target} reported {installed}, which is older"
            );
        }
        assert_eq!(
            bundle_installed_version(&bundle),
            Some(Version::parse("0.1.17").unwrap()),
            "round {round}: the newest bundle must survive the race"
        );
        assert_eq!(
            fs::read_to_string(bundle.join("Contents/MacOS/genesis")).unwrap(),
            "genesis 0.1.17\n"
        );
        assert_eq!(leftover_staging_dirs(&dir), Vec::<String>::new());
        let _ = fs::remove_dir_all(&dir);
    }
}

/// An install environment that passes the up-front checks: a writable
/// directory holding the executable (inside an app bundle on macOS).
fn updatable_environment() -> InstallEnvironment {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = test_dir(&format!("install-{}", NEXT.fetch_add(1, Ordering::Relaxed)));
    #[cfg(target_os = "macos")]
    let exe = {
        let macos = dir.join("Genesis.app").join("Contents").join("MacOS");
        fs::create_dir_all(&macos).unwrap();
        macos.join("genesis")
    };
    #[cfg(not(target_os = "macos"))]
    let exe = dir.join("genesis");
    InstallEnvironment {
        exe,
        appimage: false,
        flatpak: false,
        snap: false,
    }
}

fn environment_with_exe(exe: &str) -> InstallEnvironment {
    InstallEnvironment {
        exe: PathBuf::from(exe),
        appimage: false,
        flatpak: false,
        snap: false,
    }
}

/// An install whose directory is read-only, along with that directory.
#[cfg(unix)]
fn read_only_environment(name: &str) -> (InstallEnvironment, PathBuf) {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = test_dir(&format!("readonly-{name}"));
    #[cfg(target_os = "macos")]
    let exe = {
        let macos = dir.join("Genesis.app").join("Contents").join("MacOS");
        fs::create_dir_all(&macos).unwrap();
        macos.join("genesis")
    };
    #[cfg(not(target_os = "macos"))]
    let exe = dir.join("genesis");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
    (
        InstallEnvironment {
            exe,
            appimage: false,
            flatpak: false,
            snap: false,
        },
        dir,
    )
}

#[cfg(unix)]
fn restore_permissions(dir: &Path) {
    use std::os::unix::fs::PermissionsExt as _;

    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o755));
}

#[test]
fn install_blocker_detects_each_unmanageable_environment() {
    // Package-manager copies: detected from the executable path or the flag.
    assert_eq!(
        install_blocker(&environment_with_exe("/app/bin/genesis")),
        Some(InstallBlocker::Managed(ManagedInstall::Flatpak))
    );
    let mut flatpak = environment_with_exe("/home/me/.local/bin/genesis");
    flatpak.flatpak = true;
    assert_eq!(
        install_blocker(&flatpak),
        Some(InstallBlocker::Managed(ManagedInstall::Flatpak))
    );
    assert_eq!(
        install_blocker(&environment_with_exe("/snap/genesis/12/bin/genesis")),
        Some(InstallBlocker::Managed(ManagedInstall::Snap))
    );
    let mut snap = environment_with_exe("/home/me/.local/bin/genesis");
    snap.snap = true;
    assert_eq!(
        install_blocker(&snap),
        Some(InstallBlocker::Managed(ManagedInstall::Snap))
    );
    assert_eq!(
        install_blocker(&environment_with_exe(
            "/tmp/.mount_Genesis123/usr/bin/genesis"
        )),
        Some(InstallBlocker::Managed(ManagedInstall::AppImage))
    );
    let mut appimage = environment_with_exe("/home/me/Genesis.AppImage");
    appimage.appimage = true;
    assert_eq!(
        install_blocker(&appimage),
        Some(InstallBlocker::Managed(ManagedInstall::AppImage))
    );

    // Cargo build trees.
    assert_eq!(
        install_blocker(&environment_with_exe("/repo/target/debug/genesis")),
        Some(InstallBlocker::CargoBuild)
    );
    assert_eq!(
        install_blocker(&environment_with_exe(
            "/repo/target/x86_64-unknown-linux-gnu/release/genesis"
        )),
        Some(InstallBlocker::CargoBuild)
    );

    // A normal, writable install stays on the self-updatable path.
    assert_eq!(install_blocker(&updatable_environment()), None);
}

#[cfg(target_os = "macos")]
#[test]
fn a_macos_binary_outside_an_app_bundle_is_not_updatable() {
    assert_eq!(
        install_blocker(&environment_with_exe("/usr/local/bin/genesis")),
        Some(InstallBlocker::NotAppBundle)
    );
}

#[cfg(unix)]
#[test]
fn a_read_only_install_directory_is_not_updatable() {
    let (environment, parent) = read_only_environment("probe");
    if directory_is_writable(&parent) {
        // Root ignores directory permissions, so there is nothing to test.
        restore_permissions(&parent);
        let _ = fs::remove_dir_all(&parent);
        return;
    }
    assert_eq!(
        install_blocker(&environment),
        Some(InstallBlocker::ReadOnly(parent.clone()))
    );
    assert!(
        InstallBlocker::ReadOnly(parent.clone())
            .message()
            .contains("not writable")
    );
    restore_permissions(&parent);
    let _ = fs::remove_dir_all(&parent);
}

#[test]
fn blocker_messages_tell_the_user_what_to_do() {
    assert!(
        InstallBlocker::Managed(ManagedInstall::Flatpak)
            .message()
            .contains("Flatpak")
    );
    assert!(
        InstallBlocker::Managed(ManagedInstall::Snap)
            .message()
            .contains("Snap")
    );
    assert!(
        InstallBlocker::Managed(ManagedInstall::AppImage)
            .message()
            .contains("AppImage")
    );
    assert!(InstallBlocker::CargoBuild.message().contains("Cargo build"));
    #[cfg(target_os = "macos")]
    assert!(
        InstallBlocker::NotAppBundle
            .message()
            .contains("app bundle")
    );
}

/// Two or more simulated hourly ticks of the silent auto-update loop must
/// perform zero downloads and show zero toasts for an install that cannot
/// update itself.
fn assert_silent_auto_check_stays_quiet(cx: &mut TestAppContext, environment: InstallEnvironment) {
    cx.update(gpui_kit::init);
    let source = Arc::new(FakeSource::with_release("0.2.0"));
    let controller = update_controller_in(cx, &source, environment);
    let toasts = record_toasts(&controller, cx);

    for iteration in 0..3 {
        controller.update(cx, |controller, cx| {
            controller.check(CheckNotice::Silent, true, cx)
        });
        cx.run_until_parked();

        assert_eq!(source.checks.load(Ordering::SeqCst), iteration + 1);
        assert_eq!(
            source.installs.load(Ordering::SeqCst),
            0,
            "iteration {iteration}: an unmanageable install must not be downloaded"
        );
        {
            let recorded = toasts.lock().unwrap();
            assert!(
                recorded.is_empty(),
                "iteration {iteration}: a silent check must not toast: {recorded:?}"
            );
        }
        controller.update(cx, |controller, _| {
            assert!(
                matches!(controller.status, UpdateStatus::ManagedExternally),
                "iteration {iteration}: expected ManagedExternally, got {:?}",
                controller.status
            );
        });
    }
}

#[gpui_kit::test]
fn flatpak_install_is_never_downloaded_by_the_silent_loop(cx: &mut TestAppContext) {
    assert_silent_auto_check_stays_quiet(cx, environment_with_exe("/app/bin/genesis"));
}

#[gpui_kit::test]
fn snap_install_is_never_downloaded_by_the_silent_loop(cx: &mut TestAppContext) {
    assert_silent_auto_check_stays_quiet(cx, environment_with_exe("/snap/genesis/12/bin/genesis"));
}

#[gpui_kit::test]
fn appimage_install_is_never_downloaded_by_the_silent_loop(cx: &mut TestAppContext) {
    assert_silent_auto_check_stays_quiet(
        cx,
        environment_with_exe("/tmp/.mount_Genesis123/usr/bin/genesis"),
    );
}

#[gpui_kit::test]
fn cargo_build_is_never_downloaded_by_the_silent_loop(cx: &mut TestAppContext) {
    assert_silent_auto_check_stays_quiet(cx, environment_with_exe("/repo/target/debug/genesis"));
}

#[cfg(unix)]
#[gpui_kit::test]
fn read_only_install_is_never_downloaded_by_the_silent_loop(cx: &mut TestAppContext) {
    let (environment, parent) = read_only_environment("loop");
    if !directory_is_writable(&parent) {
        assert_silent_auto_check_stays_quiet(cx, environment);
    }
    restore_permissions(&parent);
    let _ = fs::remove_dir_all(&parent);
}

#[gpui_kit::test]
fn a_manual_check_reports_a_blocked_update_and_the_reason(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let source = Arc::new(FakeSource::with_release("0.2.0"));
    let controller = update_controller_in(cx, &source, environment_with_exe("/app/bin/genesis"));
    let toasts = record_toasts(&controller, cx);

    controller.update(cx, |controller, cx| {
        controller.check(CheckNotice::Toast, false, cx)
    });
    cx.run_until_parked();

    assert_eq!(source.installs.load(Ordering::SeqCst), 0);
    controller.update(cx, |controller, _| {
        assert!(matches!(controller.status, UpdateStatus::ManagedExternally));
    });
    let recorded = toasts.lock().unwrap();
    let last = recorded
        .last()
        .expect("manual check should report the update");
    assert_eq!(last.kind, StatusKind::Info);
    assert_eq!(last.action, None, "a blocked update must not offer Install");
    assert!(last.message.contains("0.2.0"), "{}", last.message);
    assert!(last.message.contains("Flatpak"), "{}", last.message);
}

#[cfg(unix)]
#[gpui_kit::test]
fn a_manual_check_reports_a_read_only_install_and_does_not_download(cx: &mut TestAppContext) {
    let (environment, parent) = read_only_environment("manual");
    if directory_is_writable(&parent) {
        restore_permissions(&parent);
        let _ = fs::remove_dir_all(&parent);
        return;
    }
    cx.update(gpui_kit::init);
    let source = Arc::new(FakeSource::with_release("0.2.0"));
    let controller = update_controller_in(cx, &source, environment);
    let toasts = record_toasts(&controller, cx);

    // A manual check with auto-update on must still report the update and
    // why it cannot be installed, without downloading.
    controller.update(cx, |controller, cx| {
        controller.check(CheckNotice::Toast, true, cx)
    });
    cx.run_until_parked();

    assert_eq!(source.installs.load(Ordering::SeqCst), 0);
    controller.update(cx, |controller, _| {
        assert!(matches!(controller.status, UpdateStatus::ManagedExternally));
    });
    {
        let recorded = toasts.lock().unwrap();
        let last = recorded
            .last()
            .expect("manual check should report the update");
        assert!(last.message.contains("0.2.0"), "{}", last.message);
        assert!(last.message.contains("not writable"), "{}", last.message);
    }
    restore_permissions(&parent);
    let _ = fs::remove_dir_all(&parent);
}

#[gpui_kit::test]
fn a_permanent_failure_is_skipped_until_a_newer_release(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let source = Arc::new(FakeSource::permanently_failing_install(
        "could not replace /usr/local/bin/genesis (permission denied)",
    ));
    let controller = update_controller(cx, &source);
    let toasts = record_toasts(&controller, cx);

    // First silent tick: one download and one error toast, no "downloading"
    // progress toast.
    controller.update(cx, |controller, cx| {
        controller.check(CheckNotice::Silent, true, cx)
    });
    cx.run_until_parked();
    assert_eq!(source.installs.load(Ordering::SeqCst), 1);
    {
        let recorded = toasts.lock().unwrap();
        assert_eq!(
            recorded.len(),
            1,
            "silent install must not toast progress: {recorded:?}"
        );
        assert_eq!(recorded[0].kind, StatusKind::Error);
        assert!(recorded[0].message.contains("permission denied"));
    }
    controller.update(cx, |controller, _| {
        assert!(matches!(controller.status, UpdateStatus::Error));
    });

    // Later silent ticks skip the failed release: no download, no toast.
    for _ in 0..2 {
        controller.update(cx, |controller, cx| {
            controller.check(CheckNotice::Silent, true, cx)
        });
        cx.run_until_parked();
    }
    assert_eq!(source.installs.load(Ordering::SeqCst), 1);
    assert_eq!(toasts.lock().unwrap().len(), 1);
    controller.update(cx, |controller, _| {
        assert!(matches!(controller.status, UpdateStatus::InstallFailed));
    });

    // A newer release is attempted again and can succeed.
    source.set_release("0.3.0");
    source.clear_install_errors();
    controller.update(cx, |controller, cx| {
        controller.check(CheckNotice::Silent, true, cx)
    });
    cx.run_until_parked();
    assert_eq!(source.installs.load(Ordering::SeqCst), 2);
    controller.update(cx, |controller, _| {
        assert!(matches!(controller.status, UpdateStatus::Ready { .. }));
    });
}

#[gpui_kit::test]
fn a_manual_check_retries_a_permanently_failed_release(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let source = Arc::new(FakeSource::permanently_failing_install("read-only install"));
    let controller = update_controller(cx, &source);
    let toasts = record_toasts(&controller, cx);

    controller.update(cx, |controller, cx| {
        controller.check(CheckNotice::Silent, true, cx)
    });
    cx.run_until_parked();
    assert_eq!(source.installs.load(Ordering::SeqCst), 1);

    controller.update(cx, |controller, cx| {
        controller.check(CheckNotice::Silent, true, cx)
    });
    cx.run_until_parked();
    assert_eq!(
        source.installs.load(Ordering::SeqCst),
        1,
        "a background check skips the permanently failed release"
    );

    controller.update(cx, |controller, cx| {
        controller.check(CheckNotice::Toast, true, cx)
    });
    cx.run_until_parked();
    assert_eq!(
        source.installs.load(Ordering::SeqCst),
        2,
        "a manual check may try the same release again"
    );
    let recorded = toasts.lock().unwrap();
    let last = recorded.last().unwrap();
    assert_eq!(last.kind, StatusKind::Error);
    assert!(last.message.contains("read-only install"));
}

#[gpui_kit::test]
fn a_transient_failure_backs_off_before_retrying(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let source = Arc::new(FakeSource::failing_install("network unreachable"));
    let controller = update_controller(cx, &source);
    let toasts = record_toasts(&controller, cx);

    // First silent tick: one download and one error toast.
    controller.update(cx, |controller, cx| {
        controller.check(CheckNotice::Silent, true, cx)
    });
    cx.run_until_parked();
    assert_eq!(source.installs.load(Ordering::SeqCst), 1);
    assert_eq!(toasts.lock().unwrap().len(), 1);

    // Next silent tick backs off: no download, no new toast.
    controller.update(cx, |controller, cx| {
        controller.check(CheckNotice::Silent, true, cx)
    });
    cx.run_until_parked();
    assert_eq!(source.installs.load(Ordering::SeqCst), 1);
    assert_eq!(toasts.lock().unwrap().len(), 1);
    controller.update(cx, |controller, _| {
        assert!(matches!(controller.status, UpdateStatus::RetryPending));
    });

    // The tick after that retries, without toasting the same release again.
    controller.update(cx, |controller, cx| {
        controller.check(CheckNotice::Silent, true, cx)
    });
    cx.run_until_parked();
    assert_eq!(source.installs.load(Ordering::SeqCst), 2);
    assert_eq!(toasts.lock().unwrap().len(), 1);

    // A manual check retries immediately and reports the failure.
    controller.update(cx, |controller, cx| {
        controller.check(CheckNotice::Toast, true, cx)
    });
    cx.run_until_parked();
    assert_eq!(source.installs.load(Ordering::SeqCst), 3);
    let recorded = toasts.lock().unwrap();
    let last = recorded.last().unwrap();
    assert_eq!(last.kind, StatusKind::Error);
    assert!(last.message.contains("network unreachable"));
}

#[gpui_kit::test]
fn a_successful_silent_update_skips_the_downloading_toast(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let source = Arc::new(FakeSource::with_release("0.2.0"));
    let controller = update_controller(cx, &source);
    let toasts = record_toasts(&controller, cx);

    controller.update(cx, |controller, cx| {
        controller.check(CheckNotice::Silent, true, cx)
    });
    cx.run_until_parked();

    assert_eq!(source.installs.load(Ordering::SeqCst), 1);
    controller.update(cx, |controller, _| {
        assert!(matches!(controller.status, UpdateStatus::Ready { .. }));
    });
    let recorded = toasts.lock().unwrap();
    assert_eq!(
        recorded.len(),
        1,
        "only the result toast is expected: {recorded:?}"
    );
    assert!(!recorded[0].message.contains("Downloading"));
    assert_eq!(recorded[0].kind, StatusKind::Success);
    assert_eq!(recorded[0].action, Some(UpdateAction::Restart));
}

#[test]
fn permanent_install_errors_are_marked_across_context() {
    let error = permanent_install_error("read-only").context("could not install the update");
    assert!(is_permanent_install_error(&error));
    let transient = anyhow!("network unreachable");
    assert!(!is_permanent_install_error(&transient));
}

#[test]
fn a_bailed_install_cleans_up_the_temp_workspace() {
    let mut workspace = TempWorkspace::new().unwrap();
    let path = workspace.path.clone();
    fs::create_dir_all(path.join("extracted")).unwrap();
    fs::write(path.join("extracted/genesis"), b"payload").unwrap();
    fs::write(path.join("archive.zip"), b"archive").unwrap();
    workspace.cleanup();
    assert!(!path.exists(), "no archive or extracted files may remain");
}

// ---------------------------------------------------------------------------
// Quit gate: a quit requested while an update install runs waits until the
// install finishes (CR-D-21).
// ---------------------------------------------------------------------------

fn leaked_gate() -> &'static QuitGate {
    Box::leak(Box::new(QuitGate::new()))
}

#[test]
fn a_quit_with_no_install_runs_immediately() {
    let gate = leaked_gate();
    assert!(!gate.install_in_progress());
    assert_eq!(gate.request_quit(), QuitWhen::Now);
    assert_eq!(
        gate.take_deferred_quit(),
        None,
        "an immediate quit leaves nothing deferred"
    );
}

#[test]
fn a_quit_during_an_install_waits_for_the_install_to_end() {
    let gate = leaked_gate();
    let guard = gate.guard();
    assert!(gate.install_in_progress());

    assert_eq!(gate.request_quit(), QuitWhen::AfterInstall);
    assert_eq!(
        gate.take_deferred_quit(),
        None,
        "the quit must not run while the install is still running"
    );

    drop(guard);
    assert!(!gate.install_in_progress());
    assert_eq!(
        gate.take_deferred_quit(),
        Some(DeferredQuit::InApp),
        "the deferred quit runs once the install ends"
    );
    assert_eq!(
        gate.take_deferred_quit(),
        None,
        "the deferred quit runs only once"
    );
}

#[test]
fn nested_install_scopes_only_reopen_the_gate_when_the_last_one_ends() {
    let gate = leaked_gate();
    // The update controller holds one scope around the whole install and
    // install_payload holds another around the bundle swap.
    let controller = gate.guard();
    let payload = gate.guard();
    assert_eq!(gate.request_quit(), QuitWhen::AfterInstall);

    drop(payload);
    assert!(
        gate.install_in_progress(),
        "the controller's scope is still open"
    );
    assert_eq!(gate.take_deferred_quit(), None);

    drop(controller);
    assert!(!gate.install_in_progress());
    assert_eq!(gate.take_deferred_quit(), Some(DeferredQuit::InApp));
}

#[test]
fn a_failed_install_reopens_the_gate_and_still_quits() {
    let gate = leaked_gate();
    let install = || -> Result<(), &'static str> {
        let _guard = gate.guard();
        assert_eq!(gate.request_quit(), QuitWhen::AfterInstall);
        Err("disk full")
    };

    assert_eq!(install(), Err("disk full"));
    assert!(
        !gate.install_in_progress(),
        "an error must not leave the gate closed"
    );
    assert_eq!(
        gate.take_deferred_quit(),
        Some(DeferredQuit::InApp),
        "the deferred quit must still run after a failed install"
    );
}

#[test]
fn a_panicking_install_reopens_the_gate_and_still_quits() {
    let gate = leaked_gate();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = gate.guard();
        assert_eq!(gate.request_quit(), QuitWhen::AfterInstall);
        panic!("install blew up");
    }));

    assert!(outcome.is_err());
    assert!(
        !gate.install_in_progress(),
        "the guard must release while unwinding"
    );
    assert_eq!(
        gate.take_deferred_quit(),
        Some(DeferredQuit::InApp),
        "a pending quit must still run after a panic"
    );
}

#[test]
fn a_quit_after_the_install_ended_runs_immediately_and_consumes_the_request() {
    let gate = leaked_gate();
    let guard = gate.guard();
    assert_eq!(gate.request_quit(), QuitWhen::AfterInstall);
    drop(guard);

    // The user asks to quit again before the deferred quit is taken: it runs
    // immediately, and the finished install's end must not quit a second time.
    assert_eq!(gate.request_quit(), QuitWhen::Now);
    assert_eq!(gate.take_deferred_quit(), None);
}

#[test]
fn a_native_terminate_with_no_install_proceeds_immediately() {
    let gate = leaked_gate();
    assert_eq!(gate.request_native_terminate(), QuitWhen::Now);
    assert_eq!(
        gate.take_deferred_quit(),
        None,
        "an immediate terminate leaves nothing deferred"
    );
}

#[test]
fn a_native_terminate_during_an_install_waits_and_is_answered_after() {
    let gate = leaked_gate();
    let guard = gate.guard();
    assert_eq!(gate.request_native_terminate(), QuitWhen::AfterInstall);
    assert_eq!(
        gate.take_deferred_quit(),
        None,
        "AppKit must wait while the install is still running"
    );

    drop(guard);
    assert_eq!(
        gate.take_deferred_quit(),
        Some(DeferredQuit::NativeTerminate),
        "the waiting AppKit request is answered once the install ends"
    );
    assert_eq!(
        gate.take_deferred_quit(),
        None,
        "the waiting request is answered only once"
    );
}

#[test]
fn a_native_terminate_wins_over_an_in_app_quit_requested_during_the_install() {
    let gate = leaked_gate();
    let guard = gate.guard();
    assert_eq!(gate.request_quit(), QuitWhen::AfterInstall);
    assert_eq!(gate.request_native_terminate(), QuitWhen::AfterInstall);
    drop(guard);
    assert_eq!(
        gate.take_deferred_quit(),
        Some(DeferredQuit::NativeTerminate),
        "AppKit is waiting for a reply, so it is answered instead of quitting twice"
    );
}

#[test]
fn a_native_terminate_after_the_install_ended_runs_immediately_and_consumes_the_request() {
    let gate = leaked_gate();
    let guard = gate.guard();
    assert_eq!(gate.request_quit(), QuitWhen::AfterInstall);
    drop(guard);

    // AppKit asks again once the install is over: termination proceeds now,
    // and the finished install's end must not answer a second time.
    assert_eq!(gate.request_native_terminate(), QuitWhen::Now);
    assert_eq!(gate.take_deferred_quit(), None);
}

#[gpui_kit::test]
fn a_quit_requested_during_an_install_is_performed_when_the_install_finishes(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    let gate = leaked_gate();
    let (source, answer) = FakeSource::asking_to_quit_during_install("0.2.0", gate);
    let source = Arc::new(source);
    let (controller, _) = update_controller_with_gate(cx, &source, gate);
    let _toasts = record_toasts(&controller, cx);

    controller.update(cx, |controller, cx| {
        controller.check(CheckNotice::Toast, true, cx)
    });
    cx.run_until_parked();

    assert_eq!(source.installs.load(Ordering::SeqCst), 1);
    assert_eq!(
        *answer.lock().unwrap(),
        Some(QuitWhen::AfterInstall),
        "a quit during the install must be deferred, not carried out"
    );
    assert!(
        !gate.install_in_progress(),
        "the install scope must end with the install"
    );
    assert!(
        gate.take_deferred_quit().is_none(),
        "the controller must have taken the deferred quit and performed it"
    );
    controller.update(cx, |controller, _| {
        assert!(matches!(controller.status, UpdateStatus::Ready { .. }));
    });
}

/// Closing the last window drops the `GenesisApp` and with it the
/// `UpdateController` while its detached install task is still running. The
/// task keeps only a weak entity and the `AsyncApp`, so it must still finish
/// the install and take the deferred quit.
#[gpui_kit::test]
fn a_quit_requested_during_an_install_runs_after_the_controller_is_gone(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let gate = leaked_gate();
    let (source, answer) = FakeSource::asking_to_quit_during_install("0.2.0", gate);
    let source = Arc::new(source);
    let (controller, _) = update_controller_with_gate(cx, &source, gate);
    let _toasts = record_toasts(&controller, cx);

    // Make the update available first, then start the install synchronously:
    // `install` takes the quit gate and spawns the detached install task.
    controller.update(cx, |controller, cx| {
        controller.check(CheckNotice::Silent, false, cx)
    });
    cx.run_until_parked();
    controller.update(cx, |controller, cx| controller.install(cx));

    let weak = controller.downgrade();
    drop(controller);
    assert!(
        weak.upgrade().is_none(),
        "the controller entity must be released with the last window"
    );
    cx.run_until_parked();

    assert_eq!(source.installs.load(Ordering::SeqCst), 1);
    assert_eq!(
        *answer.lock().unwrap(),
        Some(QuitWhen::AfterInstall),
        "the install must still have asked to quit while it ran"
    );
    assert!(
        !gate.install_in_progress(),
        "the install scope must end even after the controller is dropped"
    );
    assert!(
        gate.take_deferred_quit().is_none(),
        "the detached install task must still take and perform the deferred quit"
    );
}

#[gpui_kit::test]
fn a_quit_requested_during_a_failed_install_is_still_performed(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let gate = leaked_gate();
    let (source, answer) = FakeSource::asking_to_quit_during_install("0.2.0", gate);
    *source.install_error.lock().unwrap() = Some("disk full".into());
    let source = Arc::new(source);
    let (controller, _) = update_controller_with_gate(cx, &source, gate);
    let _toasts = record_toasts(&controller, cx);

    controller.update(cx, |controller, cx| {
        controller.check(CheckNotice::Toast, true, cx)
    });
    cx.run_until_parked();

    assert_eq!(source.installs.load(Ordering::SeqCst), 1);
    assert_eq!(*answer.lock().unwrap(), Some(QuitWhen::AfterInstall));
    controller.update(cx, |controller, _| {
        assert!(matches!(controller.status, UpdateStatus::Error));
    });
    assert!(
        !gate.install_in_progress(),
        "a failed install must not leave the gate closed"
    );
    assert!(
        gate.take_deferred_quit().is_none(),
        "the deferred quit must have been performed after the failure"
    );
}

#[gpui_kit::test]
fn an_install_without_a_quit_request_leaves_nothing_pending(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let gate = leaked_gate();
    let source = Arc::new(FakeSource::with_release("0.2.0"));
    let (controller, _) = update_controller_with_gate(cx, &source, gate);
    let _toasts = record_toasts(&controller, cx);

    controller.update(cx, |controller, cx| {
        controller.check(CheckNotice::Silent, true, cx)
    });
    cx.run_until_parked();

    assert_eq!(source.installs.load(Ordering::SeqCst), 1);
    assert!(!gate.install_in_progress());
    assert!(gate.take_deferred_quit().is_none());
}

/// The payload install holds its own install scope. When it fails early the
/// scope must still be released, or every later quit would be deferred.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn a_failed_payload_install_releases_the_quit_gate() {
    let dir = test_dir("payload-gate");
    // An empty directory is not an extracted app archive, so install_payload
    // fails early (and, on a cargo build, cannot install over itself anyway).
    let result = install_payload(&dir, &Version::parse("9.9.9").unwrap());
    assert!(result.is_err());
    assert!(
        !QUIT_GATE.install_in_progress(),
        "a failed install_payload must release the quit gate"
    );
    let _ = fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// CR-D-21: killing the install process at every step must leave a valid app
// bundle at the installed path (the old one or the new one).
//
// The install runs in a child process (this test binary, re-executed for the
// ignored `cr_d_21_install_child` test). Test-only pause points in `install.rs`
// (`kill_point`) announce each step and block, and the parent sends SIGKILL
// there — the same abrupt death macOS `terminate:` causes, but deterministic.
// The parent then inspects the installed path.
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
const CR_D_21_CHILD_TEST: &str = "update::tests::cr_d_21_install_child";

/// Child side of the kill harness. Does nothing unless spawned by the tests
/// below with a fixture root; runs the real `install_app_bundle` against the
/// fixture bundle and payload. A configured kill point makes the install pause
/// until the parent kills this process.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "child process of the CR-D-21 kill-at-every-step test"]
fn cr_d_21_install_child() {
    let root = std::env::var_os("GENESIS_CR_D_21_CHILD_ROOT")
        .expect("GENESIS_CR_D_21_CHILD_ROOT must be set by the CR-D-21 kill harness");
    let root = PathBuf::from(root);
    let bundle = root.join("Genesis.app");
    let new_app = root.join("payload").join("Genesis.app");
    let target = Version::parse("0.2.0").unwrap();
    let result = install_app_bundle(&bundle, &new_app, &target);
    let outcome = match &result {
        Ok(version) => format!("Ok({version})"),
        Err(error) => format!("Err({error:#})"),
    };
    fs::write(root.join("child-result.txt"), outcome).unwrap();
}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InstalledApp {
    Previous,
    New,
    Missing,
}

#[cfg(target_os = "macos")]
struct KillFixture {
    root: PathBuf,
    bundle: PathBuf,
    kill_dir: PathBuf,
}

#[cfg(target_os = "macos")]
impl KillFixture {
    fn new(tag: &str) -> Self {
        let root = test_dir(&format!("cr-d-21-kill-{tag}"));
        let bundle = fake_app_bundle(&root, "Genesis.app", "0.1.17");
        fake_app_bundle(&root.join("payload"), "Genesis.app", "0.2.0");
        let kill_dir = root.join("kill");
        fs::create_dir_all(&kill_dir).unwrap();
        Self {
            root,
            bundle,
            kill_dir,
        }
    }
}

#[cfg(target_os = "macos")]
fn cr_d_21_child_command(fixture: &KillFixture) -> std::process::Command {
    use std::process::{Command, Stdio};

    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", CR_D_21_CHILD_TEST, "--ignored", "--nocapture"])
        .env("GENESIS_CR_D_21_CHILD_ROOT", &fixture.root)
        .env("GENESIS_TEST_CR_D_21_KILL_DIR", &fixture.kill_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

/// Spawn the child install, wait for `point` to be reached, send SIGKILL, and
/// assert that the process really died from that signal. Returns its stderr
/// for diagnostics.
#[cfg(target_os = "macos")]
fn kill_child_at(fixture: &KillFixture, point: &str, force_unsupported: bool) -> String {
    use std::io::Read as _;
    use std::os::unix::process::ExitStatusExt as _;
    use std::time::{Duration, Instant};

    let mut command = cr_d_21_child_command(fixture);
    command.env("GENESIS_TEST_CR_D_21_KILL_AT", point);
    if force_unsupported {
        command.env("GENESIS_TEST_CR_D_21_FORCE_UNSUPPORTED", "1");
    }
    let mut child = command.spawn().expect("spawn the CR-D-21 child install");
    let marker = fixture.kill_dir.join(format!("reached-{point}"));
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if marker.exists() {
            break;
        }
        if let Some(status) = child.try_wait().expect("wait on the CR-D-21 child") {
            let mut stderr = String::new();
            if let Some(mut pipe) = child.stderr.take() {
                let _ = pipe.read_to_string(&mut stderr);
            }
            panic!("the install exited ({status}) before reaching {point}: {stderr}");
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the install to reach {point}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    child.kill().expect("send SIGKILL to the CR-D-21 child");
    let output = child.wait_with_output().expect("collect the killed child");
    assert_eq!(
        output.status.signal(),
        Some(9),
        "the install must die from SIGKILL at {point}; status={:?}, stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// What a complete app bundle holds at the installed path, or `Missing` when
/// nothing is there. Any other contents are a corrupt bundle and fail.
#[cfg(target_os = "macos")]
fn installed_app(bundle: &Path) -> InstalledApp {
    match fs::read(bundle.join("Contents/MacOS/genesis")) {
        Ok(contents) if contents == b"genesis 0.1.17\n" => InstalledApp::Previous,
        Ok(contents) if contents == b"genesis 0.2.0\n" => InstalledApp::New,
        Ok(other) => panic!(
            "corrupt bundle contents at {}: {:?}",
            bundle.display(),
            String::from_utf8_lossy(&other)
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => InstalledApp::Missing,
        Err(error) => panic!("could not read {}: {error}", bundle.display()),
    }
}

#[cfg(target_os = "macos")]
fn assert_installed_bundle(bundle: &Path, expected: InstalledApp) {
    let installed = installed_app(bundle);
    assert_eq!(
        installed,
        expected,
        "unexpected state at the installed path {}",
        bundle.display()
    );
    assert_ne!(
        installed,
        InstalledApp::Missing,
        "no app bundle at the installed path {}",
        bundle.display()
    );
    let version = installed_app_version(bundle)
        .unwrap_or_else(|| panic!("{} has no readable Info.plist version", bundle.display()));
    let wanted = match installed {
        InstalledApp::Previous => "0.1.17",
        InstalledApp::New => "0.2.0",
        InstalledApp::Missing => unreachable!(),
    };
    assert_eq!(version, Version::parse(wanted).unwrap());
    assert!(bundle.join("Contents/MacOS/genesis").is_file());
}

/// A control run: the same child install with no kill point completes and
/// replaces the old bundle with the new one. This also proves the harness can
/// drive the real install to completion.
#[cfg(target_os = "macos")]
#[test]
fn cr_d_21_control_install_without_a_kill_installs_the_new_bundle() {
    use std::time::{Duration, Instant};

    let fixture = KillFixture::new("control");
    let mut child = cr_d_21_child_command(&fixture)
        .spawn()
        .expect("spawn the CR-D-21 control install");
    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .expect("wait on the CR-D-21 control install")
        {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "the control install did not finish in time"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(status.success(), "the control install failed: {status}");
    let result = fs::read_to_string(fixture.root.join("child-result.txt")).unwrap();
    assert!(
        result.starts_with("Ok(0.2.0"),
        "the control install must succeed: {result}"
    );
    assert_installed_bundle(&fixture.bundle, InstalledApp::New);
    assert_eq!(
        leftover_staging_dirs(&fixture.root),
        Vec::<String>::new(),
        "a completed install must not leave staged bundles behind"
    );
    let _ = fs::remove_dir_all(&fixture.root);
}

/// On a filesystem where `RENAME_SWAP` is unavailable the update is refused
/// before the installed bundle is touched: the previous bundle stays at the
/// installed path, the staged copy is removed, and the error says how to
/// update instead.
#[cfg(target_os = "macos")]
#[test]
fn cr_d_21_an_unsupported_filesystem_refuses_the_update_with_the_previous_bundle_intact() {
    let fixture = KillFixture::new("unsupported-refusal");
    let mut command = cr_d_21_child_command(&fixture);
    command.env("GENESIS_TEST_CR_D_21_FORCE_UNSUPPORTED", "1");
    let output = command.output().expect("run the CR-D-21 refusal install");
    assert!(
        output.status.success(),
        "the child install test must not panic: {}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let result = fs::read_to_string(fixture.root.join("child-result.txt")).unwrap();
    assert!(
        result.contains("does not support atomic app updates"),
        "the refusal must explain why the update did not run: {result}"
    );
    assert!(
        result.contains("install.sh"),
        "the refusal must say how to update instead: {result}"
    );
    assert_installed_bundle(&fixture.bundle, InstalledApp::Previous);
    assert_eq!(
        leftover_staging_dirs(&fixture.root),
        Vec::<String>::new(),
        "a refused update must remove its staged bundle"
    );
    let _ = fs::remove_dir_all(&fixture.root);
}

/// Kill the install at every step of the macOS sequence — staging, the atomic
/// exchange, and cleanup of the previous bundle. After every kill a complete
/// bundle must exist at the installed path: the previous bundle before the
/// exchange, the new one after it, never nothing.
#[cfg(target_os = "macos")]
#[test]
fn cr_d_21_killing_the_install_at_every_step_leaves_a_valid_bundle_installed() {
    for (point, expected) in [
        ("before-stage", InstalledApp::Previous),
        ("staged", InstalledApp::Previous),
        ("before-swap", InstalledApp::Previous),
        ("after-swap", InstalledApp::New),
        ("swapped", InstalledApp::New),
        ("cleaned", InstalledApp::New),
    ] {
        let fixture = KillFixture::new(&format!("atomic-{point}"));
        kill_child_at(&fixture, point, false);
        assert_installed_bundle(&fixture.bundle, expected);
        let _ = fs::remove_dir_all(&fixture.root);
    }
}

/// Filesystems without `RENAME_SWAP` no longer use a move-aside fallback:
/// moving the installed bundle aside is exactly the window that could leave
/// `Genesis.app` missing with no launched app left to recover it (CR-D-21).
/// The update is refused before the installed bundle is moved instead.
///
/// Killing the unsupported install at every step that exists — before
/// staging, after staging, and after the swap was refused (the point where
/// the old fallback used to move the bundle aside) — must leave the previous
/// bundle valid and launchable at the installed path.
#[cfg(target_os = "macos")]
#[test]
fn cr_d_21_unsupported_swap_kills_leave_the_previous_bundle_installed() {
    for point in ["before-stage", "staged", "swap-unsupported"] {
        let fixture = KillFixture::new(&format!("unsupported-{point}"));
        kill_child_at(&fixture, point, true);
        assert_installed_bundle(&fixture.bundle, InstalledApp::Previous);
        if point == "swap-unsupported" {
            assert_eq!(
                leftover_staging_dirs(&fixture.root),
                Vec::<String>::new(),
                "the refused update must clean its staged bundle before reporting"
            );
        }
        let _ = fs::remove_dir_all(&fixture.root);
    }
}

// ---------------------------------------------------------------------------
// CR-D-25: an install interrupted by a force quit, crash, or SIGKILL must not
// leak its temp workspace or staged app copy. The next start, and the next
// install, sweep artifacts left by a process that died before its destructors
// ran.
// ---------------------------------------------------------------------------

/// Suffix shaped like the `{pid}-{nanos}-{counter}` staging names, unique per
/// call within this process.
fn unique_test_suffix() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    format!("{}-{nanos}-0", std::process::id())
}

/// Path for a temp workspace directory that does not exist yet.
fn temp_workspace_path(pid: u32) -> PathBuf {
    let mut nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    loop {
        let path = std::env::temp_dir().join(format!("{}-update-{pid}-{nanos}", brand::NAME));
        if !path.exists() {
            return path;
        }
        nanos += 1;
    }
}

/// A pid that is guaranteed not to name a running process: spawn a short-lived
/// child and reap it so the kernel is done with the number.
#[cfg(unix)]
fn dead_pid() -> u32 {
    let mut child = std::process::Command::new("true")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn a short-lived process");
    let pid = child.id();
    child.wait().expect("reap the short-lived process");
    pid
}

#[cfg(unix)]
#[test]
fn cr_d_25_a_workspace_from_a_dead_process_is_swept() {
    let path = temp_workspace_path(dead_pid());
    fs::create_dir_all(path.join("extracted")).unwrap();
    fs::write(path.join("archive.zip"), vec![0u8; 4096]).unwrap();
    fs::write(path.join("extracted/genesis"), b"payload").unwrap();

    sweep_stale_temp_workspaces();

    assert!(
        !path.exists(),
        "an abandoned workspace must be swept: {}",
        path.display()
    );
}

#[cfg(unix)]
#[test]
fn cr_d_25_creating_a_workspace_sweeps_abandoned_ones_first() {
    let stale = temp_workspace_path(dead_pid());
    fs::create_dir_all(stale.join("extracted")).unwrap();
    fs::write(stale.join("archive.zip"), b"downloaded").unwrap();

    let workspace = TempWorkspace::new().unwrap();

    assert!(
        !stale.exists(),
        "starting an install must sweep earlier abandoned workspaces"
    );
    assert!(workspace.path.exists());
    assert!(
        workspace.path.join(".lock").exists(),
        "a live workspace holds an owner lock"
    );
    let fresh = workspace.path.clone();
    drop(workspace);
    assert!(!fresh.exists());
}

#[test]
fn cr_d_25_a_live_workspace_is_not_swept() {
    let workspace = TempWorkspace::new().unwrap();
    fs::write(workspace.path.join("partial-download"), b"in flight").unwrap();

    sweep_stale_temp_workspaces();

    assert!(
        workspace.path.exists(),
        "a workspace locked by a live install must survive a sweep"
    );
    let path = workspace.path.clone();
    drop(workspace);
    assert!(!path.exists(), "dropping the workspace still removes it");
}

#[test]
fn cr_d_25_an_unlocked_workspace_lock_marks_the_workspace_abandoned() {
    // The kernel releases a dead process's lock, so an acquirable lock means
    // the owner is gone even when its pid (or a reused one) is in the name.
    let path = temp_workspace_path(std::process::id());
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join(".lock"), b"").unwrap();
    fs::write(path.join("archive.zip"), b"partial").unwrap();

    sweep_stale_temp_workspaces();

    assert!(!path.exists(), "the abandoned workspace must be reclaimed");
}

#[test]
fn cr_d_25_temp_directories_that_are_not_workspaces_are_left_alone() {
    let test_directory = test_dir("not-a-workspace");
    let non_workspace_name =
        std::env::temp_dir().join(format!("{}-update-notapid-123456789", brand::NAME));
    fs::create_dir_all(&non_workspace_name).unwrap();

    sweep_stale_temp_workspaces();

    assert!(
        test_directory.exists(),
        "a test directory is not an update workspace"
    );
    assert!(
        non_workspace_name.exists(),
        "a directory whose name is not pid-nanos shaped is not an update workspace"
    );
    let _ = fs::remove_dir_all(&test_directory);
    let _ = fs::remove_dir_all(&non_workspace_name);
}

#[test]
fn cr_d_25_staged_update_artifacts_are_swept_and_other_entries_are_kept() {
    let dir = test_dir("staged-sweep");
    let suffix = unique_test_suffix();
    let staged_app = dir.join(format!(".{}-update-{suffix}.app", brand::NAME));
    let staged_binary = dir.join(format!(".{}-update-{suffix}", brand::NAME));
    let probe = dir.join(format!(".{}-update-probe-{suffix}", brand::NAME));
    let legacy_stage = dir.join(format!(".{}-update-12345.app", brand::NAME));
    let legacy_backup = dir.join(format!(".{}-backup-12345.app", brand::NAME));
    for app in [&staged_app, &legacy_stage, &legacy_backup] {
        fs::create_dir_all(app.join("Contents")).unwrap();
        fs::write(app.join("Contents/payload"), b"copy").unwrap();
    }
    fs::write(&staged_binary, b"binary").unwrap();
    fs::write(&probe, b"").unwrap();

    let installed = dir.join("Genesis.app");
    fs::create_dir_all(&installed).unwrap();
    let lock = dir.join(format!(".{}-install.lock", brand::NAME));
    fs::write(&lock, b"").unwrap();
    let unrelated = dir.join(format!(".{}-update-notes.txt", brand::NAME));
    fs::write(&unrelated, b"keep").unwrap();

    sweep_stale_staged_artifacts(&dir);

    for gone in [
        &staged_app,
        &staged_binary,
        &probe,
        &legacy_stage,
        &legacy_backup,
    ] {
        assert!(
            !gone.exists(),
            "a staging artifact must be swept: {}",
            gone.display()
        );
    }
    assert!(installed.exists());
    assert!(lock.exists());
    assert!(
        unrelated.exists(),
        "an entry that is not a staging artifact must be kept"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// An install environment shaped like a real in-place install under `dir`.
fn fake_install_environment(dir: &Path) -> InstallEnvironment {
    #[cfg(target_os = "macos")]
    let exe = {
        let macos = dir.join("Genesis.app/Contents/MacOS");
        fs::create_dir_all(&macos).unwrap();
        macos.join("genesis")
    };
    #[cfg(not(target_os = "macos"))]
    let exe = dir.join("genesis");
    InstallEnvironment {
        exe,
        appimage: false,
        flatpak: false,
        snap: false,
    }
}

#[test]
fn cr_d_25_startup_sweep_removes_an_abandoned_workspace_and_staged_copy() {
    let dir = test_dir("startup-sweep");
    let environment = fake_install_environment(&dir);
    let staged = dir.join(format!(
        ".{}-update-{}.app",
        brand::NAME,
        unique_test_suffix()
    ));
    fs::create_dir_all(staged.join("Contents")).unwrap();
    fs::write(staged.join("Contents/payload"), b"old copy").unwrap();
    #[cfg(unix)]
    let workspace = {
        let workspace = temp_workspace_path(dead_pid());
        fs::create_dir_all(&workspace).unwrap();
        fs::write(workspace.join("archive.zip"), b"download").unwrap();
        workspace
    };

    sweep_stale_update_artifacts(&environment);

    assert!(!staged.exists(), "the staged copy must be swept at startup");
    #[cfg(unix)]
    assert!(
        !workspace.exists(),
        "the temp workspace must be swept at startup"
    );
    let lock = dir.join(format!(".{}-install.lock", brand::NAME));
    assert!(
        lock.exists(),
        "the install lock marks the directory as safe to sweep"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cr_d_25_startup_sweep_leaves_a_running_installers_staging_area_alone() {
    let dir = test_dir("startup-sweep-live");
    let environment = fake_install_environment(&dir);
    let staged = dir.join(format!(
        ".{}-update-{}.app",
        brand::NAME,
        unique_test_suffix()
    ));
    fs::create_dir_all(staged.join("Contents")).unwrap();
    let lock = genesis_core::lock::FileLock::try_acquire(
        &dir.join(format!(".{}-install.lock", brand::NAME)),
    )
    .unwrap()
    .expect("the test holds the install lock");

    sweep_stale_update_artifacts(&environment);

    assert!(
        staged.exists(),
        "a running installer owns its staging area and must keep it"
    );
    drop(lock);
    sweep_stale_update_artifacts(&environment);
    assert!(
        !staged.exists(),
        "once the install lock is free the stale copy is swept"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(target_os = "macos")]
#[test]
fn cr_d_25_next_install_sweeps_a_stale_staged_bundle_even_when_already_current() {
    let dir = test_dir("stale-stage-current");
    let bundle = fake_app_bundle(&dir, "Genesis.app", "0.2.0");
    let new_app = fake_app_bundle(&dir.join("extracted"), "Genesis.app", "0.1.17");
    let leftover = dir.join(format!(
        ".{}-update-{}.app",
        brand::NAME,
        unique_test_suffix()
    ));
    fs::create_dir_all(leftover.join("Contents")).unwrap();
    fs::write(leftover.join("Contents/payload"), b"old copy").unwrap();

    let result = install_app_bundle(&bundle, &new_app, &Version::parse("0.2.0").unwrap());

    assert_eq!(result.unwrap(), Version::parse("0.2.0").unwrap());
    assert_eq!(
        bundle_installed_version(&bundle),
        Some(Version::parse("0.2.0").unwrap())
    );
    assert_eq!(
        leftover_staging_dirs(&dir),
        Vec::<String>::new(),
        "an install that finds the bundle current must still sweep the leftover copy"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(target_os = "macos")]
#[test]
fn cr_d_25_a_missing_bundle_is_restored_from_a_legacy_backup_before_updating() {
    let dir = test_dir("legacy-backup-restore");
    let bundle = fake_app_bundle(&dir, "Genesis.app", "0.1.17");
    let backup = dir.join(format!(".{}-backup-12345.app", brand::NAME));
    fs::rename(&bundle, &backup).unwrap();
    let new_app = fake_app_bundle(&dir.join("extracted"), "Genesis.app", "0.2.0");

    let result = install_app_bundle(&bundle, &new_app, &Version::parse("0.2.0").unwrap());

    assert_eq!(result.unwrap(), Version::parse("0.2.0").unwrap());
    assert_installed_bundle(&bundle, InstalledApp::New);
    assert_eq!(
        leftover_staging_dirs(&dir),
        Vec::<String>::new(),
        "the restored backup and any remaining staging artifacts must be gone"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// Run the install child to completion with no kill point and return its exit
/// status.
#[cfg(target_os = "macos")]
fn run_install_child(fixture: &KillFixture) -> std::process::ExitStatus {
    use std::time::{Duration, Instant};

    let mut child = cr_d_21_child_command(fixture)
        .spawn()
        .expect("spawn the install child");
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(status) = child.try_wait().expect("wait on the install child") {
            return status;
        }
        assert!(
            Instant::now() < deadline,
            "the install child did not finish in time"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Killing the install after `ditto` staged the new bundle leaves a full
/// staged `.app` copy beside the installed one. The next install (a new
/// process with a new pid) must sweep that leak before staging its own copy.
#[cfg(target_os = "macos")]
#[test]
fn cr_d_25_a_killed_install_leaves_no_staged_copy_for_the_next_install_to_keep() {
    let fixture = KillFixture::new("cr-d-25-staged");
    kill_child_at(&fixture, "staged", false);
    assert_installed_bundle(&fixture.bundle, InstalledApp::Previous);
    assert_eq!(
        leftover_staging_dirs(&fixture.root).len(),
        1,
        "the killed install leaves its staged copy behind"
    );

    let status = run_install_child(&fixture);

    assert!(status.success(), "the next install must succeed: {status}");
    let result = fs::read_to_string(fixture.root.join("child-result.txt")).unwrap();
    assert!(result.starts_with("Ok(0.2.0"), "{result}");
    assert_installed_bundle(&fixture.bundle, InstalledApp::New);
    assert_eq!(
        leftover_staging_dirs(&fixture.root),
        Vec::<String>::new(),
        "the next install must sweep the staged copy the killed install leaked"
    );
    let _ = fs::remove_dir_all(&fixture.root);
}

/// Killing the install just after the atomic swap leaves the previous bundle
/// at the staging path. The next install sees the target already installed and
/// returns early; it must still sweep the leftover copy.
#[cfg(target_os = "macos")]
#[test]
fn cr_d_25_a_stage_left_after_the_swap_is_swept_when_the_bundle_is_already_current() {
    let fixture = KillFixture::new("cr-d-25-after-swap");
    kill_child_at(&fixture, "after-swap", false);
    assert_installed_bundle(&fixture.bundle, InstalledApp::New);
    assert_eq!(
        leftover_staging_dirs(&fixture.root).len(),
        1,
        "the killed install leaves the previous bundle at the staging path"
    );

    let status = run_install_child(&fixture);

    assert!(status.success(), "the next install must succeed: {status}");
    let result = fs::read_to_string(fixture.root.join("child-result.txt")).unwrap();
    assert!(
        result.starts_with("Ok(0.2.0"),
        "the already-current bundle must be kept: {result}"
    );
    assert_installed_bundle(&fixture.bundle, InstalledApp::New);
    assert_eq!(
        leftover_staging_dirs(&fixture.root),
        Vec::<String>::new(),
        "an early-returning install must still sweep the leftover staged bundle"
    );
    let _ = fs::remove_dir_all(&fixture.root);
}
