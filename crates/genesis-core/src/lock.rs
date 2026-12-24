//! Advisory file locks used to coordinate app processes.
//!
//! The single-instance guard keeps two copies of the app from running at once.
//! The update installer takes a second lock next to the installed binary so
//! overlapping installers cannot clobber each other's bundle.

use std::{
    fs::{File, OpenOptions},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result};

/// Command-line argument the updater passes to the app it launches. The new
/// process waits for the outgoing one to release the single-instance lock
/// instead of exiting at startup.
pub const WAIT_FOR_INSTANCE_ARG: &str = "--wait-for-instance";

/// Name of the single-instance lock file in the application data directory.
const INSTANCE_LOCK_FILE: &str = "instance.lock";

/// How often a waiting caller retries a held lock.
const RETRY_INTERVAL: Duration = Duration::from_millis(50);

/// An exclusive advisory lock on a file. The lock is released when the value
/// is dropped or when the holding process exits, so a crash never leaves a
/// stale lock behind.
#[derive(Debug)]
pub struct FileLock {
    _file: File,
}

impl FileLock {
    /// Lock `path` without waiting. Returns `Ok(None)` when another process or
    /// open file handle already holds the lock.
    pub fn try_acquire(path: &Path) -> Result<Option<Self>> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)
            .with_context(|| format!("could not open {}", path.display()))?;
        if try_lock(&file).with_context(|| format!("could not lock {}", path.display()))? {
            Ok(Some(Self { _file: file }))
        } else {
            Ok(None)
        }
    }

    /// Lock `path`, retrying until `timeout` elapses. Returns `Ok(None)` if
    /// the lock is still held at the deadline.
    pub fn acquire_within(path: &Path, timeout: Duration) -> Result<Option<Self>> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(lock) = Self::try_acquire(path)? {
                return Ok(Some(lock));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            thread::sleep(RETRY_INTERVAL);
        }
    }
}

/// The single-instance guard, held for as long as the app's `main` runs.
#[derive(Debug)]
pub struct InstanceLock {
    _lock: FileLock,
}

impl InstanceLock {
    /// Take the single-instance lock without waiting. Returns `Ok(None)` when
    /// another instance is already running.
    pub fn try_acquire(data_dir: &Path) -> Result<Option<Self>> {
        Ok(FileLock::try_acquire(&instance_lock_path(data_dir))?.map(|lock| Self { _lock: lock }))
    }

    /// Take the single-instance lock, waiting up to `timeout` for a previous
    /// instance to exit. The updater uses this for its restart handoff.
    pub fn acquire_within(data_dir: &Path, timeout: Duration) -> Result<Option<Self>> {
        Ok(
            FileLock::acquire_within(&instance_lock_path(data_dir), timeout)?
                .map(|lock| Self { _lock: lock }),
        )
    }
}

/// Path of the single-instance lock file inside the app data directory.
#[must_use]
pub fn instance_lock_path(data_dir: &Path) -> PathBuf {
    data_dir.join(INSTANCE_LOCK_FILE)
}

/// Try to take an exclusive, non-blocking lock on `file`.
#[cfg(unix)]
fn try_lock(file: &File) -> std::io::Result<bool> {
    use std::os::fd::AsRawFd as _;

    // SAFETY: `file` owns a valid open descriptor for the duration of the call
    // and `flock` only reads the descriptor number.
    let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if result == 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    if error.kind() == std::io::ErrorKind::WouldBlock {
        Ok(false)
    } else {
        Err(error)
    }
}

#[cfg(not(unix))]
fn try_lock(file: &File) -> std::io::Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(std::fs::TryLockError::WouldBlock) => Ok(false),
        Err(std::fs::TryLockError::Error(error)) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("genesis-lock-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_held_file_lock_keeps_other_holders_out_until_it_is_dropped() {
        let dir = temp_dir("file");
        let path = dir.join("test.lock");
        let first = FileLock::try_acquire(&path).unwrap().expect("first lock");
        assert!(
            FileLock::try_acquire(&path).unwrap().is_none(),
            "a second holder must not take a held lock"
        );
        drop(first);
        let second = FileLock::try_acquire(&path).unwrap();
        assert!(second.is_some(), "the lock is released when dropped");
        drop(second);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn waiting_for_a_lock_times_out_while_it_stays_held() {
        let dir = temp_dir("wait");
        let path = dir.join("test.lock");
        let first = FileLock::try_acquire(&path).unwrap().expect("first lock");
        let start = Instant::now();
        let waited = FileLock::acquire_within(&path, Duration::from_millis(150)).unwrap();
        assert!(waited.is_none());
        assert!(start.elapsed() >= Duration::from_millis(150));
        drop(first);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn waiting_for_a_lock_takes_over_after_it_is_released() {
        let dir = temp_dir("handoff");
        let path = dir.join("test.lock");
        let first = FileLock::try_acquire(&path).unwrap().expect("first lock");
        let releaser = thread::spawn(move || {
            thread::sleep(Duration::from_millis(60));
            drop(first);
        });
        let taken = FileLock::acquire_within(&path, Duration::from_secs(2)).unwrap();
        releaser.join().unwrap();
        assert!(taken.is_some());
        drop(taken);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_instance_lock_lives_in_the_data_directory() {
        let dir = temp_dir("instance");
        assert_eq!(instance_lock_path(&dir), dir.join("instance.lock"));
        let first = InstanceLock::try_acquire(&dir).unwrap().expect("first");
        assert!(
            InstanceLock::try_acquire(&dir).unwrap().is_none(),
            "a second app instance must not start"
        );
        assert!(instance_lock_path(&dir).exists());
        drop(first);
        let second = InstanceLock::try_acquire(&dir).unwrap();
        assert!(second.is_some());
        drop(second);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_restarting_instance_waits_for_the_previous_one_to_exit() {
        let dir = temp_dir("restart");
        let first = InstanceLock::try_acquire(&dir).unwrap().expect("first");
        let releaser = thread::spawn(move || {
            thread::sleep(Duration::from_millis(80));
            drop(first);
        });
        let taken = InstanceLock::acquire_within(&dir, Duration::from_secs(2)).unwrap();
        releaser.join().unwrap();
        assert!(
            taken.is_some(),
            "the relaunched instance should take over once the old one quits"
        );
        drop(taken);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
