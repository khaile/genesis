//! Downloading, verifying, and installing a release in place.

use std::{
    fmt, fs,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, anyhow, bail};
use genesis_core::{brand, lock::FileLock};
use semver::Version;
use sha2::{Digest, Sha256};

use super::{Progress, UpdateInfo, http_agent, http_error};

/// How long to wait for a concurrent install to release the update lock.
const INSTALL_LOCK_WAIT: Duration = Duration::from_secs(120);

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

/// How long `Relaunch::launch` watches a freshly spawned replacement process
/// for an early exit before assuming that it started successfully.
const LAUNCH_CHECK_WINDOW: Duration = Duration::from_millis(750);

/// How often the launch check polls the child process.
const LAUNCH_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Why a relaunch failed before the replacement build was known to be running.
#[derive(Debug)]
pub(super) enum LaunchError {
    /// The replacement executable could not be started at all.
    Spawn {
        executable: PathBuf,
        source: std::io::Error,
    },
    /// The replacement process exited with a failure status before taking over.
    Exited {
        executable: PathBuf,
        status: ExitStatus,
        /// Trimmed standard error captured from the failed process.
        stderr: String,
    },
    /// The replacement process's exit status could not be checked.
    Wait {
        executable: PathBuf,
        source: std::io::Error,
    },
}

impl fmt::Display for LaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn { executable, source } => {
                write!(f, "could not launch {}: {source}", executable.display())
            }
            Self::Exited {
                executable,
                status,
                stderr,
            } => {
                write!(
                    f,
                    "{} exited during launch ({status})",
                    executable.display()
                )?;
                if !stderr.is_empty() {
                    write!(f, ": {stderr}")?;
                }
                Ok(())
            }
            Self::Wait { executable, source } => write!(
                f,
                "could not check whether {} started: {source}",
                executable.display()
            ),
        }
    }
}

impl std::error::Error for LaunchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Spawn { source, .. } | Self::Wait { source, .. } => Some(source),
            Self::Exited { .. } => None,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Relaunch {
    pub(super) executable: PathBuf,
    /// Version now installed on disk, when it is known. It may be newer than
    /// the release this process downloaded if another instance installed a
    /// newer bundle first.
    pub(super) installed_version: Option<Version>,
}

impl Relaunch {
    pub(super) fn launch(&self) -> Result<(), LaunchError> {
        // Launch the executable inside the bundle directly instead of going
        // through `open -n`: a bundle that sets `LSMultipleInstancesProhibited`
        // refuses a second LaunchServices instance while this process is still
        // alive. The new process waits for the single-instance lock this one
        // releases when it quits.
        //
        // `Command::output()` cannot be used here: the replacement keeps
        // running while it waits for that lock, so waiting for it to exit would
        // deadlock the restart. Spawn it and poll briefly for an early failure.
        launch_executable(&self.executable)
    }
}

fn launch_executable(executable: &Path) -> Result<(), LaunchError> {
    launch_executable_within(executable, LAUNCH_CHECK_WINDOW)
}

/// Spawn `executable` and return an error if it exits unsuccessfully within
/// `window`.
///
/// `spawn()` only proves the process started, not that the replacement build
/// can run: a damaged bundle, a binary for another architecture, or a
/// Gatekeeper block can make it exit immediately. A child still alive after
/// `window` is assumed to be starting normally (it waits for the single-instance
/// lock until this process quits). There is no portable "ready" signal to wait
/// for, so this is a short heuristic rather than a guarantee.
pub(super) fn launch_executable_within(
    executable: &Path,
    window: Duration,
) -> Result<(), LaunchError> {
    // Capture stderr in an unnamed temp file rather than a pipe: when the
    // relaunch succeeds the replacement outlives this process, and closing a
    // pipe would make its later stderr writes fail. The temp file disappears
    // once both the child's and our handles close.
    let mut stderr = tempfile::tempfile().map_err(launch_failure(executable))?;
    let child_stderr = stderr.try_clone().map_err(launch_failure(executable))?;
    let mut child = Command::new(executable)
        .arg(genesis_core::lock::WAIT_FOR_INSTANCE_ARG)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(child_stderr))
        .spawn()
        .map_err(launch_failure(executable))?;
    match wait_for_early_exit(&mut child, window) {
        Ok(None) => Ok(()),
        Ok(Some(status)) if status.success() => Ok(()),
        Ok(Some(status)) => Err(LaunchError::Exited {
            executable: executable.to_path_buf(),
            status,
            stderr: read_stderr(&mut stderr),
        }),
        Err(source) => Err(LaunchError::Wait {
            executable: executable.to_path_buf(),
            source,
        }),
    }
}

/// Map an I/O error from setting up or spawning the replacement to `Spawn`.
fn launch_failure(executable: &Path) -> impl Fn(std::io::Error) -> LaunchError + '_ {
    move |source| LaunchError::Spawn {
        executable: executable.to_path_buf(),
        source,
    }
}

/// Watch the child for up to `window` and return the exit status when it
/// exits; `None` means it is still running.
fn wait_for_early_exit(child: &mut Child, window: Duration) -> std::io::Result<Option<ExitStatus>> {
    let deadline = Instant::now() + window;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        let now = Instant::now();
        if now >= deadline {
            return Ok(None);
        }
        std::thread::sleep(LAUNCH_POLL_INTERVAL.min(deadline - now));
    }
}

/// Trimmed stderr from a failed child, read from its capture file.
fn read_stderr(file: &mut std::fs::File) -> String {
    use std::io::{Read as _, Seek as _, SeekFrom};

    let _ = file.seek(SeekFrom::Start(0));
    let mut bytes = Vec::new();
    let _ = file.read_to_end(&mut bytes);
    String::from_utf8_lossy(&bytes).trim().to_string()
}

/// Size ceiling for a downloaded release archive. The checksums file and API
/// responses are tiny, but app archives can be tens of megabytes.
const MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;

/// An install failure that retrying cannot fix: the install is managed or
/// read-only, the release archive is unusable, or the filesystem refused the
/// replacement. Errors without this marker (network failures, a busy install
/// lock) are transient and may be retried.
#[derive(Debug)]
pub(super) struct PermanentInstallError {
    message: String,
}

impl std::fmt::Display for PermanentInstallError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for PermanentInstallError {}

/// An install error that will not go away by trying again.
pub(super) fn permanent_install_error(message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(PermanentInstallError {
        message: message.into(),
    })
}

/// Whether `error`, or any context wrapping it, marks an install failure that
/// retrying will not fix.
pub(super) fn is_permanent_install_error(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| cause.is::<PermanentInstallError>())
}

/// The environment of the running app: its executable and package-manager
/// variables. Kept in one place so tests can stand in a different install.
#[derive(Clone, Debug)]
pub(super) struct InstallEnvironment {
    /// The running executable.
    pub(super) exe: PathBuf,
    /// `APPIMAGE` is set: the app runs from a read-only AppImage mount.
    pub(super) appimage: bool,
    /// `FLATPAK_ID` is set: Flatpak owns the install.
    pub(super) flatpak: bool,
    /// `SNAP` is set: Snap owns the install.
    pub(super) snap: bool,
}

impl InstallEnvironment {
    /// The environment of this process.
    pub(super) fn current() -> Self {
        Self::for_exe(std::env::current_exe().unwrap_or_default())
    }

    /// The environment of an executable at `exe`, using this process's
    /// package-manager variables.
    pub(super) fn for_exe(exe: PathBuf) -> Self {
        Self {
            exe,
            appimage: std::env::var_os("APPIMAGE").is_some(),
            flatpak: std::env::var_os("FLATPAK_ID").is_some(),
            snap: std::env::var_os("SNAP").is_some(),
        }
    }
}

/// Why this copy cannot install an update in place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum InstallBlocker {
    /// A package manager (AppImage, Flatpak, Snap) owns the install.
    Managed(ManagedInstall),
    /// The executable runs from a Cargo build directory.
    CargoBuild,
    /// On macOS the executable is not inside an application bundle.
    #[cfg(target_os = "macos")]
    NotAppBundle,
    /// The directory holding the install cannot be written to.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    ReadOnly(PathBuf),
    /// In-place updates are unsupported on this platform.
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    Unsupported,
}

impl InstallBlocker {
    /// What the user can do about it.
    pub(super) fn message(&self) -> String {
        match self {
            Self::Managed(manager) => managed_install_message(*manager),
            Self::CargoBuild => format!(
                "{} is running from a Cargo build directory; update a release build instead",
                brand::DISPLAY_NAME
            ),
            #[cfg(target_os = "macos")]
            Self::NotAppBundle => format!(
                "{} is not running from an app bundle; install a release with install.sh first",
                brand::DISPLAY_NAME
            ),
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            Self::ReadOnly(directory) => format!(
                "{} is installed in {} which is not writable; reinstall with install.sh or \
                 update it with the permissions it was installed with",
                brand::DISPLAY_NAME,
                directory.display()
            ),
            #[cfg(not(any(target_os = "macos", target_os = "linux")))]
            Self::Unsupported => "in-place updates are supported on macOS and Linux".to_string(),
        }
    }
}

/// The first reason this copy cannot update itself, if any. Runs the
/// package-manager, Cargo-build, app-bundle and install-directory writability
/// checks without touching the network or downloading anything.
pub(super) fn install_blocker(environment: &InstallEnvironment) -> Option<InstallBlocker> {
    let exe = &environment.exe;
    if let Some(manager) = managed_install(
        exe,
        environment.appimage,
        environment.flatpak,
        environment.snap,
    ) {
        return Some(InstallBlocker::Managed(manager));
    }
    if is_cargo_build(exe) {
        return Some(InstallBlocker::CargoBuild);
    }

    #[cfg(target_os = "macos")]
    {
        let bundle = match bundle_from_exe(exe) {
            Ok(bundle) => bundle,
            Err(_) => return Some(InstallBlocker::NotAppBundle),
        };
        let Some(directory) = bundle.parent() else {
            return Some(InstallBlocker::NotAppBundle);
        };
        if !directory_is_writable(directory) {
            return Some(InstallBlocker::ReadOnly(directory.to_path_buf()));
        }
        None
    }
    #[cfg(target_os = "linux")]
    {
        let Some(directory) = exe.parent() else {
            return Some(InstallBlocker::ReadOnly(exe.clone()));
        };
        if !directory_is_writable(directory) {
            return Some(InstallBlocker::ReadOnly(directory.to_path_buf()));
        }
        None
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Some(InstallBlocker::Unsupported)
    }
}

/// Cheap probe that `directory` can accept new files: an in-place update
/// stages a temporary executable or app bundle beside the install and renames
/// it over the old one. False when the directory is missing or read-only.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(super) fn directory_is_writable(directory: &Path) -> bool {
    let probe = directory.join(format!(".{}-update-probe-{}", brand::NAME, unique_suffix()));
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

pub(super) fn install_update(info: &UpdateInfo, progress: Progress) -> Result<Relaunch> {
    download_and_install(&http_agent(), info, progress)
}

fn download_and_install(
    agent: &ureq::Agent,
    info: &UpdateInfo,
    progress: Progress,
) -> Result<Relaunch> {
    let mut workspace = TempWorkspace::new()?;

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
    let result = install_payload(&extracted, &info.version);
    if result.is_err() {
        // The archive and its extracted payload are of no use once the
        // install bails; remove them before returning the error.
        workspace.cleanup();
    }
    result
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

pub(super) fn checksum_for(checksums: &str, asset_name: &str) -> Option<String> {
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

pub(super) fn hex_digest(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

pub(super) struct TempWorkspace {
    pub(super) path: PathBuf,
}

impl TempWorkspace {
    pub(super) fn new() -> Result<Self> {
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

    /// Remove the workspace and every downloaded or extracted file in it.
    /// `Drop` calls this too; calling it explicitly frees the space as soon
    /// as an install fails.
    pub(super) fn cleanup(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        self.cleanup();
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

/// Serializes replacing the installed app across processes. The lock file sits
/// beside the installed app so every instance updating the same location
/// contends on the same file.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn acquire_install_lock(parent: &Path) -> Result<FileLock> {
    let path = parent.join(format!(".{}-install.lock", brand::NAME));
    FileLock::acquire_within(&path, INSTALL_LOCK_WAIT)?.ok_or_else(|| {
        anyhow!(
            "another {} instance is already installing an update",
            brand::DISPLAY_NAME
        )
    })
}

/// The version already installed at a location, when it must be left alone
/// because it is at least as new as the release being installed. A stale
/// instance (or one that checked for updates earlier) must never overwrite a
/// newer bundle that another instance already installed.
pub(super) fn already_at_least(installed: Option<&Version>, target: &Version) -> Option<Version> {
    let installed = installed?;
    (installed >= target).then(|| installed.clone())
}

/// The string value of `key` in an XML property list, when the key's next
/// element is a `<string>`.
#[cfg(any(target_os = "macos", test))]
pub(super) fn plist_string(plist: &str, key: &str) -> Option<String> {
    let key_tag = format!("<key>{key}</key>");
    let (_, after) = plist.split_once(&key_tag)?;
    let rest = after.trim_start().strip_prefix("<string>")?;
    let (value, _) = rest.split_once("</string>")?;
    Some(value.trim().to_string())
}

/// The newest `<release version="…">` recorded in AppStream metadata.
#[cfg(any(target_os = "linux", test))]
pub(super) fn appdata_version(appdata: &str) -> Option<Version> {
    appdata
        .split("<release ")
        .skip(1)
        .filter_map(|chunk| {
            let tag = chunk.split_once('>').map_or(chunk, |(tag, _)| tag);
            let (_, rest) = tag.split_once("version=\"")?;
            let (version, _) = rest.split_once('"')?;
            Version::parse(version.trim_start_matches('v')).ok()
        })
        .max()
}

/// Suffix that keeps per-install temp paths unique across processes and
/// concurrent calls within the same process.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn unique_suffix() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    format!(
        "{}-{nanos}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// Test-only pause point for the child-process SIGKILL harness in `tests.rs`.
///
/// The harness runs the install in a child test process with
/// `GENESIS_TEST_CR_D_21_KILL_AT` naming one of the install steps and
/// `GENESIS_TEST_CR_D_21_KILL_DIR` pointing at a scratch directory. Reaching
/// that step writes `reached-<step>` into the directory and blocks so the
/// parent can kill the process there with SIGKILL. Without those variables —
/// and in every non-test build — this is a no-op.
#[cfg(all(target_os = "macos", test))]
fn kill_point(step: &str) {
    if std::env::var("GENESIS_TEST_CR_D_21_KILL_AT").as_deref() != Ok(step) {
        return;
    }
    let Some(dir) = std::env::var_os("GENESIS_TEST_CR_D_21_KILL_DIR") else {
        return;
    };
    let marker = Path::new(&dir).join(format!("reached-{step}"));
    if fs::write(&marker, step).is_err() {
        return;
    }
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

#[cfg(all(target_os = "macos", not(test)))]
fn kill_point(_step: &str) {}

#[cfg(target_os = "macos")]
pub(super) fn install_payload(extracted: &Path, target: &Version) -> Result<Relaunch> {
    // Close the quit gate for the whole payload install: a quit requested
    // while the bundle is being replaced waits until the install ends. The
    // guard is released on success, on error and on panic.
    let _guard = super::QUIT_GATE.guard();
    let new_app = find_app_bundle(extracted).ok_or_else(|| {
        permanent_install_error(format!(
            "the update archive did not contain {}",
            app_bundle_name()
        ))
    })?;
    if !app_executable(&new_app).is_file() {
        return Err(permanent_install_error(
            "the update archive contained an unexpected app bundle",
        ));
    }

    let exe = std::env::current_exe().with_context(|| {
        format!(
            "could not locate the running {} binary",
            brand::DISPLAY_NAME
        )
    })?;
    let environment = InstallEnvironment::for_exe(exe);
    if let Some(blocker) = install_blocker(&environment) {
        return Err(permanent_install_error(blocker.message()));
    }
    let bundle = bundle_from_exe(&environment.exe)
        .map_err(|error| permanent_install_error(format!("{error:#}")))?;
    let installed = install_app_bundle(&bundle, &new_app, target)?;

    // The release is ad-hoc signed; strip any quarantine left over from a
    // previous install so the relaunch opens without a Gatekeeper prompt.
    let mut xattr = Command::new("xattr");
    xattr.arg("-dr").arg("com.apple.quarantine").arg(&bundle);
    let _ = xattr.output();

    Ok(Relaunch {
        executable: app_executable(&bundle),
        installed_version: Some(installed),
    })
}

/// Stage `new_app` beside `bundle` and swap it in, unless `bundle` already
/// holds `target` or a newer release (another instance may have installed one
/// while this process was downloading). Returns the version now installed at
/// `bundle`.
#[cfg(target_os = "macos")]
pub(super) fn install_app_bundle(
    bundle: &Path,
    new_app: &Path,
    target: &Version,
) -> Result<Version> {
    let parent = bundle.parent().ok_or_else(|| {
        anyhow!(
            "could not find the directory containing {}",
            bundle.display()
        )
    })?;
    let _lock = acquire_install_lock(parent)?;

    let installed = installed_app_version(bundle);
    if let Some(installed) = already_at_least(installed.as_ref(), target) {
        tracing::info!(
            installed = %installed,
            target = %target,
            path = %bundle.display(),
            "an at least as new bundle is already installed; leaving it in place"
        );
        return Ok(installed);
    }

    let id = unique_suffix();
    let stage = parent.join(format!(".{}-update-{id}.app", brand::NAME));
    if stage.exists() {
        let _ = fs::remove_dir_all(&stage);
    }

    kill_point("before-stage");
    let mut copy = Command::new("ditto");
    copy.arg(new_app).arg(&stage);
    if let Err(error) = run_command(&mut copy) {
        let _ = fs::remove_dir_all(&stage);
        return Err(permanent_install_error(format!(
            "could not stage the update in {} (do you have permission to update it?): {error:#}",
            parent.display()
        )));
    }
    kill_point("staged");

    // Swap the staged bundle into place in a single atomic step so the
    // installed path is never missing, even if the process dies mid-update:
    // a crash before the swap leaves the old bundle, and a crash after it
    // leaves the new one. If the filesystem cannot exchange directory entries
    // atomically, the update is refused with the installed bundle untouched;
    // there is no move-aside fallback because its window cannot be recovered
    // once the installed bundle is gone (CR-D-21).
    //
    // The child-process kill harness in `tests.rs` forces the unsupported
    // error with `GENESIS_TEST_CR_D_21_FORCE_UNSUPPORTED`; production only
    // sees it when the filesystem reports the exchange is unsupported.
    #[cfg(test)]
    let swap = |bundle: &Path, stage: &Path| {
        if std::env::var_os("GENESIS_TEST_CR_D_21_FORCE_UNSUPPORTED").is_some() {
            // ENOTSUP: the error `swap_is_unsupported` classifies as an
            // unsupported filesystem.
            return Err(std::io::Error::from_raw_os_error(45));
        }
        swap_app_bundle(bundle, stage)
    };
    #[cfg(not(test))]
    let swap = swap_app_bundle;
    if let Err(error) = replace_app_bundle(bundle, &stage, swap) {
        let _ = fs::remove_dir_all(&stage);
        kill_point("swap-unsupported");
        return Err(permanent_install_error(format!("{error}")));
    }
    kill_point("swapped");
    // The previous bundle now sits at the staging path; remove it.
    if let Err(error) = fs::remove_dir_all(&stage) {
        tracing::warn!(
            %error,
            path = %stage.display(),
            "could not remove the previous app bundle"
        );
    }
    kill_point("cleaned");

    Ok(target.clone())
}

/// The release version recorded in the installed `.app` bundle's Info.plist.
#[cfg(target_os = "macos")]
pub(super) fn installed_app_version(bundle: &Path) -> Option<Version> {
    let plist = fs::read_to_string(bundle.join("Contents").join("Info.plist")).ok()?;
    let version = plist_string(&plist, "CFBundleShortVersionString")
        .or_else(|| plist_string(&plist, "CFBundleVersion"))?;
    Version::parse(version.trim_start_matches('v')).ok()
}

/// Atomically exchange the installed bundle and a staged update.
///
/// `rename(2)` cannot replace a non-empty directory in one step, so a
/// move-aside-then-rename sequence leaves the installed path missing if the
/// process dies between the two calls. `renamex_np(2)` with `RENAME_SWAP`
/// exchanges both directory entries in one syscall: a crash leaves either the
/// old or the new bundle at `bundle`, never nothing there.
#[cfg(target_os = "macos")]
pub(super) fn swap_app_bundle(bundle: &Path, stage: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::raw::{c_char, c_int, c_uint};
    use std::os::unix::ffi::OsStrExt as _;

    // From <sys/stdio.h>: exchange the two directory entries atomically.
    const RENAME_SWAP: c_uint = 0x0000_0002;

    unsafe extern "C" {
        fn renamex_np(from: *const c_char, to: *const c_char, flags: c_uint) -> c_int;
    }

    fn c_path(path: &Path) -> std::io::Result<CString> {
        CString::new(path.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))
    }

    let from = c_path(bundle)?;
    let to = c_path(stage)?;
    kill_point("before-swap");
    // SAFETY: `from` and `to` are live NUL-terminated strings for the duration
    // of the call, and `renamex_np` only reads them.
    let status = unsafe { renamex_np(from.as_ptr(), to.as_ptr(), RENAME_SWAP) };
    if status == 0 {
        kill_point("after-swap");
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Exchange `stage` into place over `bundle` and report the outcome.
///
/// There is deliberately no move-aside fallback: `rename(2)` cannot replace
/// a non-empty directory in one step, so moving the installed bundle aside
/// and then renaming the staged bundle into place leaves the installed path
/// missing if the process dies between the two renames — and the app cannot
/// launch to run recovery while its only bundle is absent (CR-D-21). When the
/// filesystem cannot exchange the two entries, the update is refused and
/// `bundle` is left untouched.
///
/// On success the previous bundle sits at `stage` for the caller to remove.
#[cfg(target_os = "macos")]
pub(super) fn replace_app_bundle(
    bundle: &Path,
    stage: &Path,
    swap: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> Result<()> {
    match swap(bundle, stage) {
        Ok(()) => Ok(()),
        Err(error) if swap_is_unsupported(&error) => {
            tracing::warn!(
                %error,
                path = %bundle.display(),
                "atomic bundle swap is unavailable; refusing the in-place update"
            );
            Err(anyhow!(
                "the filesystem holding {} does not support atomic app updates \
                 (RENAME_SWAP: {error}); the installed app was left untouched. \
                 Download the latest release from https://github.com/{}/releases \
                 and rerun install.sh to update",
                bundle.display(),
                brand::REPOSITORY
            ))
        }
        Err(error) => Err(error).with_context(|| {
            format!(
                "could not install the new bundle at {} (do you have permission to update it?)",
                bundle.display()
            )
        }),
    }
}

/// Whether `error` means `renamex_np(RENAME_SWAP)` is unavailable: `ENOTSUP`
/// on a filesystem without exchange support, or `EXDEV` when the two paths
/// are on different volumes.
#[cfg(target_os = "macos")]
fn swap_is_unsupported(error: &std::io::Error) -> bool {
    // <sys/errno.h>.
    const ENOTSUP: i32 = 45;
    const EXDEV: i32 = 18;
    matches!(error.raw_os_error(), Some(code) if code == ENOTSUP || code == EXDEV)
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
pub(super) fn bundle_from_exe(exe: &Path) -> Result<PathBuf> {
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
pub(super) fn install_payload(extracted: &Path, target: &Version) -> Result<Relaunch> {
    // Close the quit gate for the whole payload install: a quit requested
    // while the binary is being replaced waits until the install ends. The
    // guard is released on success, on error and on panic.
    let _guard = super::QUIT_GATE.guard();
    let exe = std::env::current_exe().with_context(|| {
        format!(
            "could not locate the running {} binary",
            brand::DISPLAY_NAME
        )
    })?;
    let environment = InstallEnvironment::for_exe(exe.clone());
    if let Some(blocker) = install_blocker(&environment) {
        return Err(permanent_install_error(blocker.message()));
    }
    let binary = find_extracted_binary(extracted).ok_or_else(|| {
        permanent_install_error(format!(
            "the update archive did not contain a {} executable",
            brand::NAME
        ))
    })?;
    let parent = exe
        .parent()
        .ok_or_else(|| anyhow!("could not find the directory containing {}", exe.display()))?;
    let _lock = acquire_install_lock(parent)?;

    let installed = installed_binary_version(&exe);
    if let Some(installed) = already_at_least(installed.as_ref(), target) {
        tracing::info!(
            installed = %installed,
            target = %target,
            path = %exe.display(),
            "an at least as new binary is already installed; leaving it in place"
        );
        return Ok(Relaunch {
            executable: exe,
            installed_version: Some(installed),
        });
    }

    let stage = parent.join(format!(".{}-update-{}", brand::NAME, unique_suffix()));
    let _ = fs::remove_file(&stage);
    let staged = (|| -> Result<()> {
        fs::copy(&binary, &stage).with_context(|| {
            format!(
                "could not stage the new executable in {} (do you have permission to write there? \
                 install.sh puts it in your home directory)",
                parent.display()
            )
        })?;
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&stage, fs::Permissions::from_mode(0o755))?;
        fs::rename(&stage, &exe).with_context(|| {
            format!(
                "could not replace {} (the install may be read-only; reinstall with install.sh \
                 or update it with the permissions it was installed with)",
                exe.display()
            )
        })?;
        Ok(())
    })();
    if let Err(error) = staged {
        // Leave no staged executable behind when the install bails.
        let _ = fs::remove_file(&stage);
        return Err(permanent_install_error(format!("{error:#}")));
    }

    update_desktop_files(&exe, &binary);
    Ok(Relaunch {
        executable: exe,
        installed_version: Some(target.clone()),
    })
}

/// The release version recorded in the AppStream metadata installed beside
/// the binary.
#[cfg(target_os = "linux")]
fn installed_binary_version(exe: &Path) -> Option<Version> {
    let prefix = exe.parent()?.parent()?;
    let appdata = prefix.join(format!("share/metainfo/{}.appdata.xml", brand::APP_ID));
    appdata_version(&fs::read_to_string(appdata).ok()?)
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
    let desktop = format!("share/applications/{}.desktop", brand::APP_ID);
    let icon = format!("share/icons/hicolor/256x256/apps/{}.png", brand::NAME);
    // The AppStream metadata records the installed version, which the next
    // update reads to avoid replacing a newer binary with a stale download.
    let appdata = format!("share/metainfo/{}.appdata.xml", brand::APP_ID);
    for relative in [desktop, icon, appdata] {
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

/// A package format that owns the app and updates it itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ManagedInstall {
    AppImage,
    Flatpak,
    Snap,
}

/// The package manager owning this copy, when it is not a plain install the
/// app can update in place.
pub(super) fn managed_install(
    exe: &Path,
    appimage: bool,
    flatpak: bool,
    snap: bool,
) -> Option<ManagedInstall> {
    let mounted = exe.components().any(|component| {
        component
            .as_os_str()
            .to_string_lossy()
            .starts_with(".mount_")
    });
    if appimage || mounted {
        Some(ManagedInstall::AppImage)
    } else if flatpak || exe.starts_with("/app") {
        Some(ManagedInstall::Flatpak)
    } else if snap || exe.starts_with("/snap") {
        Some(ManagedInstall::Snap)
    } else {
        None
    }
}

/// What to do when the app is owned by a package manager.
fn managed_install_message(manager: ManagedInstall) -> String {
    match manager {
        ManagedInstall::AppImage => format!(
            "{} is running from an AppImage, which is read-only; download the new AppImage \
             or install the release with install.sh",
            brand::DISPLAY_NAME
        ),
        ManagedInstall::Flatpak => format!(
            "{} is managed by Flatpak; update it from your software center or with \
             `flatpak update`",
            brand::DISPLAY_NAME
        ),
        ManagedInstall::Snap => format!(
            "{} is managed by Snap; update it with `snap refresh`",
            brand::DISPLAY_NAME
        ),
    }
}

pub(super) fn is_cargo_build(exe: &Path) -> bool {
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
fn install_payload(_extracted: &Path, _target: &Version) -> Result<Relaunch> {
    bail!("in-place updates are supported on macOS and Linux")
}
