//! Checking GitHub releases for newer versions and installing them in place.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, anyhow, bail};
use genesis_core::{brand, preferences::Preferences};
use gpui_kit::{
    Context, EventEmitter, IntoElement, ParentElement, Render, SharedString, Styled, Window, div,
    img, px,
};
use rust_i18n::t;
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::app::{BuildInfo, StatusKind};
use crate::theme;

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
pub(crate) fn save_auto_update(prefs: &Preferences, enabled: bool) -> Result<()> {
    prefs.set(KEY_AUTO_UPDATE, if enabled { "1" } else { "0" })
}

fn release_api_url() -> String {
    format!(
        "https://api.github.com/repos/{}/releases/latest",
        brand::REPOSITORY
    )
}

/// Name of the macOS application bundle in a release archive.
#[cfg(target_os = "macos")]
fn app_bundle_name() -> String {
    format!("{}.app", brand::DISPLAY_NAME)
}

/// Path to the executable inside a macOS application bundle.
#[cfg(target_os = "macos")]
fn app_executable(bundle: &Path) -> PathBuf {
    bundle.join("Contents").join("MacOS").join(brand::NAME)
}

#[derive(Clone, Debug)]
struct UpdateInfo {
    version: Version,
    asset_name: String,
    asset_url: String,
    checksums_url: String,
}

#[derive(Clone, Debug)]
struct Relaunch {
    executable: PathBuf,
    /// The `.app` bundle on macOS, launched with `open -n`.
    app_bundle: Option<PathBuf>,
}

impl Relaunch {
    fn launch(&self) -> Result<()> {
        let mut command = match &self.app_bundle {
            Some(bundle) => {
                let mut command = Command::new("open");
                command.arg("-n").arg(bundle);
                command
            }
            None => Command::new(&self.executable),
        };
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
            .spawn()
            .with_context(|| format!("could not launch {}", self.executable.display()))?;
        Ok(())
    }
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
/// running binary.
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
    Updating,
    Ready { relaunch: Relaunch },
    Error,
}

/// The in-app update flow: check, install, and restart.
pub(crate) struct UpdateController {
    version: &'static str,
    commit: &'static str,
    current: Version,
    /// Where releases come from and how they are applied.
    source: Arc<dyn UpdateSource>,
    status: UpdateStatus,
    /// Bytes downloaded and the total size, while an update installs.
    progress: Option<(u64, Option<u64>)>,
}

impl UpdateController {
    pub(crate) fn new(build: BuildInfo) -> Self {
        Self::with_source(build, Arc::new(GitHubSource))
    }

    /// Build a controller over a specific source. Tests pass a fake.
    fn with_source(build: BuildInfo, source: Arc<dyn UpdateSource>) -> Self {
        Self {
            version: build.version,
            commit: build.commit,
            current: Version::parse(build.version).unwrap_or_else(|_| Version::new(0, 0, 0)),
            source,
            status: UpdateStatus::Idle,
            progress: None,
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
    /// downloaded and installed right away. An installed update stays in
    /// `Ready` until the app restarts, so re-checking must not offer to install
    /// the same version again.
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
                this.status = match result {
                    Ok(Some(info)) => {
                        if notice == CheckNotice::Toast && !auto_install {
                            cx.emit(UpdateEvent::Toast {
                                message: t!("update.available", version = info.version.to_string())
                                    .into_owned()
                                    .into(),
                                kind: StatusKind::Info,
                                action: Some(UpdateAction::Install),
                            });
                        }
                        UpdateStatus::Available(info)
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
                if auto_install && matches!(this.status, UpdateStatus::Available(_)) {
                    this.install(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Download, verify, and install the available update in place.
    pub(crate) fn install(&mut self, cx: &mut Context<Self>) {
        let UpdateStatus::Available(info) = &self.status else {
            return;
        };
        let info = info.clone();
        let version = info.version.clone();
        let source = self.source.clone();
        self.status = UpdateStatus::Updating;
        cx.emit(UpdateEvent::Toast {
            message: t!("update.downloading_version", version = version.to_string())
                .into_owned()
                .into(),
            kind: StatusKind::Info,
            action: None,
        });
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
                .spawn(async move { source.install(&info, progress_tx) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.progress = None;
                this.status = match result {
                    Ok(relaunch) => {
                        cx.emit(UpdateEvent::Toast {
                            message: t!("update.installed", version = version.to_string())
                                .into_owned()
                                .into(),
                            kind: StatusKind::Success,
                            action: Some(UpdateAction::Restart),
                        });
                        UpdateStatus::Ready { relaunch }
                    }
                    Err(error) => {
                        let message = format!("{error:#}");
                        tracing::warn!(%message, "update install failed");
                        cx.emit(UpdateEvent::Toast {
                            message: t!("update.install_failed", error = message)
                                .into_owned()
                                .into(),
                            kind: StatusKind::Error,
                            action: None,
                        });
                        UpdateStatus::Error
                    }
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Start the freshly installed build and quit this process.
    pub(crate) fn restart(&mut self, cx: &mut Context<Self>) {
        let UpdateStatus::Ready { relaunch } = &self.status else {
            return;
        };
        let relaunch = relaunch.clone();
        match relaunch.launch() {
            Ok(()) => cx.quit(),
            Err(error) => {
                let message = format!("{error:#}");
                tracing::warn!(%message, "update restart failed");
                cx.emit(UpdateEvent::Toast {
                    message: t!("update.restart_failed", error = message)
                        .into_owned()
                        .into(),
                    kind: StatusKind::Error,
                    action: None,
                });
                self.status = UpdateStatus::Error;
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

/// Size ceiling for a downloaded release archive. The checksums file and API
/// responses are tiny, but app archives can be tens of megabytes.
const MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;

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

fn install_update(info: &UpdateInfo, progress: Progress) -> Result<Relaunch> {
    download_and_install(&http_agent(), info, progress)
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
    let asset_name = platform_asset_name(&release.tag_name)?;
    let asset = release
        .assets
        .iter()
        .find(|asset| asset.name == asset_name)
        .ok_or_else(|| {
            anyhow!(
                "release {} has no {asset_name} download for this platform",
                release.tag_name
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
        asset_name,
        asset_url: asset.browser_download_url.clone(),
        checksums_url,
    }))
}

fn platform_asset_name(tag: &str) -> Result<String> {
    platform_asset_name_for(std::env::consts::OS, std::env::consts::ARCH, tag)
}

fn platform_asset_name_for(os: &str, arch: &str, tag: &str) -> Result<String> {
    let version = tag.trim_start_matches('v');
    match os {
        "macos" => Ok(format!("{}-{tag}-macos-universal.zip", brand::NAME)),
        "linux" => {
            let target = match arch {
                "x86_64" => "x86_64-unknown-linux-gnu",
                "aarch64" => "aarch64-unknown-linux-gnu",
                other => bail!("unsupported Linux architecture: {other}"),
            };
            Ok(format!("{}-{version}-{target}.tar.gz", brand::NAME))
        }
        other => bail!("unsupported operating system: {other}"),
    }
}

fn download_and_install(
    agent: &ureq::Agent,
    info: &UpdateInfo,
    progress: Progress,
) -> Result<Relaunch> {
    let workspace = TempWorkspace::new()?;

    let checksums = fetch_text(agent, &info.checksums_url)?;
    let expected = checksum_for(&checksums, &info.asset_name)
        .ok_or_else(|| anyhow!("SHA256SUMS does not list {}", info.asset_name))?;

    tracing::info!(
        version = %info.version,
        asset = %info.asset_name,
        "downloading {} update",
        brand::DISPLAY_NAME
    );

    let archive = workspace.path.join(&info.asset_name);
    let actual = fetch_to_file(agent, &info.asset_url, &archive, |done, total| {
        let _ = progress.send((done, total));
    })?;
    if actual != expected {
        bail!(
            "checksum mismatch for {} (expected {expected}, got {actual}); \
             refusing to install the download",
            info.asset_name
        );
    }

    let extracted = workspace.path.join("extracted");
    fs::create_dir_all(&extracted)?;
    extract_archive(&archive, &extracted)?;
    install_payload(&extracted)
}

fn fetch_text(agent: &ureq::Agent, url: &str) -> Result<String> {
    let mut response = agent
        .get(url)
        .call()
        .map_err(|error| http_error(&format!("could not download {url}"), error))?;
    response
        .body_mut()
        .read_to_string()
        .with_context(|| format!("could not read {url}"))
}

/// Stream a download to `path` in chunks, hashing and reporting progress as
/// it goes, and return the content's SHA-256 hex digest.
fn fetch_to_file(
    agent: &ureq::Agent,
    url: &str,
    path: &Path,
    mut on_progress: impl FnMut(u64, Option<u64>),
) -> Result<String> {
    use std::io::{Read as _, Write as _};

    /// How many bytes may arrive between progress reports.
    const REPORT_EVERY: u64 = 256 * 1024;

    let mut response = agent
        .get(url)
        .call()
        .map_err(|error| http_error(&format!("could not download {url}"), error))?;
    let total = response.body().content_length();
    let mut reader = response
        .body_mut()
        .with_config()
        .limit(MAX_DOWNLOAD_BYTES)
        .reader();
    let mut file =
        fs::File::create(path).with_context(|| format!("could not write {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut done = 0u64;
    let mut reported = 0;
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let read = reader
            .read(&mut chunk)
            .with_context(|| format!("could not finish downloading {url}"))?;
        if read == 0 {
            break;
        }
        let bytes = &chunk[..read];
        hasher.update(bytes);
        file.write_all(bytes)
            .with_context(|| format!("could not write {}", path.display()))?;
        done += read as u64;
        if done - reported >= REPORT_EVERY {
            reported = done;
            on_progress(done, total);
        }
    }
    file.flush()
        .with_context(|| format!("could not write {}", path.display()))?;
    on_progress(done, total);
    Ok(hex_digest(&hasher.finalize()))
}

fn checksum_for(checksums: &str, asset_name: &str) -> Option<String> {
    checksums.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let hash = fields.next()?;
        let name = fields.next()?.trim_start_matches('*');
        if name == asset_name
            && hash.len() == 64
            && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            Some(hash.to_ascii_lowercase())
        } else {
            None
        }
    })
}

#[cfg(test)]
fn sha256_hex(bytes: &[u8]) -> String {
    hex_digest(&Sha256::digest(bytes))
}

fn hex_digest(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

struct TempWorkspace {
    path: PathBuf,
}

impl TempWorkspace {
    fn new() -> Result<Self> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "{}-update-{}-{nanos}",
            brand::NAME,
            std::process::id()
        ));
        fs::create_dir_all(&path)
            .with_context(|| format!("could not create {}", path.display()))?;
        Ok(Self { path })
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn run_command(command: &mut Command) -> Result<()> {
    let name = command.get_program().to_string_lossy().to_string();
    let output = command
        .output()
        .with_context(|| format!("could not run {name}"))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        let detail = detail.trim();
        if detail.is_empty() {
            bail!("{name} failed");
        }
        bail!("{name} failed: {detail}");
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn extract_archive(archive: &Path, dest: &Path) -> Result<()> {
    let mut command = Command::new("ditto");
    command.arg("-x").arg("-k").arg(archive).arg(dest);
    run_command(&mut command)
}

#[cfg(target_os = "linux")]
fn extract_archive(archive: &Path, dest: &Path) -> Result<()> {
    let mut command = Command::new("tar");
    command.arg("-xzf").arg(archive).arg("-C").arg(dest);
    run_command(&mut command)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn extract_archive(_archive: &Path, _dest: &Path) -> Result<()> {
    bail!("in-place updates are supported on macOS and Linux")
}

#[cfg(target_os = "macos")]
fn install_payload(extracted: &Path) -> Result<Relaunch> {
    let new_app = find_app_bundle(extracted)
        .ok_or_else(|| anyhow!("the update archive did not contain {}", app_bundle_name()))?;
    if !app_executable(&new_app).is_file() {
        bail!("the update archive contained an unexpected app bundle");
    }

    let exe = std::env::current_exe().with_context(|| {
        format!(
            "could not locate the running {} binary",
            brand::DISPLAY_NAME
        )
    })?;
    let bundle = bundle_from_exe(&exe)?;
    let parent = bundle.parent().ok_or_else(|| {
        anyhow!(
            "could not find the directory containing {}",
            bundle.display()
        )
    })?;
    let pid = std::process::id();
    let stage = parent.join(format!(".{}-update-{pid}.app", brand::NAME));
    let backup = parent.join(format!(".{}-backup-{pid}.app", brand::NAME));
    if stage.exists() {
        let _ = fs::remove_dir_all(&stage);
    }
    if backup.exists() {
        let _ = fs::remove_dir_all(&backup);
    }

    let mut copy = Command::new("ditto");
    copy.arg(&new_app).arg(&stage);
    if let Err(error) = run_command(&mut copy) {
        let _ = fs::remove_dir_all(&stage);
        return Err(error).with_context(|| {
            format!(
                "could not stage the update in {} (do you have permission to update it?)",
                parent.display()
            )
        });
    }

    fs::rename(&bundle, &backup).with_context(|| {
        let _ = fs::remove_dir_all(&stage);
        format!(
            "could not move {} out of the way (do you have permission to update it?)",
            bundle.display()
        )
    })?;
    if let Err(error) = fs::rename(&stage, &bundle) {
        let _ = fs::rename(&backup, &bundle);
        let _ = fs::remove_dir_all(&stage);
        return Err(error)
            .with_context(|| format!("could not install the new bundle at {}", bundle.display()));
    }
    let _ = fs::remove_dir_all(&backup);

    // The release is ad-hoc signed; strip any quarantine left over from a
    // previous install so the relaunch opens without a Gatekeeper prompt.
    let mut xattr = Command::new("xattr");
    xattr.arg("-dr").arg("com.apple.quarantine").arg(&bundle);
    let _ = xattr.output();

    Ok(Relaunch {
        executable: app_executable(&bundle),
        app_bundle: Some(bundle),
    })
}

#[cfg(target_os = "macos")]
fn find_app_bundle(extracted: &Path) -> Option<PathBuf> {
    let direct = extracted.join(app_bundle_name());
    if direct.is_dir() {
        return Some(direct);
    }
    fs::read_dir(extracted).ok()?.flatten().find_map(|entry| {
        let path = entry.path();
        (path.is_dir() && path.extension().is_some_and(|ext| ext == "app")).then_some(path)
    })
}

#[cfg(target_os = "macos")]
fn bundle_from_exe(exe: &Path) -> Result<PathBuf> {
    exe.ancestors()
        .find(|path| path.extension().is_some_and(|ext| ext == "app"))
        .map(Path::to_path_buf)
        .ok_or_else(|| {
            anyhow!(
                "{} is not running from an app bundle; install a release with install.sh first",
                brand::DISPLAY_NAME
            )
        })
}

#[cfg(target_os = "linux")]
fn install_payload(extracted: &Path) -> Result<Relaunch> {
    let exe = std::env::current_exe().with_context(|| {
        format!(
            "could not locate the running {} binary",
            brand::DISPLAY_NAME
        )
    })?;
    if is_cargo_build(&exe) {
        bail!(
            "{} is running from a Cargo build directory; update a release build instead",
            brand::DISPLAY_NAME
        );
    }
    let binary = find_extracted_binary(extracted).ok_or_else(|| {
        anyhow!(
            "the update archive did not contain a {} executable",
            brand::NAME
        )
    })?;
    let parent = exe
        .parent()
        .ok_or_else(|| anyhow!("could not find the directory containing {}", exe.display()))?;
    let stage = parent.join(format!(".{}-update-{}", brand::NAME, std::process::id()));
    let _ = fs::remove_file(&stage);
    fs::copy(&binary, &stage)
        .with_context(|| format!("could not stage the new executable in {}", parent.display()))?;
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(&stage, fs::Permissions::from_mode(0o755))?;
    if let Err(error) = fs::rename(&stage, &exe) {
        let _ = fs::remove_file(&stage);
        return Err(error).with_context(|| {
            format!(
                "could not replace {} (the install may be read-only; reinstall with install.sh)",
                exe.display()
            )
        });
    }

    update_desktop_files(&exe, &binary);
    Ok(Relaunch {
        executable: exe,
        app_bundle: None,
    })
}

#[cfg(target_os = "linux")]
fn find_extracted_binary(extracted: &Path) -> Option<PathBuf> {
    let direct = extracted.join(brand::NAME);
    if direct.is_file() {
        return Some(direct);
    }
    fs::read_dir(extracted).ok()?.flatten().find_map(|entry| {
        let directory = entry.path();
        if !directory.is_dir() {
            return None;
        }
        let candidate = directory.join(brand::NAME);
        candidate.is_file().then_some(candidate)
    })
}

#[cfg(target_os = "linux")]
fn update_desktop_files(exe: &Path, new_binary: &Path) {
    let Some(prefix) = exe.parent().and_then(Path::parent) else {
        return;
    };
    let Some(root) = new_binary.parent() else {
        return;
    };
    let desktop = format!("share/applications/{}.desktop", brand::NAME);
    let icon = format!("share/icons/hicolor/256x256/apps/{}.png", brand::NAME);
    for relative in [desktop, icon] {
        let source = root.join(&relative);
        if !source.is_file() {
            continue;
        }
        let dest = prefix.join(&relative);
        if let Some(parent) = dest.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Err(error) = fs::copy(&source, &dest) {
            tracing::warn!(%error, path = %dest.display(), "could not update desktop file");
        }
    }
}

#[cfg(any(target_os = "linux", test))]
fn is_cargo_build(exe: &Path) -> bool {
    let Some(directory) = exe.parent() else {
        return false;
    };
    let Some(profile) = directory.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if profile != "debug" && profile != "release" {
        return false;
    }
    // Handles both `target/debug` and `target/<triple>/release`.
    directory
        .ancestors()
        .skip(1)
        .any(|ancestor| ancestor.file_name().and_then(|name| name.to_str()) == Some("target"))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn install_payload(_extracted: &Path) -> Result<Relaunch> {
    bail!("in-place updates are supported on macOS and Linux")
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
