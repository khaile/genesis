//! Downloading, verifying, and installing a release in place.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, anyhow, bail};
use genesis_core::brand;
use sha2::{Digest, Sha256};

use super::{Progress, UpdateInfo, http_agent, http_error};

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
pub(super) struct Relaunch {
    pub(super) executable: PathBuf,
    /// The `.app` bundle on macOS, launched with `open -n`.
    pub(super) app_bundle: Option<PathBuf>,
}

impl Relaunch {
    pub(super) fn launch(&self) -> Result<()> {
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

/// Size ceiling for a downloaded release archive. The checksums file and API
/// responses are tiny, but app archives can be tens of megabytes.
const MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;

pub(super) fn install_update(info: &UpdateInfo, progress: Progress) -> Result<Relaunch> {
    download_and_install(&http_agent(), info, progress)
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
    if stage.exists() {
        let _ = fs::remove_dir_all(&stage);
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

    // Swap the staged bundle into place in a single atomic step so the
    // installed path is never missing, even if the process dies mid-update:
    // a crash before the swap leaves the old bundle, and a crash after it
    // leaves the new one.
    if let Err(error) = swap_app_bundle(&bundle, &stage) {
        let _ = fs::remove_dir_all(&stage);
        return Err(error).with_context(|| {
            format!(
                "could not install the new bundle at {} (do you have permission to update it?)",
                bundle.display()
            )
        });
    }
    // The previous bundle now sits at the staging path; remove it.
    if let Err(error) = fs::remove_dir_all(&stage) {
        tracing::warn!(
            %error,
            path = %stage.display(),
            "could not remove the previous app bundle"
        );
    }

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
    // SAFETY: `from` and `to` are live NUL-terminated strings for the duration
    // of the call, and `renamex_np` only reads them.
    let status = unsafe { renamex_np(from.as_ptr(), to.as_ptr(), RENAME_SWAP) };
    if status == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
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
    if let Some(manager) = managed_install(
        &exe,
        std::env::var_os("APPIMAGE").is_some(),
        std::env::var_os("FLATPAK_ID").is_some(),
        std::env::var_os("SNAP").is_some(),
    ) {
        bail!("{}", managed_install_message(manager));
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
    fs::copy(&binary, &stage).with_context(|| {
        format!(
            "could not stage the new executable in {} (do you have permission to write there? \
             install.sh puts it in your home directory)",
            parent.display()
        )
    })?;
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(&stage, fs::Permissions::from_mode(0o755))?;
    if let Err(error) = fs::rename(&stage, &exe) {
        let _ = fs::remove_file(&stage);
        return Err(error).with_context(|| {
            format!(
                "could not replace {} (the install may be read-only; reinstall with install.sh \
                 or update it with the permissions it was installed with)",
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
    let desktop = format!("share/applications/{}.desktop", brand::APP_ID);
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

/// A package format that owns the app and updates it itself.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ManagedInstall {
    AppImage,
    Flatpak,
    Snap,
}

/// The package manager owning this copy, when it is not a plain install the
/// app can update in place.
#[cfg(any(target_os = "linux", test))]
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
#[cfg(target_os = "linux")]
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

#[cfg(any(target_os = "linux", test))]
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
fn install_payload(_extracted: &Path) -> Result<Relaunch> {
    bail!("in-place updates are supported on macOS and Linux")
}
