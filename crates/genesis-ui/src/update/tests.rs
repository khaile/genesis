use super::install::*;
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
    checks: AtomicUsize,
    installs: AtomicUsize,
}

impl FakeSource {
    fn with_release(version: &str) -> Self {
        Self {
            release: Mutex::new(Some(UpdateInfo {
                version: Version::parse(version).unwrap(),
                asset_name: "app.zip".into(),
                asset_url: "https://example.com/app.zip".into(),
                checksums_url: "https://example.com/SHA256SUMS".into(),
            })),
            ..Self::default()
        }
    }

    fn failing_install(error: &str) -> Self {
        Self {
            install_error: Mutex::new(Some(error.to_string())),
            ..Self::with_release("0.2.0")
        }
    }
}

impl UpdateSource for FakeSource {
    fn check(&self, _current: &Version) -> Result<Option<UpdateInfo>> {
        self.checks.fetch_add(1, Ordering::SeqCst);
        Ok(self.release.lock().unwrap().clone())
    }

    fn install(&self, _info: &UpdateInfo, progress: Progress) -> Result<Relaunch> {
        self.installs.fetch_add(1, Ordering::SeqCst);
        if let Some(error) = self.install_error.lock().unwrap().as_deref() {
            return Err(anyhow!(error.to_string()));
        }
        let _ = progress.send((50, Some(100)));
        let _ = progress.send((100, Some(100)));
        Ok(Relaunch {
            executable: PathBuf::from("/nonexistent/genesis"),
            app_bundle: None,
        })
    }
}

fn update_controller(
    cx: &mut TestAppContext,
    source: &Arc<FakeSource>,
) -> Entity<UpdateController> {
    let source: Arc<dyn UpdateSource> = source.clone();
    cx.new(move |_| {
        UpdateController::with_source(
            BuildInfo {
                version: "0.1.0",
                commit: "test",
            },
            source,
        )
    })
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
