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
    permanent_error: Mutex<Option<String>>,
    checks: AtomicUsize,
    installs: AtomicUsize,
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
}

impl UpdateSource for FakeSource {
    fn check(&self, _current: &Version) -> Result<Option<UpdateInfo>> {
        self.checks.fetch_add(1, Ordering::SeqCst);
        Ok(self.release.lock().unwrap().clone())
    }

    fn install(&self, _info: &UpdateInfo, progress: Progress) -> Result<Relaunch> {
        self.installs.fetch_add(1, Ordering::SeqCst);
        if let Some(error) = self.permanent_error.lock().unwrap().as_deref() {
            return Err(permanent_install_error(error.to_string()));
        }
        if let Some(error) = self.install_error.lock().unwrap().as_deref() {
            return Err(anyhow!(error.to_string()));
        }
        let _ = progress.send((50, Some(100)));
        let _ = progress.send((100, Some(100)));
        Ok(Relaunch {
            executable: PathBuf::from("/nonexistent/genesis"),
            installed_version: None,
        })
    }
}

fn update_controller_in(
    cx: &mut TestAppContext,
    source: &Arc<FakeSource>,
    environment: InstallEnvironment,
) -> Entity<UpdateController> {
    let source: Arc<dyn UpdateSource> = source.clone();
    cx.new(move |_| {
        UpdateController::with_source(
            BuildInfo {
                version: "0.1.0",
                commit: "test",
            },
            source,
            environment,
        )
    })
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
#[test]
fn relaunch_asks_the_new_process_to_wait_for_the_instance_lock() {
    use std::os::unix::fs::PermissionsExt as _;
    use std::time::{Duration, Instant};

    let dir = test_dir("relaunch");
    let record = dir.join("args.txt");
    let script = dir.join("genesis");
    fs::write(
        &script,
        format!("#!/bin/sh\nprintf '%s' \"$*\" > '{}'\n", record.display()),
    )
    .unwrap();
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
        .filter(|name| name.starts_with(".genesis-update") || name.starts_with(".genesis-backup"))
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
