//! Deferring a quit request while an update install is running.
//!
//! Replacing the app bundle must not be interrupted by the process exiting.
//! The quit paths (⌘Q in `app::actions`, the menu's Quit item, and closing the
//! last window in `main`) ask [`request_quit`]: while an install is running
//! the request is remembered in [`QUIT_GATE`] instead of quitting, and the
//! update controller performs the quit as soon as the install finishes — on
//! success, on failure, and after a panic, because the install scope is held
//! by the RAII [`InstallGuard`].
//!
//! Native macOS terminate requests (Dock ▸ Quit and Apple `quit` events sent
//! straight to NSApplication) do not go through those call sites. GPUI Fast's
//! macOS platform only implements `applicationWillTerminate:`, which runs
//! after termination is already committed and cannot defer it, so
//! [`install_macos_terminate_hook`] adds an `applicationShouldTerminate:`
//! method to the platform's application delegate at startup. While an install
//! runs it answers `NSTerminateLater`; when the install finishes the update
//! controller replies with `replyToApplicationShouldTerminate:` and AppKit
//! terminates. Both paths share [`QUIT_GATE`], so a single pending quit is
//! remembered and answered once.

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

/// What kind of quit request is waiting for an install to finish.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeferredQuit {
    /// ⌘Q, the menu's Quit item, or closing the last window: the caller quits
    /// through GPUI once the install ends.
    InApp,
    /// A native macOS terminate request (Dock ▸ Quit, an Apple `quit` event).
    /// AppKit returned `NSTerminateLater` and waits for the caller to answer
    /// with `replyToApplicationShouldTerminate:`.
    NativeTerminate,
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
    /// The pending quit came from AppKit waiting for
    /// `applicationShouldTerminate:`, so the update controller must answer
    /// AppKit instead of calling quit again.
    native_terminate_pending: bool,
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
                native_terminate_pending: false,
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

    /// Ask AppKit's `applicationShouldTerminate:` question: whether the
    /// process may terminate now or has to wait for a running install.
    ///
    /// A request that has to wait is remembered as
    /// [`DeferredQuit::NativeTerminate`], so the update controller answers the
    /// waiting AppKit request once the install ends. When no install is
    /// running, the caller may answer `NSTerminateNow` right away; that
    /// termination supersedes any earlier deferred quit.
    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    pub(crate) fn request_native_terminate(&self) -> QuitWhen {
        let mut state = self.lock();
        if state.installs > 0 {
            state.quit_pending = true;
            state.native_terminate_pending = true;
            QuitWhen::AfterInstall
        } else {
            state.quit_pending = false;
            state.native_terminate_pending = false;
            QuitWhen::Now
        }
    }

    /// The deferred quit, when a quit was requested during an install and no
    /// install scope is open any more. The caller performs the quit; the
    /// request is cleared so it runs only once.
    ///
    /// A native macOS terminate request wins over an in-app quit requested
    /// while the install ran: AppKit is waiting for an answer and the pending
    /// termination carries the quit out.
    pub(crate) fn take_deferred_quit(&self) -> Option<DeferredQuit> {
        let mut state = self.lock();
        if state.installs > 0 {
            return None;
        }
        if state.native_terminate_pending {
            state.native_terminate_pending = false;
            state.quit_pending = false;
            Some(DeferredQuit::NativeTerminate)
        } else if state.quit_pending {
            state.quit_pending = false;
            Some(DeferredQuit::InApp)
        } else {
            None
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

/// Perform the quit that was deferred while the install ran.
///
/// Called on the foreground thread once the install task has ended. An in-app
/// request quits through GPUI (`quit_app`); a native macOS terminate request
/// is answered with `replyToApplicationShouldTerminate:` so AppKit proceeds
/// with the termination it already started.
pub(crate) fn perform_deferred_quit(quit: DeferredQuit, quit_app: impl FnOnce()) {
    match quit {
        DeferredQuit::InApp => {
            tracing::info!("performing the quit deferred by the update install");
            quit_app();
        }
        DeferredQuit::NativeTerminate => {
            tracing::info!("answering the native macOS terminate deferred by the update install");
            #[cfg(target_os = "macos")]
            macos::reply_to_should_terminate();
            #[cfg(not(target_os = "macos"))]
            quit_app();
        }
    }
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

/// Ask AppKit's `applicationShouldTerminate:` question: whether termination
/// can proceed now or has to wait for a running update install.
#[cfg(target_os = "macos")]
fn request_native_terminate() -> QuitWhen {
    QUIT_GATE.request_native_terminate()
}

/// Install an `applicationShouldTerminate:` method on the macOS application
/// delegate so native terminate requests consult the quit gate.
///
/// GPUI Fast's macOS platform only implements `applicationWillTerminate:`,
/// which runs after termination is already committed and cannot defer it.
/// Dock ▸ Quit and Apple `quit` events call `-[NSApplication terminate:]`,
/// which asks the delegate's `applicationShouldTerminate:` first. This adds
/// that method to the delegate class that GPUI Fast installed at runtime: it
/// answers `NSTerminateLater` while an update install is running, and the
/// update controller replies with `replyToApplicationShouldTerminate:` when
/// the install finishes.
///
/// Call once from the main thread after the app has launched (from
/// `main.rs`'s `init`, which runs inside `applicationDidFinishLaunching:`).
/// A no-op when there is no delegate or the delegate already implements the
/// method.
#[cfg(target_os = "macos")]
pub fn install_macos_terminate_hook() {
    macos::install_delegate_hook();
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::CStr;

    use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
    use objc2::{class, msg_send, sel};

    use super::{QuitWhen, request_native_terminate};

    /// `NSApplicationTerminateReply` values from AppKit's `NSApplication.h`.
    const TERMINATE_NOW: usize = 1;
    const TERMINATE_LATER: usize = 2;

    /// Type encoding of
    /// `NSUInteger applicationShouldTerminate:(NSApplication *)sender`:
    /// return value, `self`, `_cmd`, sender.
    const SHOULD_TERMINATE_TYPES: &CStr = c"Q@:@";

    /// Type of the Objective-C method implementation we install.
    type ShouldTerminateFn = extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject) -> usize;

    /// The delegate callback AppKit sends when a terminate request arrives
    /// (Dock ▸ Quit, an Apple `quit` event, or `-[NSApplication terminate:]`).
    ///
    /// While an install runs it returns `NSTerminateLater`, which tells AppKit
    /// to wait for `replyToApplicationShouldTerminate:` instead of terminating
    /// the process mid-install; otherwise termination proceeds immediately.
    extern "C-unwind" fn application_should_terminate(
        _delegate: &AnyObject,
        _cmd: Sel,
        _sender: *mut AnyObject,
    ) -> usize {
        match request_native_terminate() {
            QuitWhen::Now => TERMINATE_NOW,
            QuitWhen::AfterInstall => {
                tracing::info!(
                    "deferring native macOS terminate until the update install finishes"
                );
                TERMINATE_LATER
            }
        }
    }

    pub(super) fn install_delegate_hook() {
        let Some(_main_thread) = objc2::MainThreadMarker::new() else {
            tracing::warn!("the macOS terminate hook must be installed on the main thread");
            return;
        };
        // SAFETY: AppKit and GPUI Fast have created the shared application and
        // installed their delegate before this runs from `init`, which is
        // called inside `applicationDidFinishLaunching:`.
        unsafe {
            let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            if app.is_null() {
                tracing::warn!("no shared NSApplication; native quit cannot be gated");
                return;
            }
            let delegate: *mut AnyObject = msg_send![app, delegate];
            if delegate.is_null() {
                tracing::warn!("no macOS application delegate; native quit cannot be gated");
                return;
            }
            let class = (&*delegate).class();
            let selector = sel!(applicationShouldTerminate:);
            if class.responds_to(selector) {
                tracing::warn!(
                    "the macOS application delegate already implements \
                     applicationShouldTerminate:; not replacing it"
                );
                return;
            }
            let imp: Imp =
                std::mem::transmute::<ShouldTerminateFn, Imp>(application_should_terminate);
            let added: Bool = objc2::ffi::class_addMethod(
                (class as *const AnyClass).cast_mut(),
                selector,
                imp,
                SHOULD_TERMINATE_TYPES.as_ptr(),
            );
            if added.as_bool() {
                tracing::debug!("installed applicationShouldTerminate: on the macOS delegate");
            } else {
                tracing::warn!(
                    "could not install applicationShouldTerminate:; native quit may interrupt an update install"
                );
            }
        }
    }

    /// Answer the `applicationShouldTerminate:` call that returned
    /// `NSTerminateLater`, so AppKit proceeds with the termination the user
    /// asked for.
    pub(super) fn reply_to_should_terminate() {
        let Some(_main_thread) = objc2::MainThreadMarker::new() else {
            tracing::warn!("replyToApplicationShouldTerminate: must be sent from the main thread");
            return;
        };
        // SAFETY: called on the main thread from the update controller after
        // the install finished; the shared application is live for the process.
        unsafe {
            let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            if app.is_null() {
                return;
            }
            let _: () = msg_send![app, replyToApplicationShouldTerminate: Bool::YES];
        }
    }
}
