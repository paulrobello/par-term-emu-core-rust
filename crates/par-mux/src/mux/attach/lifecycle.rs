//! How an attach ends when something outside it ends it: a termination
//! signal or a panic. Both leave through the terminal guards' drops, so the
//! host is never left in raw mode or with a report mode on.

use std::process::ExitCode;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Mutex;

/// The termination signal that arrived, 0 while none has.
static SIGNAL: AtomicI32 = AtomicI32::new(0);

/// The pending termination signal. The pumps and the picker poll this and
/// leave through their normal teardown.
pub(crate) fn pending_signal() -> Option<i32> {
    match SIGNAL.load(Ordering::Relaxed) {
        0 => None,
        signal => Some(signal),
    }
}

/// Route TERM, HUP, INT and QUIT into [`pending_signal`]. Each handler is
/// one-shot: a second signal takes the default action, so a client blocked
/// writing to a stalled terminal can still be killed. A signal the parent
/// set to be ignored (`nohup`) stays ignored.
#[cfg(unix)]
fn install_signal_handlers() {
    use nix::sys::signal::{sigaction, SaFlags, SigAction, SigHandler, SigSet, Signal};

    extern "C" fn record(signal: std::ffi::c_int) {
        SIGNAL.store(signal, Ordering::Relaxed);
    }

    let action = SigAction::new(
        SigHandler::Handler(record),
        SaFlags::SA_RESETHAND | SaFlags::SA_RESTART,
        SigSet::empty(),
    );
    for signal in [
        Signal::SIGTERM,
        Signal::SIGHUP,
        Signal::SIGINT,
        Signal::SIGQUIT,
    ] {
        // SAFETY: the handler only stores to an atomic, which is
        // async-signal-safe.
        let Ok(previous) = (unsafe { sigaction(signal, &action) }) else {
            continue;
        };
        if matches!(previous.handler(), SigHandler::SigIgn) {
            // SAFETY: restores the disposition read just above.
            let _ = unsafe { sigaction(signal, &previous) };
        }
    }
}

#[cfg(not(unix))]
fn install_signal_handlers() {}

/// Run one attach: signals end it with `128 + N`, and a panic on this
/// thread is reported only after `run` has unwound, so the restore
/// sequences cannot erase the message.
pub(crate) fn supervise(run: impl FnOnce() -> ExitCode) -> ExitCode {
    install_signal_handlers();
    let code = report_panic_after_unwind(run);
    match pending_signal() {
        Some(signal) => ExitCode::from(128u8.saturating_add(signal as u8)),
        None => code,
    }
}

/// [`supervise`]'s panic half: exit 101 as an unhandled panic does, the
/// message printed once `run`'s guards have dropped. Other threads keep
/// the previous hook.
fn report_panic_after_unwind(run: impl FnOnce() -> ExitCode) -> ExitCode {
    static REPORT: Mutex<Option<String>> = Mutex::new(None);
    let attach_thread = std::thread::current().id();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().id() != attach_thread {
            return previous(info);
        }
        let backtrace = std::backtrace::Backtrace::capture();
        let mut text = format!("par-mux: attach crashed: {info}");
        if backtrace.status() == std::backtrace::BacktraceStatus::Captured {
            text.push_str(&format!("\n{backtrace}"));
        }
        if let Ok(mut report) = REPORT.lock() {
            report.get_or_insert(text);
        }
    }));
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
        Ok(code) => code,
        Err(_) => {
            if let Some(text) = REPORT.lock().ok().and_then(|mut r| r.take()) {
                eprintln!("{text}");
            }
            ExitCode::from(101)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHILD: &str = "PAR_MUX_PANIC_REPORT_CHILD";

    /// Runs in a child test process: the panic hook is process-wide, so it
    /// never goes into the shared test binary.
    #[test]
    fn a_panic_is_reported_after_the_guards_drop() {
        if std::env::var_os(CHILD).is_some() {
            struct Restore;
            impl Drop for Restore {
                fn drop(&mut self) {
                    eprintln!("terminal restored");
                }
            }
            let _ = report_panic_after_unwind(|| {
                let _restore = Restore;
                panic!("boom goes the client");
            });
            std::process::exit(0);
        }
        let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "mux::attach::lifecycle::tests::a_panic_is_reported_after_the_guards_drop",
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .output()
            .expect("child test run");
        let stderr = String::from_utf8_lossy(&output.stderr);
        let restored = stderr.find("terminal restored").expect("guard dropped");
        let reported = stderr.find("boom goes the client").expect("message");
        assert!(restored < reported, "{stderr}");
        assert_eq!(stderr.matches("boom goes the client").count(), 1);
    }
}
