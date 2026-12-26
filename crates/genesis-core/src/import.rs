//! Bringing PDFs into the local library.

use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result, anyhow};
use sha2::{Digest, Sha256};

use crate::db::{Db, Document, now_unix};

/// Where a PDF file lives, deciding whether it is safe to memory-map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileOrigin {
    /// A content-addressed copy inside the library directory. The library
    /// publishes these with a rename and never rewrites or truncates them in
    /// place, so a mapping of one stays valid while it is held.
    Library,
    /// A file outside the library — a mounted bucket object registered in
    /// place — that the mount client or another process can truncate or
    /// rewrite at any time.
    External,
}

/// Size of the buffer used to hash or copy a PDF without holding it in memory.
const STREAM_BUFFER_BYTES: usize = 64 * 1024;

/// Import a PDF from anywhere on disk into the managed library.
pub fn import_pdf_file(
    path: &Path,
    library_dir: &Path,
    db: &Db,
    bucket: Option<&str>,
) -> Result<Document> {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow!("file name is not valid UTF-8"))?
        .to_string();

    // Copy into a hidden staging file while hashing, so the content-addressed
    // name is known only after a single bounded-memory pass.
    let staged = staging_pdf_path(library_dir);
    let (id, size_bytes) = match copy_file_with_hash(path, &staged) {
        Ok(staged) => staged,
        Err(error) => {
            let _ = std::fs::remove_file(&staged);
            return Err(error);
        }
    };

    let target = library_dir.join(format!("{id}.pdf"));
    commit_staging(&staged, &target, &id, size_bytes)?;
    register_document(id, &target, size_bytes, &file_name, db, None, bucket)
}

/// A hidden staging path inside `library_dir` for a PDF being imported.
pub(crate) fn staging_pdf_path(library_dir: &Path) -> PathBuf {
    library_dir.join(format!(
        ".import.{}.{}.pdf.part",
        std::process::id(),
        NEXT_STAGING.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Prefix of the staging names created by [`staging_pdf_path`].
const STAGING_PREFIX: &str = ".import.";
/// Suffix of the staging names created by [`staging_pdf_path`].
const STAGING_SUFFIX: &str = ".pdf.part";
/// No staging file is deleted while younger than this, whatever its pid says.
const STAGING_MIN_AGE: Duration = Duration::from_secs(60 * 60);
/// PID-reuse backstop: a staging file at least this old is reaped even if its
/// embedded pid is currently alive (except our own pid).
const STAGING_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// Delete staging files left behind by crashed imports or downloads.
///
/// The sweep is best-effort and lock-free: it performs one non-recursive
/// `read_dir` of `library_dir`, never returns an error, and never panics. Only
/// regular files named exactly `.import.<pid>.<seq>.pdf.part` are candidates;
/// every other entry is left untouched. A candidate is deleted only when its
/// embedded pid is not our own, its modification time is at least
/// [`STAGING_MIN_AGE`] old, and either the embedded pid is no longer running or
/// the file has reached [`STAGING_MAX_AGE`]. The age floor keeps a live writer
/// safe even against a kill-vs-unlink race: the impact of that residual race is
/// limited to one failed, retryable transfer at commit rename, never a corrupt
/// or partially published library PDF.
pub(crate) fn reap_orphaned_staging_files(library_dir: &Path) {
    let entries = match std::fs::read_dir(library_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            tracing::warn!(
                path = %library_dir.display(),
                %error,
                "could not scan library directory for orphaned staging files"
            );
            return;
        }
    };
    let now = SystemTime::now();
    let own_pid = std::process::id();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(%error, "could not inspect a library directory entry");
                }
                continue;
            }
        };
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(pid) = parse_staging_pdf_name(name) else {
            if name.starts_with(STAGING_PREFIX) {
                tracing::debug!(name, "skipping unrecognized staging file name");
            }
            continue;
        };
        if pid == own_pid {
            continue;
        }
        match entry.file_type() {
            Ok(file_type) if file_type.is_file() => {}
            Ok(_) => continue,
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(
                        path = %entry.path().display(),
                        %error,
                        "could not inspect a staging file"
                    );
                }
                continue;
            }
        }
        let modified = match entry.metadata().and_then(|metadata| metadata.modified()) {
            Ok(modified) => modified,
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(
                        path = %entry.path().display(),
                        %error,
                        "could not read a staging file's modification time"
                    );
                }
                continue;
            }
        };
        // A future or skew-affected timestamp has age zero: keep the file.
        let age = now.duration_since(modified).unwrap_or(Duration::ZERO);
        if age < STAGING_MIN_AGE {
            continue;
        }
        if age < STAGING_MAX_AGE && pid_is_alive(pid) {
            continue;
        }
        match std::fs::remove_file(entry.path()) {
            Ok(()) => tracing::debug!(
                path = %entry.path().display(),
                "reaped orphaned staging file"
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => tracing::warn!(
                path = %entry.path().display(),
                %error,
                "could not remove orphaned staging file"
            ),
        }
    }
}

/// Extract the creating pid from `.import.<pid>.<seq>.pdf.part`, rejecting any
/// name that does not match that exact shape.
fn parse_staging_pdf_name(name: &str) -> Option<u32> {
    let middle = name
        .strip_prefix(STAGING_PREFIX)?
        .strip_suffix(STAGING_SUFFIX)?;
    let mut parts = middle.split('.');
    let pid_part = parts.next()?;
    let seq_part = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    if !is_ascii_digits(pid_part) || !is_ascii_digits(seq_part) {
        return None;
    }
    let pid: u32 = pid_part.parse().ok()?;
    // `kill(0, 0)` and `kill(negative, 0)` probe process groups, so a malformed
    // pid must never reach the liveness check.
    if pid == 0 || pid > i32::MAX as u32 {
        return None;
    }
    seq_part.parse::<u64>().ok()?;
    Some(pid)
}

fn is_ascii_digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

/// Whether `pid` refers to a live process on this host.
///
/// Conservative: any answer other than `ESRCH` (including permission errors or
/// a non-Unix target, where liveness cannot be checked) counts as alive, so
/// only the age ceiling can reap the file.
#[cfg(unix)]
fn pid_is_alive(pid: u32) -> bool {
    // The parser guarantees `1 <= pid <= i32::MAX`, so this conversion cannot
    // yield 0 or a negative process-group id.
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return true;
    };
    if pid <= 0 {
        return true;
    }
    // SAFETY: `kill(pid, 0)` only checks whether the process exists and never
    // delivers a signal. The pid was range-checked above.
    let result = unsafe { libc::kill(pid, 0) };
    if result == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// Non-Unix targets have no dependency-free liveness probe here; degrade to
/// the age ceiling so a live import is never deleted.
#[cfg(not(unix))]
fn pid_is_alive(_pid: u32) -> bool {
    true
}

/// Store PDF bytes in the library and register the document in the database.
///
/// The content hash is the document id, so importing the same file twice (or
/// downloading an already-synced copy) is a no-op that returns the same row.
#[cfg(test)]
pub fn import_pdf_bytes(
    bytes: Vec<u8>,
    file_name: &str,
    library_dir: &Path,
    db: &Db,
    remote_key: Option<String>,
    bucket: Option<&str>,
) -> Result<Document> {
    let id = sha256_hex(&bytes);
    let size_bytes = bytes.len() as u64;
    let target: PathBuf = library_dir.join(format!("{id}.pdf"));
    let staged = staging_pdf_path(library_dir);
    if let Err(error) = std::fs::write(&staged, &bytes) {
        let _ = std::fs::remove_file(&staged);
        return Err(error).with_context(|| format!("writing {}", staged.display()));
    }
    commit_staging(&staged, &target, &id, size_bytes)?;
    register_document(id, &target, size_bytes, file_name, db, remote_key, bucket)
}

/// Adopt a staged bucket download only if its key has not been removed while
/// the request was in flight. A rejected download leaves no newly moved local
/// copy and cannot recreate the document row.
pub(crate) fn import_staged_pdf_file_from_bucket(
    staged: &Path,
    file_name: &str,
    library_dir: &Path,
    db: &Db,
    remote_key: &str,
    bucket: &str,
) -> Result<Option<Document>> {
    let (id, size_bytes) = match sha256_file(staged) {
        Ok(staged) => staged,
        Err(error) => {
            let _ = std::fs::remove_file(staged);
            return Err(error);
        }
    };
    let target = library_dir.join(format!("{id}.pdf"));
    let created_target = commit_staging(staged, &target, &id, size_bytes)?;
    let document = document_for_file(
        id.clone(),
        &target,
        size_bytes,
        file_name,
        Some(remote_key.to_string()),
        Some(bucket.to_string()),
        FileOrigin::Library,
    );
    let registered = db.register_remote_document(&document, bucket, remote_key);
    if matches!(&registered, Ok(None)) && created_target && db.get_document(&id)?.is_none() {
        let _ = std::fs::remove_file(&target);
    }
    registered
}

/// Register a mounted bucket object only if the user has not removed its key
/// while the sync was reading it.
pub(crate) fn import_pdf_reference_from_bucket(
    local_path: &Path,
    file_name: &str,
    db: &Db,
    remote_key: &str,
    bucket: &str,
) -> Result<Option<Document>> {
    let (id, size_bytes) = sha256_file(local_path)?;
    let document = document_for_file(
        id,
        local_path,
        size_bytes,
        file_name,
        Some(remote_key.to_string()),
        Some(bucket.to_string()),
        FileOrigin::External,
    );
    db.register_remote_document(&document, bucket, remote_key)
}

fn register_document(
    id: String,
    local_path: &Path,
    size_bytes: u64,
    file_name: &str,
    db: &Db,
    remote_key: Option<String>,
    bucket: Option<&str>,
) -> Result<Document> {
    // Re-importing an existing document must not overwrite the title (or
    // reading state) derived from its original file name with the hash name.
    if let Some(mut existing) = db.get_document(&id)? {
        if existing.remote_key.is_none()
            && let Some(key) = remote_key
        {
            db.set_remote_key(&id, Some(&key), bucket)?;
            existing.remote_key = Some(key);
            existing.bucket = bucket.map(str::to_string);
        }
        // The old copy may have been removed: point the document at the file
        // we just found (or wrote) so it can be opened and synced again.
        if !Path::new(&existing.local_path).exists() {
            db.set_local_path(&id, local_path)?;
            existing.local_path = local_path.to_string_lossy().to_string();
        }
        return Ok(existing);
    }

    let document = document_for_file(
        id,
        local_path,
        size_bytes,
        file_name,
        remote_key,
        bucket.map(str::to_string),
        FileOrigin::Library,
    );
    db.upsert_document(&document)?;
    Ok(document)
}

fn document_for_file(
    id: String,
    local_path: &Path,
    size_bytes: u64,
    file_name: &str,
    remote_key: Option<String>,
    bucket: Option<String>,
    origin: FileOrigin,
) -> Document {
    let now = now_unix();
    Document {
        id,
        title: title_from_file_name(file_name),
        file_name: file_name.to_string(),
        local_path: local_path.to_string_lossy().to_string(),
        size_bytes,
        page_count: page_count_of(local_path, origin),
        remote_key,
        bucket,
        created_at: now,
        updated_at: now,
        last_opened_at: None,
    }
}

/// Durably move a finished staging file onto its content-addressed target.
///
/// The bytes must reach stable storage before publishing the target name, and
/// the directory entry must be synced after the rename. A target left by an
/// older non-durable import is only reusable when its bytes still match the
/// expected content hash; otherwise the staged copy repairs it.
fn commit_staging(
    staged: &Path,
    target: &Path,
    expected_id: &str,
    expected_size: u64,
) -> Result<bool> {
    let result = (|| {
        sync_file(staged)?;

        if file_matches_content(target, expected_id, expected_size) {
            // The existing entry may have been published by an older version
            // without syncing file data or the containing directory.
            sync_file(target)?;
            if let Err(error) = std::fs::remove_file(staged)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                return Err(error).with_context(|| format!("removing {}", staged.display()));
            }
            sync_parent_directory(target)?;
            return Ok(false);
        }

        replace_staging_file(staged, target)
            .with_context(|| format!("moving into {}", target.display()))?;
        sync_parent_directory(target)?;
        Ok(true)
    })();

    if result.is_err() {
        let _ = std::fs::remove_file(staged);
    }
    result
}

/// Whether a local PDF still matches its content-addressed id and stored size.
pub(crate) fn file_matches_content(path: &Path, expected_id: &str, expected_size: u64) -> bool {
    matches!(
        sha256_file(path),
        Ok((id, size)) if id == expected_id && size == expected_size
    )
}

fn sync_file(path: &Path) -> Result<()> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .with_context(|| format!("opening {} for durable import", path.display()))?;
    file.sync_all()
        .with_context(|| format!("syncing {} to durable storage", path.display()))?;
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;

        // SAFETY: `file` owns a live descriptor, and F_FULLFSYNC takes no
        // variadic argument. Unlike fsync alone, it also flushes device caches.
        let result = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_FULLFSYNC) };
        if result == -1 {
            return Err(std::io::Error::last_os_error())
                .with_context(|| format!("fully syncing {} to storage", path.display()));
        }
    }
    Ok(())
}

fn sync_parent_directory(path: &Path) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("{} has no parent directory", path.display()))?;
    #[cfg(unix)]
    {
        File::open(parent)
            .with_context(|| format!("opening {} for durable import", parent.display()))?
            .sync_all()
            .with_context(|| format!("syncing {} after import", parent.display()))
    }
    #[cfg(not(unix))]
    {
        let _ = parent;
        Ok(())
    }
}

fn replace_staging_file(staged: &Path, target: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    if target.exists() {
        // Windows rename does not replace an existing file. Removing a bad
        // target first can briefly leave the DB row without a local file, but
        // never leaves the corrupt content-addressed file in place.
        std::fs::remove_file(target)?;
    }
    std::fs::rename(staged, target)
}

/// Copy `source` to `destination` in bounded chunks while computing its
/// SHA-256 digest, returning the hex digest and byte count.
fn copy_file_with_hash(source: &Path, destination: &Path) -> Result<(String, u64)> {
    let mut reader = File::open(source).with_context(|| format!("reading {}", source.display()))?;
    let mut writer =
        File::create(destination).with_context(|| format!("writing {}", destination.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; STREAM_BUFFER_BYTES];
    let mut size = 0u64;
    loop {
        let read = reader
            .read(&mut buffer)
            .with_context(|| format!("reading {}", source.display()))?;
        if read == 0 {
            break;
        }
        let bytes = &buffer[..read];
        hasher.update(bytes);
        writer
            .write_all(bytes)
            .with_context(|| format!("writing {}", destination.display()))?;
        size += read as u64;
    }
    writer
        .flush()
        .with_context(|| format!("writing {}", destination.display()))?;
    Ok((hex_digest(&hasher.finalize()), size))
}

/// Hash a file in bounded chunks, returning the hex digest and byte count.
fn sha256_file(path: &Path) -> Result<(String, u64)> {
    let mut reader = File::open(path).with_context(|| format!("reading {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; STREAM_BUFFER_BYTES];
    let mut size = 0u64;
    loop {
        let read = reader
            .read(&mut buffer)
            .with_context(|| format!("reading {}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        size += read as u64;
    }
    Ok((hex_digest(&hasher.finalize()), size))
}

/// Inspect a PDF's page count.
///
/// Immutable library copies are inspected through a read-only memory map, so
/// importing a large book never loads its bytes into memory. A mounted bucket
/// object is read into memory instead: the mount client can truncate or
/// rewrite it at any time, and reading through a stale mapping past the new
/// end of file raises `SIGBUS`.
fn page_count_of(path: &Path, origin: FileOrigin) -> Option<u32> {
    let pdf = match origin {
        FileOrigin::Library => {
            let file = File::open(path).ok()?;
            // SAFETY: only content-addressed library files are mapped. The
            // library publishes them by rename and never changes them in
            // place, and the mapping is dropped before this function returns.
            let bytes = unsafe { memmap2::Mmap::map(&file).ok()? };
            hayro::hayro_syntax::Pdf::new(Arc::new(bytes)).ok()?
        }
        FileOrigin::External => {
            let bytes = std::fs::read(path).ok()?;
            hayro::hayro_syntax::Pdf::new(bytes).ok()?
        }
    };
    Some(pdf.pages().len() as u32)
}

/// Distinguishes staging files written for the same content at the same time:
/// two bucket objects with identical bytes can import concurrently.
static NEXT_STAGING: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex_digest(&hasher.finalize())
}

fn hex_digest(digest: &[u8]) -> String {
    use std::fmt::Write;
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

pub fn title_from_file_name(file_name: &str) -> String {
    let stem = file_name
        .strip_suffix(".pdf")
        .or_else(|| file_name.strip_suffix(".PDF"))
        .unwrap_or(file_name);
    let title = stem.replace(['_', '-'], " ");
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        "Untitled".to_string()
    } else {
        title
    }
}

/// Turn user input into a document name that is safe to use as a display title
/// and as a bucket object name. The `.pdf` suffix is optional in the input and
/// the text is kept exactly as typed (casing and punctuation included); only
/// path separators and control characters are replaced, since the name also
/// becomes a file name.
pub fn normalize_document_name(input: &str) -> String {
    let trimmed = input.trim();
    let stem = match trimmed.rsplit_once('.') {
        Some((stem, extension)) if extension.eq_ignore_ascii_case("pdf") => stem,
        _ => trimmed,
    };

    let cleaned: String = stem
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\') {
                ' '
            } else {
                c
            }
        })
        .collect();

    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a one-page PDF with a valid cross-reference table.
    fn tiny_pdf() -> Vec<u8> {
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
        out
    }

    #[test]
    fn imports_a_pdf_once() {
        let db = Db::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.pdf");
        std::fs::write(&path, tiny_pdf()).unwrap();

        let first = import_pdf_file(&path, dir.path(), &db, None).unwrap();
        let second = import_pdf_file(&path, dir.path(), &db, None).unwrap();

        assert_eq!(first.id, second.id);
        assert_eq!(first.page_count, Some(1));
        assert!(Path::new(&first.local_path).exists());
        assert_eq!(db.list_library(None).unwrap().len(), 1);
    }

    #[test]
    fn reimport_keeps_the_existing_title() {
        let db = Db::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let bytes = tiny_pdf();

        let first = import_pdf_bytes(
            bytes.clone(),
            "attention_is_all_you_need.pdf",
            dir.path(),
            &db,
            None,
            None,
        )
        .unwrap();
        let second = import_pdf_bytes(bytes, "4f2a9c1e.pdf", dir.path(), &db, None, None).unwrap();

        assert_eq!(first.id, second.id);
        assert_eq!(second.title, "attention is all you need");
        assert_eq!(db.list_library(None).unwrap().len(), 1);
    }

    #[test]
    fn a_mounted_file_is_registered_in_place() {
        let db = Db::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mount = dir.path().join("mount");
        std::fs::create_dir_all(&mount).unwrap();
        let path = mount.join("book.pdf");
        let bytes = tiny_pdf();
        std::fs::write(&path, &bytes).unwrap();

        let document =
            import_pdf_reference_from_bucket(&path, "book.pdf", &db, "book.pdf", "mount:/mnt")
                .unwrap()
                .unwrap();

        assert_eq!(document.local_path, path.to_string_lossy());
        assert_eq!(document.remote_key.as_deref(), Some("book.pdf"));
        assert_eq!(document.bucket.as_deref(), Some("mount:/mnt"));
        assert_eq!(document.size_bytes, bytes.len() as u64);
        assert_eq!(document.page_count, Some(1));
        assert_eq!(db.list_library(None).unwrap().len(), 1);
    }

    #[test]
    fn reimport_replaces_a_torn_file_at_the_content_addressed_name() {
        let db = Db::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let bytes = tiny_pdf();
        let path = dir.path().join("sample.pdf");
        std::fs::write(&path, &bytes).unwrap();

        let first = import_pdf_file(&path, dir.path(), &db, None).unwrap();
        let stored = PathBuf::from(&first.local_path);
        // Power loss after the rename can leave corrupted bytes even when the
        // file's length survives. A later import must verify the content hash.
        let mut torn = bytes.clone();
        torn[bytes.len() / 2] ^= 0xff;
        std::fs::write(&stored, &torn).unwrap();

        let second = import_pdf_file(&path, dir.path(), &db, None).unwrap();

        assert_eq!(second.id, first.id);
        assert_eq!(std::fs::read(&stored).unwrap(), bytes);
        assert_eq!(std::fs::metadata(&stored).unwrap().len(), second.size_bytes);
        let staging: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".import."))
            .collect();
        assert!(
            staging.is_empty(),
            "a good staging copy was left behind: {staging:?}"
        );
    }

    #[test]
    fn reimport_repairs_a_missing_local_file() {
        let db = Db::open_in_memory().unwrap();
        let first_dir = tempfile::tempdir().unwrap();
        let second_dir = tempfile::tempdir().unwrap();
        let bytes = tiny_pdf();
        let first =
            import_pdf_bytes(bytes.clone(), "a.pdf", first_dir.path(), &db, None, None).unwrap();
        std::fs::remove_file(&first.local_path).unwrap();

        let second = import_pdf_bytes(bytes, "a.pdf", second_dir.path(), &db, None, None).unwrap();

        assert_eq!(second.id, first.id);
        assert_eq!(
            second.local_path,
            second_dir
                .path()
                .join(format!("{}.pdf", first.id))
                .to_string_lossy()
        );
        assert!(Path::new(&second.local_path).exists());
    }

    #[test]
    fn hashing_is_stable() {
        assert_eq!(
            sha256_hex(b"genesis"),
            "aeebad4a796fcc2e15dc4c6061b45ed9b373f26adfc798ca7d2d8cc58182718e"
        );
    }

    #[test]
    fn titles_are_humanized() {
        assert_eq!(
            title_from_file_name("attention_is_all_you_need.pdf"),
            "attention is all you need"
        );
        assert_eq!(title_from_file_name("clean-code.pdf"), "clean code");
        assert_eq!(title_from_file_name(".pdf"), "Untitled");
    }

    #[test]
    fn document_names_are_cleaned_up() {
        assert_eq!(normalize_document_name("  My Book.pdf "), "My Book");
        assert_eq!(normalize_document_name("a/b: c"), "a b: c");
        assert_eq!(
            normalize_document_name("attention is all you need"),
            "attention is all you need"
        );
        assert_eq!(
            normalize_document_name("attention_is_all_you_need.pdf"),
            "attention_is_all_you_need"
        );
        assert_eq!(
            normalize_document_name("the PDF handbook"),
            "the PDF handbook"
        );
        assert_eq!(
            normalize_document_name("(Draft) don't panic!"),
            "(Draft) don't panic!"
        );
        assert_eq!(normalize_document_name("   "), "");
    }
}
