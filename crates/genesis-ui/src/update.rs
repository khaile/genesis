//! Checking GitHub releases for newer versions and installing them in place.

use std::{sync::Arc, time::Duration};

use anyhow::{Context as _, Result, anyhow, bail};
use genesis_core::{
    brand,
    preferences::{PreferenceWriter, Preferences},
};
use gpui_kit::{
    Context, EventEmitter, IntoElement, ParentElement, Render, SharedString, Styled, Window, div,
    img, px,
};
use rust_i18n::t;
use semver::Version;
use serde::Deserialize;

use crate::app::{BuildInfo, StatusKind};
use crate::theme;

mod install;
mod quit;

use install::{
    InstallEnvironment, Relaunch, install_blocker, install_update, is_permanent_install_error,
    sweep_stale_update_artifacts,
};
#[cfg(target_os = "macos")]
pub use quit::install_macos_terminate_hook;
pub(crate) use quit::{QUIT_GATE, QuitGate};
pub use quit::{QuitWhen, request_quit};

/// Preference key for "update automatically".
const KEY_AUTO_UPDATE: &str = "update.auto_update";

/// Whether updates are checked, downloaded and installed automatically (at
/// launch and hourly). Off by default: installing a release replaces the
/// running app, so it is opt-in.
pub(crate) fn load_auto_update(prefs: &Preferences) -> bool {
    prefs
        .get(KEY_AUTO_UPDATE)
        .ok()
        .flatten()
        .map(|value| value != "0")
        .unwrap_or(false)
}

/// Persist the auto-update choice (`"1"` / `"0"`, like other boolean prefs).
///
/// `prefs` may be a live store or an atomic batch from
/// [`Preferences::write_batch`]; with a batch, the write becomes visible only
/// when the surrounding save commits.
pub(crate) fn save_auto_update(prefs: &impl PreferenceWriter, enabled: bool) -> Result<()> {
    prefs.set(KEY_AUTO_UPDATE, if enabled { "1" } else { "0" })
}

fn release_api_url() -> String {
    format!(
        "https://api.github.com/repos/{}/releases/latest",
        brand::REPOSITORY
    )
}

#[derive(Clone, Debug)]
struct UpdateInfo {
    version: Version,
    asset_name: String,
    asset_url: String,
    checksums_url: String,
}

/// What an update toast's action button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UpdateAction {
    /// Download and install the available update.
    Install,
    /// Restart into the installed update.
    Restart,
}

/// Something the update flow asks the app to surface.
#[derive(Clone, Debug)]
pub(crate) enum UpdateEvent {
    /// Show a transient toast with this text and tone.
    Toast {
        /// Text to display.
        message: SharedString,
        /// Tone of the toast (info, success, error).
        kind: StatusKind,
        /// An optional button that continues the update flow.
        action: Option<UpdateAction>,
    },
}

impl EventEmitter<UpdateEvent> for UpdateController {}

/// Progress sink for a download: bytes received and the total, when known.
type Progress = tokio::sync::mpsc::UnboundedSender<(u64, Option<u64>)>;

/// The network side of updates: finding a release and applying it.
///
/// Production talks to GitHub. Tests substitute a fake so the whole flow
/// (check, install, restart) runs without network access or touching the
/// running binary. The controller decides whether this copy can update in
/// place before it calls `install`.
trait UpdateSource: Send + Sync + 'static {
    /// Find a release newer than `current`, if there is one.
    fn check(&self, current: &Version) -> Result<Option<UpdateInfo>>;
    /// Download, verify and install `info`, reporting progress.
    fn install(&self, info: &UpdateInfo, progress: Progress) -> Result<Relaunch>;
}

/// The real source: GitHub releases, installed in place.
struct GitHubSource;

impl UpdateSource for GitHubSource {
    fn check(&self, current: &Version) -> Result<Option<UpdateInfo>> {
        check_latest(current)
    }

    fn install(&self, info: &UpdateInfo, progress: Progress) -> Result<Relaunch> {
        install_update(info, progress)
    }
}

/// Whether a check's progress and outcome should be shown as toasts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CheckNotice {
    /// Report quietly; background checks must not toast every hour.
    Silent,
    /// Toast progress and the outcome, for checks the user asked for.
    Toast,
}

#[derive(Clone, Debug)]
enum UpdateStatus {
    Idle,
    Checking,
    UpToDate,
    Available(UpdateInfo),
    /// A newer release exists, but this copy cannot install it in place
    /// (managed package, Cargo build, read-only install).
    ManagedExternally,
    /// Installing this release failed for a reason retrying will not fix;
    /// background checks skip it until a newer release or a manual check.
    InstallFailed,
    /// Background checks are waiting out a transient install failure before
    /// trying this release again.
    RetryPending,
    Updating,
    Ready {
        relaunch: Relaunch,
    },
    Error,
}

/// Backoff after a transient (usually network) install failure.
struct TransientRetry {
    version: Version,
    /// Upcoming background checks to skip before trying again.
    skips_left: u32,
    /// How many checks the next failure will skip (doubles up to a cap).
    next_skips: u32,
}

/// The in-app update flow: check, install, and restart.
pub(crate) struct UpdateController {
    version: &'static str,
    commit: &'static str,
    current: Version,
    /// Where releases come from and how they are applied.
    source: Arc<dyn UpdateSource>,
    /// The install this process runs from, probed before any download.
    environment: InstallEnvironment,
    status: UpdateStatus,
    /// Bytes downloaded and the total size, while an update installs.
    progress: Option<(u64, Option<u64>)>,
    /// Release whose install failed permanently; background checks skip it.
    permanent_failure: Option<Version>,
    /// Backoff after a transient install failure.
    transient: Option<TransientRetry>,
    /// Release whose silent install failure was already toasted, so a
    /// background loop reports each failing release at most once.
    silent_error_reported: Option<Version>,
    /// The gate that defers quits while this controller installs an update.
    /// The app shares the process-wide [`QUIT_GATE`]; tests pass their own.
    gate: &'static QuitGate,
}

impl UpdateController {
    pub(crate) fn new(build: BuildInfo) -> Self {
        let environment = InstallEnvironment::current();
        // Reclaim anything an earlier install left behind when it was force
        // quit or crashed, before the update check can start another one.
        sweep_stale_update_artifacts(&environment);
        Self::with_source_and_gate(build, Arc::new(GitHubSource), environment, &QUIT_GATE)
    }

    /// Build a controller over a specific source, install environment and quit
    /// gate. Tests pass a fake source, their own environment, and their own
    /// gate so they never share install state.
    fn with_source_and_gate(
        build: BuildInfo,
        source: Arc<dyn UpdateSource>,
        environment: InstallEnvironment,
        gate: &'static QuitGate,
    ) -> Self {
        Self {
            version: build.version,
            commit: build.commit,
            current: Version::parse(build.version).unwrap_or_else(|_| Version::new(0, 0, 0)),
            source,
            environment,
            status: UpdateStatus::Idle,
            progress: None,
            permanent_failure: None,
            transient: None,
            silent_error_reported: None,
            gate,
        }
    }

    /// Whether an update is being downloaded and installed right now.
    pub(crate) fn is_updating(&self) -> bool {
        matches!(self.status, UpdateStatus::Updating)
    }

    /// Download progress as a percentage (0–100), when the total is known.
    pub(crate) fn progress_percent(&self) -> Option<f32> {
        let (done, total) = self.progress?;
        let total = total.filter(|total| *total > 0)?;
        Some((done.min(total) as f32 / total as f32) * 100.)
    }

    /// Release version string, for the About window.
    pub(crate) fn version(&self) -> &'static str {
        self.version
    }

    /// Source commit hash, for the About window.
    pub(crate) fn commit(&self) -> &'static str {
        self.commit
    }

    /// Check GitHub for a release newer than this build. `notice` decides
    /// whether progress and the outcome are toasted (the user asked) or quiet
    /// (background). When `auto_install` is set, an available update is
    /// downloaded and installed right away, unless this copy cannot update
    /// itself or the release is being skipped after an earlier failure. An
    /// installed update stays in `Ready` until the app restarts, so
    /// re-checking must not offer to install the same version again.
    pub(crate) fn check(
        &mut self,
        notice: CheckNotice,
        auto_install: bool,
        cx: &mut Context<Self>,
    ) {
        match self.status {
            UpdateStatus::Checking => return,
            UpdateStatus::Updating => {
                if notice == CheckNotice::Toast {
                    cx.emit(UpdateEvent::Toast {
                        message: t!("update.downloading").into_owned().into(),
                        kind: StatusKind::Info,
                        action: None,
                    });
                }
                return;
            }
            UpdateStatus::Ready { .. } => {
                if notice == CheckNotice::Toast {
                    cx.emit(UpdateEvent::Toast {
                        message: t!("update.restart_ready").into_owned().into(),
                        kind: StatusKind::Success,
                        action: Some(UpdateAction::Restart),
                    });
                }
                return;
            }
            _ => {}
        }
        if notice == CheckNotice::Toast {
            cx.emit(UpdateEvent::Toast {
                message: t!("update.checking").into_owned().into(),
                kind: StatusKind::Info,
                action: None,
            });
        }
        self.status = UpdateStatus::Checking;
        cx.notify();

        let current = self.current.clone();
        let source = self.source.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { source.check(&current) })
                .await;

            let _ = this.update(cx, |this, cx| {
                if matches!(this.status, UpdateStatus::Ready { .. }) {
                    // The user installed an update and restarted the app, but
                    // the check finished after the restart. Don't overwrite the
                    // `Ready` state with a new `UpToDate` or `Error`.
                    return;
                }
                // A check the user asked for may try again after an earlier
                // failure; background checks keep their latches and backoff.
                if notice == CheckNotice::Toast {
                    this.permanent_failure = None;
                    this.transient = None;
                }
                let status = match result {
                    Ok(Some(info)) => {
                        if let Some(blocker) = install_blocker(&this.environment) {
                            let reason = blocker.message();
                            tracing::info!(
                                version = %info.version,
                                %reason,
                                "update cannot be installed in place"
                            );
                            if notice == CheckNotice::Toast {
                                cx.emit(UpdateEvent::Toast {
                                    message: t!(
                                        "update.managed_externally",
                                        version = info.version.to_string(),
                                        reason = reason.clone()
                                    )
                                    .into_owned()
                                    .into(),
                                    kind: StatusKind::Info,
                                    action: None,
                                });
                            }
                            UpdateStatus::ManagedExternally
                        } else if this
                            .permanent_failure
                            .as_ref()
                            .is_some_and(|failed| *failed == info.version)
                        {
                            tracing::info!(
                                version = %info.version,
                                "skipping an update that already failed permanently"
                            );
                            UpdateStatus::InstallFailed
                        } else if this.should_back_off(&info.version) {
                            tracing::info!(
                                version = %info.version,
                                "backing off before retrying the update download"
                            );
                            UpdateStatus::RetryPending
                        } else {
                            if notice == CheckNotice::Toast && !auto_install {
                                cx.emit(UpdateEvent::Toast {
                                    message: t!(
                                        "update.available",
                                        version = info.version.to_string()
                                    )
                                    .into_owned()
                                    .into(),
                                    kind: StatusKind::Info,
                                    action: Some(UpdateAction::Install),
                                });
                            }
                            UpdateStatus::Available(info)
                        }
                    }
                    Ok(None) => {
                        if notice == CheckNotice::Toast {
                            cx.emit(UpdateEvent::Toast {
                                message: t!("update.up_to_date", brand = brand::DISPLAY_NAME)
                                    .into_owned()
                                    .into(),
                                kind: StatusKind::Info,
                                action: None,
                            });
                        }
                        UpdateStatus::UpToDate
                    }
                    Err(error) => {
                        let message = format!("{error:#}");
                        tracing::warn!(%message, "update check failed");
                        if notice == CheckNotice::Toast {
                            cx.emit(UpdateEvent::Toast {
                                message: t!("update.check_failed", error = message)
                                    .into_owned()
                                    .into(),
                                kind: StatusKind::Error,
                                action: None,
                            });
                        }
                        UpdateStatus::Error
                    }
                };
                this.status = status;
                if auto_install && matches!(this.status, UpdateStatus::Available(_)) {
                    this.install_with_notice(notice, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Whether this background check should skip downloading `version` to
    /// back off after a transient failure. A different (newer) release clears
    /// the backoff and is tried right away.
    fn should_back_off(&mut self, version: &Version) -> bool {
        match self.transient.as_mut() {
            Some(retry) if retry.version == *version => {
                if retry.skips_left == 0 {
                    false
                } else {
                    retry.skips_left -= 1;
                    true
                }
            }
            Some(_) => {
                self.transient = None;
                false
            }
            None => false,
        }
    }

    /// Remember a transient failure for `version`: skip the next background
    /// check, then 2, 4, ... up to a day of hourly checks, before retrying.
    fn record_transient_failure(&mut self, version: &Version) {
        const MAX_BACKOFF_CHECKS: u32 = 24;
        let skips = match self.transient.as_ref() {
            Some(retry) if retry.version == *version => retry.next_skips.max(1),
            _ => 1,
        };
        let next_skips = skips.saturating_mul(2).min(MAX_BACKOFF_CHECKS);
        self.transient = Some(TransientRetry {
            version: version.clone(),
            skips_left: skips,
            next_skips,
        });
    }

    /// Download, verify, and install the available update in place. Called
    /// from the update toast's button, so progress and failures are toasted.
    pub(crate) fn install(&mut self, cx: &mut Context<Self>) {
        self.install_with_notice(CheckNotice::Toast, cx);
    }

    /// Download, verify, and install the available update. A silent install
    /// (auto-update) emits no "downloading" toast, and a failure is toasted
    /// at most once per release while the failure is remembered for the
    /// background checks.
    fn install_with_notice(&mut self, notice: CheckNotice, cx: &mut Context<Self>) {
        let UpdateStatus::Available(info) = &self.status else {
            return;
        };
        let info = info.clone();
        let version = info.version.clone();
        let source = self.source.clone();
        let gate = self.gate;
        // Close the quit gate before the status flips to `Updating`, and keep
        // it closed until the install task has finished: ⌘Q and closing the
        // last window then wait for the install instead of terminating the
        // process mid-install. The guard is dropped on success, on failure and
        // while unwinding from a panic.
        let guard = gate.guard();
        self.status = UpdateStatus::Updating;
        if notice == CheckNotice::Toast {
            cx.emit(UpdateEvent::Toast {
                message: t!("update.downloading_version", version = version.to_string())
                    .into_owned()
                    .into(),
                kind: StatusKind::Info,
                action: None,
            });
        }
        cx.notify();

        let (progress_tx, mut progress_rx) = tokio::sync::mpsc::unbounded_channel();
        // Drain download progress into the controller while the install runs.
        // The channel closes once the install task drops its sender.
        cx.spawn(async move |this, cx| {
            while let Some((done, total)) = progress_rx.recv().await {
                let _ = this.update(&mut *cx, |this, cx| {
                    this.progress = Some((done, total));
                    cx.notify();
                });
            }
        })
        .detach();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    // Hold the install scope inside the background task, so it
                    // is released however the install ends — including a panic
                    // unwinding on the background thread.
                    let _guard = guard;
                    source.install(&info, progress_tx)
                })
                .await;
            // The install is over, successfully or not: the guard was dropped
            // as the background task ended, so the quit gate is open again and
            // any deferred quit can run below.
            let _ = this.update(cx, |this, cx| {
                this.progress = None;
                match result {
                    Ok(relaunch) => {
                        this.permanent_failure = None;
                        this.transient = None;
                        this.silent_error_reported = None;
                        // Another instance may have installed a newer bundle
                        // while this one was downloading; report what is
                        // actually on disk so the toast is not misleading.
                        let installed = relaunch
                            .installed_version
                            .as_ref()
                            .unwrap_or(&version)
                            .to_string();
                        cx.emit(UpdateEvent::Toast {
                            message: t!("update.installed", version = installed)
                                .into_owned()
                                .into(),
                            kind: StatusKind::Success,
                            action: Some(UpdateAction::Restart),
                        });
                        this.status = UpdateStatus::Ready { relaunch };
                    }
                    Err(error) => {
                        let message = format!("{error:#}");
                        tracing::warn!(%message, "update install failed");
                        if is_permanent_install_error(&error) {
                            // Retrying this release cannot help; remember it
                            // so hourly checks stay quiet until a newer
                            // release or a manual check.
                            this.permanent_failure = Some(version.clone());
                            this.transient = None;
                        } else {
                            this.record_transient_failure(&version);
                        }
                        let report = match notice {
                            CheckNotice::Toast => true,
                            CheckNotice::Silent => {
                                if this.silent_error_reported.as_ref() == Some(&version) {
                                    false
                                } else {
                                    this.silent_error_reported = Some(version.clone());
                                    true
                                }
                            }
                        };
                        if report {
                            cx.emit(UpdateEvent::Toast {
                                message: t!("update.install_failed", error = message)
                                    .into_owned()
                                    .into(),
                                kind: StatusKind::Error,
                                action: None,
                            });
                        }
                        this.status = UpdateStatus::Error;
                    }
                }
                cx.notify();
            });
            // A quit requested while the install ran is performed now, whether
            // the install succeeded or failed. `cx` (not the entity) carries
            // it out, so the quit also happens when the last window closed and
            // released the controller while the install was running. A native
            // macOS terminate request waits in AppKit for our reply instead.
            if let Some(kind) = gate.take_deferred_quit() {
                cx.update(|cx| quit::perform_deferred_quit(kind, || cx.quit()));
            }
        })
        .detach();
    }

    /// Start the freshly installed build and quit this process.
    ///
    /// The app quits only once the launch is confirmed. On failure it stays
    /// running and offers Restart again, keeping the installed update `Ready`
    /// so it is not downloaded a second time.
    pub(crate) fn restart(&mut self, cx: &mut Context<Self>) {
        self.restart_with(cx, |cx| cx.quit());
    }

    /// `restart` with the quit action injected so tests can observe whether
    /// the app would quit without tearing down the test harness.
    fn restart_with(&mut self, cx: &mut Context<Self>, quit: impl FnOnce(&mut Context<Self>)) {
        let UpdateStatus::Ready { relaunch } = &self.status else {
            return;
        };
        let relaunch = relaunch.clone();
        match relaunch.launch() {
            Ok(()) => quit(cx),
            Err(error) => {
                let message = format!("{error}");
                tracing::warn!(%message, "update restart failed");
                cx.emit(UpdateEvent::Toast {
                    message: t!(
                        "update.restart_failed",
                        brand = brand::DISPLAY_NAME,
                        error = message
                    )
                    .into_owned()
                    .into(),
                    kind: StatusKind::Error,
                    // The build is already on disk. Keep Restart available so
                    // the user can retry without a second download.
                    action: Some(UpdateAction::Restart),
                });
                // Stay in `Ready`. The running process is still the old
                // version, so dropping the relaunch handle would make the next
                // check treat this release as available and install it again.
                cx.notify();
            }
        }
    }
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
}

fn http_agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .user_agent(format!(
            "{}/{}",
            brand::DISPLAY_NAME,
            env!("CARGO_PKG_VERSION")
        ))
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_global(Some(Duration::from_secs(600)))
        .build();
    ureq::Agent::new_with_config(config)
}

fn http_error(action: &str, error: ureq::Error) -> anyhow::Error {
    match error {
        ureq::Error::StatusCode(code) => {
            let hint = if code == 403 || code == 429 {
                " (GitHub API rate limit reached; try again later)"
            } else {
                ""
            };
            anyhow!("{action}: HTTP {code}{hint}")
        }
        other => anyhow!("{action}: {other}"),
    }
}

fn check_latest(current: &Version) -> Result<Option<UpdateInfo>> {
    let agent = http_agent();
    let mut response = agent
        .get(release_api_url())
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .call()
        .map_err(|error| http_error("could not reach GitHub", error))?;
    let release: GitHubRelease = response
        .body_mut()
        .read_json()
        .context("GitHub returned an unexpected response")?;
    release_update(&release, current)
}

fn release_update(release: &GitHubRelease, current: &Version) -> Result<Option<UpdateInfo>> {
    if release.draft || release.prerelease {
        return Ok(None);
    }
    let version = Version::parse(release.tag_name.trim_start_matches('v'))
        .with_context(|| format!("release tag {:?} is not a version", release.tag_name))?;
    if version <= *current {
        return Ok(None);
    }
    let asset_names = platform_asset_names(&release.tag_name)?;
    let asset = select_asset(&release.assets, &asset_names).ok_or_else(|| {
        anyhow!(
            "release {} has no {} download for this platform",
            release.tag_name,
            asset_names.join(" or ")
        )
    })?;
    let checksums_url = release
        .assets
        .iter()
        .find(|asset| asset.name == "SHA256SUMS")
        .map(|asset| asset.browser_download_url.clone())
        .ok_or_else(|| {
            anyhow!(
                "release {} does not include SHA256SUMS; refusing to update",
                release.tag_name
            )
        })?;
    Ok(Some(UpdateInfo {
        version,
        asset_name: asset.name.clone(),
        asset_url: asset.browser_download_url.clone(),
        checksums_url,
    }))
}

fn platform_asset_names(tag: &str) -> Result<Vec<String>> {
    platform_asset_names_for(std::env::consts::OS, std::env::consts::ARCH, tag)
}

/// The first release asset whose name is one of `names`.
fn select_asset<'a>(assets: &'a [GitHubAsset], names: &[String]) -> Option<&'a GitHubAsset> {
    assets.iter().find(|asset| names.contains(&asset.name))
}

/// Every asset name a release may have published for this platform, most
/// current first. macOS releases before the naming cleanup prefixed the
/// version with `v`, so both spellings are accepted.
fn platform_asset_names_for(os: &str, arch: &str, tag: &str) -> Result<Vec<String>> {
    let version = tag.trim_start_matches('v');
    match os {
        "macos" => {
            let current = format!("{}-{version}-macos-universal.zip", brand::NAME);
            let legacy = format!("{}-{tag}-macos-universal.zip", brand::NAME);
            Ok(if legacy == current {
                vec![current]
            } else {
                vec![current, legacy]
            })
        }
        "linux" => {
            let target = match arch {
                "x86_64" => "x86_64-unknown-linux-gnu",
                "aarch64" => "aarch64-unknown-linux-gnu",
                other => bail!("unsupported Linux architecture: {other}"),
            };
            Ok(vec![format!("{}-{version}-{target}.tar.gz", brand::NAME)])
        }
        other => bail!("unsupported operating system: {other}"),
    }
}

/// Root view of the About window: the app icon, name, and version.
pub(crate) struct AboutView {
    version: &'static str,
    commit: &'static str,
}

impl AboutView {
    pub(crate) fn new(version: &'static str, commit: &'static str) -> Self {
        Self { version, commit }
    }
}

impl Render for AboutView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        const WINDOW_SIZE: f32 = 75.0;

        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_4()
            .bg(theme::paper())
            .child(
                img(crate::assets::APP_ICON)
                    .w(px(WINDOW_SIZE))
                    .h(px(WINDOW_SIZE)),
            )
            .child(
                div()
                    .font_family(theme::SERIF)
                    .text_size(theme::rem(30.))
                    .line_height(theme::rem(32.))
                    .child(brand::DISPLAY_NAME),
            )
            .child(
                div()
                    .text_size(theme::rem(12.5))
                    .line_height(theme::rem(19.))
                    .text_color(theme::muted())
                    .child(t!(
                        "update.version_line",
                        version = self.version,
                        commit = self.commit
                    )),
            )
    }
}

#[cfg(test)]
mod tests;
