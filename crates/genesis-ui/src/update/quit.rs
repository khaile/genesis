//! Deferring a quit request while an update install is running.
//!
//! Replacing the app bundle must not be interrupted by the process exiting.
//! The quit paths (⌘Q in `app::actions` and the last-window close in `main`)
//! ask [`request_quit`]: while an install is running the request is remembered
//! in [`QUIT_GATE`] instead of quitting, and the update controller performs the
//! quit as soon as the install finishes — on success, on failure, and after a
//! panic, because the install scope is held by the RAII [`InstallGuard`].
//!
//! GPUI Fast's macOS platform only implements `applicationWillTerminate:`,
//! which runs after a native `terminate:` is already committed and cannot
//! defer it. Native terminate requests (Dock ▸ Quit, Apple events) therefore
//! bypass this gate; the atomic bundle swap in `install.rs` is what keeps the
//! installed bundle intact on that path.

use std::sync::{Mutex, MutexGuard, PoisonError};

/// Whether a quit request can run now or has to wait for a running install.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuitWhen {
    /// No install is running: the caller quits immediately.
    Now,
    /// An install is running: the quit is remembered in [`QUIT_GATE`] and
    /// performed when the install finishes.
    AfterInstall,
}

/// What [`QUIT_GATE`] tracks.
#[derive(Debug)]
struct GateState {
    /// Install scopes currently running. Scopes nest — the update controller
    /// holds one for the whole download-and-install and `install_payload`
    /// holds one for the bundle swap — so this is a count.
    installs: usize,
    /// A quit was requested while an install ran and has not run yet.
    quit_pending: bool,
}

/// Tracks installs in progress and a quit requested while one ran.
///
/// The process shares one gate, [`QUIT_GATE`]. Tests build their own so they
/// never depend on what other tests are installing.
#[derive(Debug)]
pub(crate) struct QuitGate {
    state: Mutex<GateState>,
}

impl QuitGate {
    /// A gate with no install running and no quit pending.
    pub(crate) const fn new() -> Self {
        Self {
            state: Mutex::new(GateState {
                installs: 0,
                quit_pending: false,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, GateState> {
        // The lock is only held for a few field updates, so it cannot be
        // poisoned in practice; recover the state rather than panicking inside
        // a quit path if it ever were.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether an install scope is running right now. Tests assert the gate
    /// is released after every exit path with it.
    #[cfg(test)]
    pub(crate) fn install_in_progress(&self) -> bool {
        self.lock().installs > 0
    }

    /// Ask to quit: [`QuitWhen::AfterInstall`] when an install is running —
    /// the request is remembered for [`QuitGate::take_deferred_quit`] — or
    /// [`QuitWhen::Now`] when the caller should quit immediately.
    pub(crate) fn request_quit(&self) -> QuitWhen {
        let mut state = self.lock();
        if state.installs > 0 {
            state.quit_pending = true;
            QuitWhen::AfterInstall
        } else {
            // The caller quits now, so nothing is left to do when an
            // already-finished install's guard drops.
            state.quit_pending = false;
            QuitWhen::Now
        }
    }

    /// The deferred quit, when a quit was requested during an install and no
    /// install scope is open any more. The caller performs the quit; the
    /// request is cleared so it runs only once.
    pub(crate) fn take_deferred_quit(&self) -> bool {
        let mut state = self.lock();
        if state.installs == 0 && state.quit_pending {
            state.quit_pending = false;
            true
        } else {
            false
        }
    }

    /// Open an install scope until the returned guard drops.
    pub(crate) fn guard(&'static self) -> InstallGuard {
        self.lock().installs += 1;
        InstallGuard { gate: self }
    }
}

/// The process-wide quit gate shared by the quit paths and the installer.
pub(crate) static QUIT_GATE: QuitGate = QuitGate::new();

/// Ask to quit the app.
///
/// Returns [`QuitWhen::AfterInstall`] while an update install is running: the
/// request is remembered and the update controller quits once the install
/// finishes, so the process is never terminated mid-install. Returns
/// [`QuitWhen::Now`] when the caller may quit right away.
pub fn request_quit() -> QuitWhen {
    QUIT_GATE.request_quit()
}

/// Keeps the quit gate closed while an update install runs.
///
/// Every install entry point holds one for its whole duration: the update
/// controller (both the manual "Update" toast and automatic updates) around
/// the download-and-install task, and `install_payload` around the bundle
/// swap. Dropping the guard reopens the gate, so it is released on success,
/// on error and while unwinding from a panic.
#[must_use = "dropping the guard reopens the quit gate immediately"]
pub(crate) struct InstallGuard {
    gate: &'static QuitGate,
}

impl Drop for InstallGuard {
    fn drop(&mut self) {
        let mut state = self.gate.lock();
        state.installs = state.installs.saturating_sub(1);
    }
}
