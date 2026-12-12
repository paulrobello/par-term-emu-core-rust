//! Windows: what tells the daemon a pane's process has exited.
//!
//! The ConPTY reader never reports the end of a pane's output when the
//! process exits (conhost keeps its end of the pipe open), so the exit
//! callback had nothing to set it off, and the reaper found the exit on its
//! own poll. A threadpool wait on the process handle does it at once: when
//! the process ends, the wait runs the callback, which wakes the reaper
//! (`crate::mux::server::note_pane_exit`). The poll stays as the backstop.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::ptr;
use std::sync::Arc;
use windows_sys::Win32::Foundation::{
    DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, RegisterWaitForSingleObject, UnregisterWaitEx, INFINITE, WT_EXECUTEONLYONCE,
};

/// What the wait runs once the process has exited.
type ExitCallback = Arc<dyn Fn() + Send + Sync>;

/// A threadpool wait that runs a callback once the process behind a handle
/// has exited.
pub(crate) struct ExitWait {
    wait: HANDLE,
    /// The callback's context, released once no callback can run again.
    context: *mut WaitContext,
    /// The wait's own copy of the process handle. The wait needs it open
    /// until it is unregistered, whatever the session does with its own.
    /// Declared last so it closes after the unregister.
    #[expect(dead_code, reason = "held only for its Drop (keeping the handle open)")]
    process: OwnedHandle,
}

// SAFETY: the wait handle is an opaque value the thread pool hands out, and
// the context is read only by the wait's callback, on a thread pool thread,
// and released by the unregister that waits for that callback. Neither
// depends on the thread it runs on.
unsafe impl Send for ExitWait {}
unsafe impl Sync for ExitWait {}

struct WaitContext {
    callback: ExitCallback,
}

/// The threadpool's callback. A process handle is signalled once, when the
/// process ends, and the wait is one-shot.
unsafe extern "system" fn on_exit(context: *mut std::ffi::c_void, _timed_out: u8) {
    // SAFETY: the context lives until the wait is unregistered, and the
    // unregister waits for this callback to return.
    let context = unsafe { &*(context as *const WaitContext) };
    (context.callback)();
}

impl ExitWait {
    /// Run `callback` once the process behind `handle` has exited. `None`
    /// when the wait cannot be registered: the reaper's backstop is then
    /// what finds the exit.
    pub(crate) fn new(handle: RawHandle, callback: ExitCallback) -> Option<Self> {
        // SAFETY: every handle is live and both out-pointers are valid for
        // one handle; the call only reads `handle`.
        let mut copy: HANDLE = ptr::null_mut();
        let copied = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                handle,
                GetCurrentProcess(),
                &mut copy,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        if copied == 0 {
            return None;
        }
        // SAFETY: `copy` is a new handle nobody else owns.
        let process = unsafe { OwnedHandle::from_raw_handle(copy) };

        let context = Box::into_raw(Box::new(WaitContext { callback }));
        let mut wait: HANDLE = ptr::null_mut();
        // SAFETY: the wait handle, the process handle and the context are
        // all live for the call.
        let registered = unsafe {
            RegisterWaitForSingleObject(
                &mut wait,
                process.as_raw_handle(),
                Some(on_exit),
                context.cast(),
                INFINITE,
                WT_EXECUTEONLYONCE,
            )
        };
        if registered == 0 {
            // SAFETY: nothing queued a callback, so nothing else holds the
            // context.
            drop(unsafe { Box::from_raw(context) });
            return None;
        }
        Some(Self {
            wait,
            context,
            process,
        })
    }
}

impl Drop for ExitWait {
    fn drop(&mut self) {
        // SAFETY: `wait` is the handle `RegisterWaitForSingleObject` returned
        // and is unregistered exactly once. `INVALID_HANDLE_VALUE` makes the
        // call wait for a callback in flight, so the context can be released
        // after it, and the handle after that.
        unsafe {
            UnregisterWaitEx(self.wait, INVALID_HANDLE_VALUE);
            drop(Box::from_raw(self.context));
        }
    }
}
