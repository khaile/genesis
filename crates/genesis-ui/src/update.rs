//! Checking GitHub releases for newer versions and installing them in place.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, anyhow, bail};
use genesis_core::brand;
use gpui_kit::{
    ClickEvent, Context, IntoElement, ParentElement, Render, SharedString, Styled, Window,
    assets::IconName,
    component::{
        Disableable as _,
        button::{Button, ButtonVariants as _},
    },
    div, img, px,
};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::{app::BuildInfo, theme};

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

#[derive(Clone, Debug)]
enum UpdateStatus {
    Idle,
    Checking,
    UpToDate,
    Available(UpdateInfo),
    Updating(Version),
    Ready {
        version: Version,
        relaunch: Relaunch,
    },
    Error(String),
}

/// About dialog content and the in-app update flow.
pub(crate) struct UpdateController {
    version: &'static str,
    commit: &'static str,
    current: Version,
    status: UpdateStatus,
}

impl UpdateController {
    pub(crate) fn new(build: BuildInfo) -> Self {
        Self {
            version: build.version,
            commit: build.commit,
            current: Version::parse(build.version).unwrap_or_else(|_| Version::new(0, 0, 0)),
            status: UpdateStatus::Idle,
        }
    }

    /// Check GitHub for a release newer than this build. An installed update
    /// stays in `Ready` until the app restarts, so re-checking must not offer
    /// to install the same version again.
    pub(crate) fn check(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.status,
            UpdateStatus::Checking | UpdateStatus::Updating(_) | UpdateStatus::Ready { .. }
        ) {
            return;
        }
        self.status = UpdateStatus::Checking;
        cx.notify();

        let current = self.current.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { check_latest(&current) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.status = match result {
                    Ok(Some(info)) => UpdateStatus::Available(info),
                    Ok(None) => UpdateStatus::UpToDate,
                    Err(error) => UpdateStatus::Error(format!("{error:#}")),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Download, verify, and install the available update in place.
    fn install(&mut self, cx: &mut Context<Self>) {
        let UpdateStatus::Available(info) = &self.status else {
            return;
        };
        let info = info.clone();
        let version = info.version.clone();
        self.status = UpdateStatus::Updating(version.clone());
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { install_update(&info) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.status = match result {
                    Ok(relaunch) => UpdateStatus::Ready { version, relaunch },
                    Err(error) => UpdateStatus::Error(format!("{error:#}")),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Start the freshly installed build and quit this process.
    fn restart(&mut self, cx: &mut Context<Self>) {
        let UpdateStatus::Ready { relaunch, .. } = &self.status else {
            return;
        };
        let relaunch = relaunch.clone();
        match relaunch.launch() {
            Ok(()) => cx.quit(),
            Err(error) => {
                self.status = UpdateStatus::Error(format!("{error:#}"));
                cx.notify();
            }
        }
    }

    fn on_check_click(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.check(cx);
    }

    fn on_install_click(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.install(cx);
    }

    fn on_restart_click(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.restart(cx);
    }
}

impl Render for UpdateController {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut column = div()
            .flex()
            .flex_col()
            .items_center()
            .gap_4()
            .w_full()
            .py_3()
            .child(img(crate::assets::APP_ICON).w(px(96.)).h(px(96.)))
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
                    .child(format!("Version {} ({})", self.version, self.commit)),
            )
            .child(
                div()
                    .text_size(theme::rem(12.5))
                    .line_height(theme::rem(19.))
                    .text_color(theme::faint())
                    .child("A quiet, local-first PDF reader."),
            );

        let status_text = |text: SharedString, color| {
            div()
                .w_full()
                .flex()
                .justify_center()
                .text_center()
                .text_size(theme::rem(12.5))
                .line_height(theme::rem(19.))
                .text_color(color)
                .child(text)
        };

        match &self.status {
            UpdateStatus::Idle => {
                column = column.child(
                    Button::new("update-check")
                        .icon(IconName::RefreshCw)
                        .label("Check for Updates")
                        .on_click(cx.listener(Self::on_check_click)),
                );
            }
            UpdateStatus::Checking => {
                column = column.child(
                    Button::new("update-checking")
                        .loading(true)
                        .label("Checking for updates…")
                        .disabled(true),
                );
            }
            UpdateStatus::UpToDate => {
                column = column.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_3()
                        .child(status_text(
                            format!("{} is up to date.", brand::DISPLAY_NAME).into(),
                            theme::muted(),
                        ))
                        .child(
                            Button::new("update-check-again")
                                .icon(IconName::RefreshCw)
                                .label("Check Again")
                                .on_click(cx.listener(Self::on_check_click)),
                        ),
                );
            }
            UpdateStatus::Available(info) => {
                column = column.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_3()
                        .child(status_text(
                            format!("Version {} is available.", info.version).into(),
                            theme::ink().into(),
                        ))
                        .child(
                            Button::new("update-install")
                                .primary()
                                .icon(IconName::CloudDownload)
                                .label(format!("Update to {}", info.version))
                                .on_click(cx.listener(Self::on_install_click)),
                        ),
                );
            }
            UpdateStatus::Updating(version) => {
                column = column.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_3()
                        .child(status_text(
                            format!("Downloading and installing {version}…").into(),
                            theme::muted(),
                        ))
                        .child(
                            Button::new("update-installing")
                                .loading(true)
                                .label("Updating…")
                                .disabled(true),
                        ),
                );
            }
            UpdateStatus::Ready { version, .. } => {
                column = column.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_3()
                        .child(status_text(
                            format!("Version {version} is installed. Restart to use it.").into(),
                            theme::ink().into(),
                        ))
                        .child(
                            Button::new("update-restart")
                                .primary()
                                .icon(IconName::RefreshCw)
                                .label("Restart Now")
                                .on_click(cx.listener(Self::on_restart_click)),
                        ),
                );
            }
            UpdateStatus::Error(message) => {
                column = column.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_3()
                        .child(status_text(message.clone().into(), theme::danger().into()))
                        .child(
                            Button::new("update-retry")
                                .icon(IconName::RefreshCw)
                                .label("Try Again")
                                .on_click(cx.listener(Self::on_check_click)),
                        ),
                );
            }
        }
        column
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

fn install_update(info: &UpdateInfo) -> Result<Relaunch> {
    download_and_install(&http_agent(), info)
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

fn download_and_install(agent: &ureq::Agent, info: &UpdateInfo) -> Result<Relaunch> {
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
    let bytes = fetch_bytes(agent, &info.asset_url)?;
    let actual = sha256_hex(&bytes);
    if actual != expected {
        bail!(
            "checksum mismatch for {} (expected {expected}, got {actual}); \
             refusing to install the download",
            info.asset_name
        );
    }

    let archive = workspace.path.join(&info.asset_name);
    fs::write(&archive, &bytes)
        .with_context(|| format!("could not write {}", archive.display()))?;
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

fn fetch_bytes(agent: &ureq::Agent, url: &str) -> Result<Vec<u8>> {
    let mut response = agent
        .get(url)
        .call()
        .map_err(|error| http_error(&format!("could not download {url}"), error))?;
    response
        .body_mut()
        .with_config()
        .limit(MAX_DOWNLOAD_BYTES)
        .read_to_vec()
        .with_context(|| format!("could not finish downloading {url}"))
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

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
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

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(
            platform_asset_name_for("macos", "aarch64", "v1.2.3").unwrap(),
            "genesis-v1.2.3-macos-universal.zip"
        );
        assert_eq!(
            platform_asset_name_for("macos", "x86_64", "v1.2.3").unwrap(),
            "genesis-v1.2.3-macos-universal.zip"
        );
        assert_eq!(
            platform_asset_name_for("linux", "x86_64", "v1.2.3").unwrap(),
            "genesis-1.2.3-x86_64-unknown-linux-gnu.tar.gz"
        );
        assert_eq!(
            platform_asset_name_for("linux", "aarch64", "v1.2.3").unwrap(),
            "genesis-1.2.3-aarch64-unknown-linux-gnu.tar.gz"
        );
        assert!(platform_asset_name_for("linux", "riscv64", "v1.2.3").is_err());
        assert!(platform_asset_name_for("windows", "x86_64", "v1.2.3").is_err());
    }

    #[test]
    fn only_newer_releases_offer_an_update() {
        let asset = platform_asset_name("v9.9.9").unwrap();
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
        let asset = platform_asset_name("v9.9.9").unwrap();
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
}
