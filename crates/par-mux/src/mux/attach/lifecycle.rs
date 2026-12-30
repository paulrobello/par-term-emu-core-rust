//! How an attach ends when something outside it ends it: a termination
//! signal or a panic. Both leave through the terminal guards' drops, so the
//! host is never left in raw mode or with a report mode on.

use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::Mutex;

/// SIGWINCH arrived since the flag was last taken.
static RESIZED: AtomicBool = AtomicBool::new(false);

/// Whether the host was resized since the last call. A size undone within one
/// poll leaves no other trace, though the terminal has cut its screen. Take it
/// right before reading the size, so that one resize repaints once.
pub(crate) fn take_resize() -> bool {
    RESIZED.swap(false, Ordering::SeqCst)
}

/// What the SIGWINCH handler does, for a test that stands in for it.
#[cfg(test)]
pub(crate) fn raise_resize() {
    RESIZED.store(true, Ordering::SeqCst);
}

/// Held by the tests that raise the process-wide flag.
#[cfg(test)]
pub(crate) static RESIZE_TESTS: Mutex<()> = Mutex::new(());

/// The termination signal that arrived, 0 while none has.
static SIGNAL: AtomicI32 = AtomicI32::new(0);

/// SIGTSTP arrived and the client has not stopped yet.
static STOP: AtomicBool = AtomicBool::new(false);

/// The stop being handled was asked for by SIGTSTP. A SIGTTIN or SIGTTOU
/// alone can be the first sign of a continue into the background.
static ASKED: AtomicBool = AtomicBool::new(false);

/// The client was continued while the terminal was its own, with no stop
/// caught before: SIGSTOP cannot be, and the shell restores its modes over
/// ours.
static CONTINUED: AtomicBool = AtomicBool::new(false);

/// A SIGCONT arrived after the last SIGTSTP. [`CONTINUED`] leaves out one the
/// hold answers, which is all a shell's `fg` sends a client a wrapper has
/// already stopped out of the foreground.
static CONTINUED_SINCE_ASKED: AtomicBool = AtomicBool::new(false);

/// The terminal has been given back for a stop: nothing may write to it.
static SUSPENDED: AtomicBool = AtomicBool::new(false);

/// Counts the terminal being taken again, so that a read can tell it
/// failed because the client was stopped.
static RESUMES: AtomicU32 = AtomicU32::new(0);

/// From a stop request until the terminal is ours again, neither using it nor
/// setting its modes may stop the process: a wrapper in the same group stops
/// at once and gives the shell the terminal while the client is still
/// handing it back. A read then fails instead, and a pending TERM or HUP
/// still gets acted on.
static HOLDING: AtomicBool = AtomicBool::new(false);

/// The terminal is in raw mode for this client. Only then are SIGTTIN and
/// SIGTTOU caught: a client started in the background must be stopped by
/// them before it sets the terminal up.
static OWNED: AtomicBool = AtomicBool::new(false);

/// The parent had SIGTTIN, SIGTTOU set to be ignored.
#[cfg(unix)]
static IGNORED: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];

/// Whether a stop is being handled.
pub(crate) fn stopping() -> bool {
    HOLDING.load(Ordering::SeqCst)
}

/// The handler for SIGTSTP, and for SIGTTIN and SIGTTOU while the terminal
/// is ours. Their default action would stop the process with the terminal
/// still raw, and a background read or mode change can raise them ahead of
/// the SIGTSTP.
#[cfg(unix)]
extern "C" fn record_stop(signal: std::ffi::c_int) {
    if signal == libc::SIGTSTP {
        ASKED.store(true, Ordering::SeqCst);
        CONTINUED_SINCE_ASKED.store(false, Ordering::SeqCst);
    }
    HOLDING.store(true, Ordering::SeqCst);
    set_background_stops();
    STOP.store(true, Ordering::Relaxed);
}

/// Set SIGTTIN and SIGTTOU to what the flags call for. Async-signal-safe:
/// atomics and `sigaction` only. [`record_stop`] calls it every time: a
/// handler that runs between another caller's load and its `sigaction` is
/// overwritten, and the next signal has to ignore them again.
#[cfg(unix)]
fn set_background_stops() {
    use nix::sys::signal::{sigaction, SaFlags, SigAction, SigHandler, SigSet, Signal};

    for (ignored, signal) in IGNORED.iter().zip([Signal::SIGTTIN, Signal::SIGTTOU]) {
        let handler = if ignored.load(Ordering::SeqCst) || HOLDING.load(Ordering::SeqCst) {
            SigHandler::SigIgn
        } else if OWNED.load(Ordering::SeqCst) {
            SigHandler::Handler(record_stop)
        } else {
            SigHandler::SigDfl
        };
        let action = SigAction::new(handler, SaFlags::SA_RESTART, SigSet::empty());
        // SAFETY: the one handler is async-signal-safe.
        let _ = unsafe { sigaction(signal, &action) };
    }
}

#[cfg(not(unix))]
fn set_background_stops() {}

/// Raw mode is up: from here a stop has a terminal to give back.
pub(crate) fn own_terminal() {
    OWNED.store(true, Ordering::SeqCst);
    set_background_stops();
}

/// Raw mode is over.
pub(crate) fn disown_terminal() {
    OWNED.store(false, Ordering::SeqCst);
    set_background_stops();
}

fn release_background_stops() {
    ASKED.store(false, Ordering::SeqCst);
    if HOLDING.swap(false, Ordering::SeqCst) {
        set_background_stops();
    }
}

/// Whether the kernel would let a background client change the modes without
/// stopping it.
#[cfg(not(unix))]
fn background_stop_waived() -> bool {
    false
}

/// Whether the kernel would let a background client change the modes without
/// stopping it.
#[cfg(unix)]
fn background_stop_waived() -> bool {
    use nix::sys::signal::{SigSet, Signal};
    IGNORED[1].load(Ordering::SeqCst)
        || SigSet::thread_get_mask().is_ok_and(|mask| mask.contains(Signal::SIGTTOU))
}

/// Enter raw mode, stopping with the job until it has the terminal. A client
/// told to end gets `Interrupted` and must leave the terminal alone, as must
/// one in the background with no shell left to bring it forward.
///
/// The call is never left to stop the client by itself: Linux restarts it
/// after the continue, so it would stop again with a TERM already taken.
#[cfg(unix)]
pub(crate) fn enable_raw_mode() -> std::io::Result<()> {
    use nix::sys::signal::{sigaction, SaFlags, SigAction, SigHandler, SigSet, Signal};

    extern "C" fn interrupt(_: std::ffi::c_int) {}

    let waived = background_stop_waived();
    loop {
        if pending_signal().is_some() {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        if !waived && !in_foreground() {
            // Asked each time round: the shell can go while the job is
            // stopped, and the kernel then discards the signal below.
            if orphaned_group() {
                abandon_terminal();
                return Err(std::io::ErrorKind::Other.into());
            }
            // A SIGTSTP taken before now left SIGTTOU ignored.
            release_background_stops();
            // The whole group, as the kernel does: the shell waits for all of
            // the job to stop.
            // SAFETY: signals this process group.
            unsafe { libc::kill(0, libc::SIGTTOU) };
            await_taken_signal();
            STOP.store(false, Ordering::Relaxed);
            continue;
        }
        if !waived {
            // For a job moved to the background since the check: without
            // SA_RESTART the call fails and the check is made again.
            let action = SigAction::new(
                SigHandler::Handler(interrupt),
                SaFlags::empty(),
                SigSet::empty(),
            );
            // SAFETY: the handler does nothing.
            let _ = unsafe { sigaction(Signal::SIGTTOU, &action) };
        }
        let done = crossterm::terminal::enable_raw_mode();
        if !waived {
            set_background_stops();
        }
        match done {
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            done => return done,
        }
    }
}

#[cfg(not(unix))]
pub(crate) fn enable_raw_mode() -> std::io::Result<()> {
    if pending_signal().is_some() {
        return Err(std::io::ErrorKind::Interrupted.into());
    }
    crossterm::terminal::enable_raw_mode()
}

/// The terminal stays the shell's: nothing more is written to it.
pub(crate) fn abandon_terminal() {
    SUSPENDED.store(true, Ordering::SeqCst);
}

pub(crate) fn resumes() -> u32 {
    RESUMES.load(Ordering::SeqCst)
}

/// Whether to call [`stop`] now: a stop was requested, or the client was
/// continued and has to set the terminal up again. Asking takes the request.
pub(crate) fn take_stop() -> bool {
    STOP.swap(false, Ordering::Relaxed) | CONTINUED.load(Ordering::SeqCst)
}

/// Whether the terminal is not ours to write to: the guards have given it
/// back, or the client is in the background with raw mode still its own. The
/// terminal is asked, because another thread can reach a write before the
/// SIGCONT handler has run. Two exceptions, neither after a continue: a caught
/// SIGTSTP still hands the terminal back after a wrapper has given it to the
/// shell, and a client the kernel lets set modes from the background was
/// started that way on purpose.
pub(crate) fn suspended() -> bool {
    SUSPENDED.load(Ordering::SeqCst)
        || (OWNED.load(Ordering::SeqCst)
            && (CONTINUED.load(Ordering::SeqCst)
                || !(ASKED.load(Ordering::SeqCst) || background_stop_waived()))
            && !in_foreground())
}

/// What a stop leaves the client to do.
pub(crate) enum Stopped {
    /// Set the terminal up again and repaint.
    SetUp,
    /// Carry on: the request has no effect.
    CarryOn,
    /// Leave, writing nothing: the terminal is no longer ours.
    End,
}

/// Whether `stop` must give nothing back and write nothing until the client
/// has the terminal, then set it up again. Asking takes the continue.
fn take_continue() -> bool {
    let continued = CONTINUED.swap(false, Ordering::SeqCst);
    answers_a_continue(
        continued,
        ASKED.load(Ordering::SeqCst),
        in_foreground(),
        background_stop_waived(),
    )
}

/// Only SIGTSTP asks for a stop. A SIGTTIN or SIGTTOU that comes with a
/// continue does not: macOS delivers the one a read raised while the client
/// was stopped after the continue. One taken out of the foreground with no
/// SIGTSTP can also run ahead of the SIGCONT handler on another thread. Not
/// for a client that may set modes from the background: it can have set them
/// there, with no continue at all.
fn answers_a_continue(continued: bool, asked: bool, foreground: bool, waived: bool) -> bool {
    if continued {
        !(asked && foreground)
    } else {
        !asked && !foreground && !waived
    }
}

/// Give the terminal back with `leave`, stop, and return once the client is
/// continued in the foreground or told to end. A client with no job-control
/// shell above it keeps running, as the kernel would have it.
///
/// After a continue with no stop before it there is nothing to stop for: in
/// the foreground `leave` runs at once, and in the background only once the
/// client has the terminal again.
pub(crate) fn stop(leave: impl FnOnce()) -> Stopped {
    use std::io::IsTerminal as _;
    let mut continued = take_continue();
    if !continued && orphaned_group() {
        // The kernel's own answer may differ, and in the background a caught
        // signal would then be raised again and again.
        if !in_foreground() {
            disown_terminal();
        }
        release_background_stops();
        return Stopped::CarryOn;
    }
    // Without a terminal on stdin nothing was set up, and entering raw mode
    // would reach for the controlling terminal instead.
    let terminal = std::io::stdin().is_terminal();
    // A request can get here with no hold: one that arrived while the last
    // stop was being released.
    HOLDING.store(true, Ordering::SeqCst);
    set_background_stops();
    let mut leave = Some(leave);
    let mut give_back = || {
        if let Some(leave) = leave.take() {
            leave();
            // Raw mode is over: the hold's release must not catch these again.
            disown_terminal();
        }
    };
    if terminal {
        if !continued {
            give_back();
            // The SIGCONT handler can run on another thread, after the
            // signal that came with it has brought us here.
            continued = !ASKED.load(Ordering::SeqCst) && CONTINUED.swap(false, Ordering::SeqCst);
        }
        SUSPENDED.store(true, Ordering::SeqCst);
    }
    let mut stopped = false;
    // `bg` continues a job without the terminal: wait for `fg`.
    while !(continued && in_foreground()) {
        // One that landed while the terminal was given back ends the client
        // now, not after a continue.
        if pending_signal().is_some() {
            return Stopped::End;
        }
        // No shell is left to bring it to the foreground.
        if continued && orphaned_group() {
            return Stopped::End;
        }
        // The continue for this request can come while the terminal is still
        // being given back, and nothing would continue a stop made after it.
        let overtaken = !stopped
            && ASKED.load(Ordering::SeqCst)
            && CONTINUED_SINCE_ASKED.swap(false, Ordering::SeqCst);
        if overtaken && in_foreground() {
            STOP.store(false, Ordering::Relaxed);
            break;
        }
        stop_now(stopped || continued || overtaken);
        stopped = true;
        #[cfg(unix)]
        await_taken_signal();
        // One Ctrl-Z can bring two of these signals: this stop answers both.
        STOP.store(false, Ordering::Relaxed);
        if pending_signal().is_some() {
            return Stopped::End;
        }
        if !terminal || in_foreground() {
            break;
        }
        if orphaned_group() {
            return Stopped::End;
        }
    }
    // A continue answered without stopping answers the SIGTTIN or SIGTTOU
    // that came with it too, however late it was handled.
    // ASKED is read after the clear, so that no SIGTSTP is lost.
    if continued && !stopped {
        STOP.store(false, Ordering::Relaxed);
        if ASKED.load(Ordering::SeqCst) {
            STOP.store(true, Ordering::Relaxed);
        }
    }
    if !terminal {
        release_background_stops();
        return Stopped::CarryOn;
    }
    // The terminal is ours again: a client continued with no stop gives back
    // only now, and what `leave` writes through the guarded sinks must go out.
    // A SIGCONT handled ahead of the hold is answered too.
    if continued {
        CONTINUED.store(false, Ordering::SeqCst);
    }
    SUSPENDED.store(false, Ordering::SeqCst);
    give_back();
    RESUMES.fetch_add(1, Ordering::SeqCst);
    release_background_stops();
    Stopped::SetUp
}

/// SIGSTOP, not SIGTSTP: the request was caught, and the group was just
/// found able to be continued. A client continued without the terminal stops
/// the whole group, so that a wrapper stops with it and the shell's `fg`
/// continues both.
#[cfg(unix)]
fn stop_now(whole_group: bool) {
    if whole_group {
        // SAFETY: signals this process group.
        unsafe { libc::kill(0, libc::SIGSTOP) };
    } else {
        let _ = nix::sys::signal::raise(nix::sys::signal::Signal::SIGSTOP);
    }
}

#[cfg(not(unix))]
fn stop_now(_whole_group: bool) {}

/// Whether no shell could continue this process group once stopped: none of
/// its members' parents is in another group of the session. The walk goes up
/// this process's own ancestors, past a wrapper in the same group.
#[cfg(unix)]
fn orphaned_group() -> bool {
    // SAFETY: these only read process ids.
    let (group, session, mut pid) = unsafe { (libc::getpgrp(), libc::getsid(0), libc::getppid()) };
    // With no process table to walk, keep running.
    let Ok(mut system) = sysinfo::System::new() else {
        return true;
    };
    loop {
        // SAFETY: as above; a process that is gone answers -1.
        if pid <= 0 || unsafe { libc::getsid(pid) } != session {
            return true;
        }
        // SAFETY: as above.
        if unsafe { libc::getpgid(pid) } != group {
            return false;
        }
        let id = sysinfo::Pid::from_u32(pid as u32);
        system.refresh_processes_specifics(
            sysinfo::ProcessesToUpdate::Some(&[id]),
            true,
            sysinfo::ProcessRefreshKind::nothing(),
        );
        pid = system
            .process(id)
            .and_then(|process| process.parent())
            .map_or(0, |parent| parent.as_u32() as libc::pid_t);
    }
}

#[cfg(not(unix))]
fn orphaned_group() -> bool {
    false
}

#[cfg(unix)]
fn in_foreground() -> bool {
    // SAFETY: both only read process and terminal ids.
    let (terminal, own) = unsafe { (libc::tcgetpgrp(libc::STDIN_FILENO), libc::getpgrp()) };
    terminal < 0 || terminal == own
}

#[cfg(not(unix))]
fn in_foreground() -> bool {
    true
}

/// The terminal on `fd` opened again, for a read after `poll` that cannot
/// block: another reader can take the input in between, the shell while the
/// client is stopped. The mode is this open's own, never the shared one's.
#[cfg(unix)]
pub(crate) fn reopen_nonblocking(fd: std::os::fd::BorrowedFd) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(nix::unistd::ttyname(fd)?)
}

/// The pending termination signal. The pumps and the picker poll this and
/// leave through their normal teardown.
pub(crate) fn pending_signal() -> Option<i32> {
    match SIGNAL.load(Ordering::Relaxed) {
        0 => None,
        signal => Some(signal),
    }
}

/// Call after a continue, before asking [`pending_signal`]. Another thread
/// may have taken the TERM sent with it and not yet run the handler, and a
/// stop now would freeze that thread too. The handlers are one-shot, so a
/// taken signal already reads as the default.
#[cfg(unix)]
fn await_taken_signal() {
    let taken = TERMINATIONS.iter().any(|&signal| {
        // SAFETY: an all-zero sigaction is valid, and this only reads into it.
        let mut current: libc::sigaction = unsafe { std::mem::zeroed() };
        // SAFETY: a null new action changes nothing.
        let read = unsafe { libc::sigaction(signal, std::ptr::null(), &mut current) };
        read == 0 && current.sa_sigaction == libc::SIG_DFL
    });
    // Bounded for a caller that never installed the handlers.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    while taken && pending_signal().is_none() && std::time::Instant::now() < deadline {
        std::thread::yield_now();
    }
}

#[cfg(unix)]
const TERMINATIONS: [libc::c_int; 4] = [libc::SIGTERM, libc::SIGHUP, libc::SIGINT, libc::SIGQUIT];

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

    extern "C" fn record_resize(_: std::ffi::c_int) {
        RESIZED.store(true, Ordering::SeqCst);
    }

    extern "C" fn record_continue(_: std::ffi::c_int) {
        CONTINUED_SINCE_ASKED.store(true, Ordering::SeqCst);
        // A background read can raise SIGTTIN on another thread before this
        // runs: that hold alone does not answer the continue.
        let answered = HOLDING.load(Ordering::SeqCst)
            && (ASKED.load(Ordering::SeqCst) || SUSPENDED.load(Ordering::SeqCst));
        if OWNED.load(Ordering::SeqCst) && !answered {
            CONTINUED.store(true, Ordering::SeqCst);
        }
    }

    let continued = SigAction::new(
        SigHandler::Handler(record_continue),
        SaFlags::SA_RESTART,
        SigSet::empty(),
    );
    // SAFETY: the handler only uses atomics.
    let _ = unsafe { sigaction(Signal::SIGCONT, &continued) };

    // Not one-shot: every resize counts.
    let resize = SigAction::new(
        SigHandler::Handler(record_resize),
        SaFlags::SA_RESTART,
        SigSet::empty(),
    );
    // SAFETY: the handler only stores to an atomic.
    let _ = unsafe { sigaction(Signal::SIGWINCH, &resize) };

    for (ignored, signal) in IGNORED.iter().zip([libc::SIGTTIN, libc::SIGTTOU]) {
        // SAFETY: an all-zero sigaction is valid, and this only reads into it.
        let mut current: libc::sigaction = unsafe { std::mem::zeroed() };
        // SAFETY: a null new action changes nothing.
        if unsafe { libc::sigaction(signal, std::ptr::null(), &mut current) } == 0 {
            ignored.store(current.sa_sigaction == libc::SIG_IGN, Ordering::SeqCst);
        }
    }

    let stop = SigAction::new(
        SigHandler::Handler(record_stop),
        SaFlags::SA_RESTART,
        SigSet::empty(),
    );
    // SAFETY: the handler uses atomics and `sigaction` only.
    if let Ok(previous) = unsafe { sigaction(Signal::SIGTSTP, &stop) } {
        if matches!(previous.handler(), SigHandler::SigIgn) {
            // SAFETY: restores the disposition read just above.
            let _ = unsafe { sigaction(Signal::SIGTSTP, &previous) };
        }
    }

    let action = SigAction::new(
        SigHandler::Handler(record),
        SaFlags::SA_RESETHAND | SaFlags::SA_RESTART,
        SigSet::empty(),
    );
    for signal in TERMINATIONS
        .into_iter()
        .filter_map(|signal| Signal::try_from(signal).ok())
    {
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
    #[cfg(unix)]
    const SIGNALS_CHILD: &str = "PAR_MUX_CONTINUE_CHILD";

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

    /// A background read can raise SIGTTIN around the continue that brought
    /// the client to the foreground, in either order: only a SIGTSTP asks
    /// for a new stop. The signals are the process's own, so a child runs
    /// this, its stdin no terminal, which reads as the foreground.
    #[cfg(unix)]
    #[test]
    fn only_a_sigtstp_cancels_a_continue() {
        use nix::sys::signal::{raise, signal, SigHandler, Signal};
        if std::env::var_os(SIGNALS_CHILD).is_some() {
            for one in [Signal::SIGTSTP, Signal::SIGTTIN, Signal::SIGTTOU] {
                // SAFETY: the default action is no handler of ours.
                unsafe { signal(one, SigHandler::SigDfl) }.expect("default");
            }
            install_signal_handlers();
            use Signal::{SIGCONT, SIGTSTP, SIGTTIN, SIGTTOU};
            let cases: [(&[Signal], bool); 7] = [
                (&[SIGCONT], true),
                (&[SIGCONT, SIGTTIN], true),
                (&[SIGTTIN, SIGCONT], true),
                (&[SIGCONT, SIGTTOU], true),
                (&[SIGCONT, SIGTSTP], false),
                (&[SIGCONT, SIGTTIN, SIGTSTP], false),
                (&[SIGTTIN], false),
            ];
            for (signals, continued) in cases {
                own_terminal();
                for &one in signals {
                    raise(one).expect("raise");
                }
                assert!(take_stop(), "{signals:?}");
                assert_eq!(take_continue(), continued, "{signals:?}");
                release_background_stops();
                disown_terminal();
            }
            // One handled between the pump taking the continue and stop()
            // must not stop the client on the next turn.
            own_terminal();
            raise(SIGCONT).expect("raise");
            assert!(take_stop());
            raise(SIGTTIN).expect("raise");
            stop(|| {});
            assert!(!take_stop(), "the read's signal outlived the continue");
            disown_terminal();
            std::process::exit(0);
        }
        let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "mux::attach::lifecycle::tests::only_a_sigtstp_cancels_a_continue",
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(SIGNALS_CHILD, "1")
            .stdin(std::process::Stdio::null())
            .output()
            .expect("child test run");
        assert!(output.status.success(), "{output:?}");
    }

    /// The SIGCONT handler can run on another thread, after `stop` was
    /// entered for the SIGTTIN that came with it: out of the foreground,
    /// nothing may be given back before the continue is recorded either.
    #[test]
    fn only_a_sigtstp_gives_the_terminal_back_from_the_background() {
        // (continued, asked, foreground, waived) -> answered as a continue
        for (state, answered) in [
            ((true, false, true, false), true),
            ((true, false, false, false), true),
            ((true, true, false, false), true),
            ((true, true, true, false), false),
            ((false, false, false, false), true),
            ((false, false, false, true), false),
            ((false, false, true, false), false),
            ((false, true, false, false), false),
            ((false, true, true, false), false),
        ] {
            let (continued, asked, foreground, waived) = state;
            assert_eq!(
                answers_a_continue(continued, asked, foreground, waived),
                answered,
                "{state:?}"
            );
        }
    }

    /// The other order: SIGTTIN is handled and `stop` entered before the
    /// SIGCONT handler has run. One recorded while the terminal is being given
    /// back must keep the client from stopping. The child's stdin is a
    /// terminal it does not control, which reads as the foreground, and it
    /// leads a group of its own, so that it is not orphaned.
    #[cfg(unix)]
    #[test]
    // `waitpid` reaps the child: `Child::wait` cannot report a stop.
    #[allow(clippy::zombie_processes)]
    fn a_continue_recorded_while_giving_back_cancels_the_stop() {
        use nix::sys::signal::{raise, signal, SigHandler, Signal};
        use std::os::unix::process::CommandExt as _;
        if std::env::var_os(SIGNALS_CHILD).is_some() {
            // SAFETY: the default action is no handler of ours.
            unsafe { signal(Signal::SIGTTIN, SigHandler::SigDfl) }.expect("default");
            install_signal_handlers();
            own_terminal();
            raise(Signal::SIGTTIN).expect("raise");
            assert!(take_stop());
            let done = stop(|| raise(Signal::SIGCONT).expect("raise"));
            assert!(matches!(done, Stopped::SetUp));
            assert!(!take_stop(), "a continue was left over");
            std::process::exit(0);
        }
        let pty = nix::pty::openpty(None, None).expect("openpty");
        let child = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "mux::attach::lifecycle::tests::a_continue_recorded_while_giving_back_cancels_the_stop",
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(SIGNALS_CHILD, "1")
            .stdin(std::process::Stdio::from(pty.slave))
            .process_group(0)
            .spawn()
            .expect("child test run");
        let pid = child.id() as libc::pid_t;
        let mut status = 0;
        // SAFETY: waits for the child just spawned, or for it to stop.
        assert_eq!(
            unsafe { libc::waitpid(pid, &mut status, libc::WUNTRACED) },
            pid
        );
        if libc::WIFSTOPPED(status) {
            // SAFETY: ends and reaps that child.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
                libc::waitpid(pid, &mut status, 0);
            }
            panic!("the client stopped itself after the continue");
        }
        assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0);
    }

    /// A continue that comes while the terminal is being given back for a
    /// SIGTSTP answers it: stopping after it would leave the client stopped.
    #[cfg(unix)]
    #[test]
    // `waitpid` reaps the child: `Child::wait` cannot report a stop.
    #[allow(clippy::zombie_processes)]
    fn a_continue_while_giving_back_cancels_an_asked_stop() {
        use nix::sys::signal::{raise, Signal};
        use std::os::unix::process::CommandExt as _;
        if std::env::var_os(SIGNALS_CHILD).is_some() {
            install_signal_handlers();
            own_terminal();
            raise(Signal::SIGTSTP).expect("raise");
            assert!(take_stop());
            let done = stop(|| raise(Signal::SIGCONT).expect("raise"));
            assert!(matches!(done, Stopped::SetUp));
            assert!(!take_stop(), "a stop was left over");
            std::process::exit(0);
        }
        let pty = nix::pty::openpty(None, None).expect("openpty");
        let child = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "mux::attach::lifecycle::tests::a_continue_while_giving_back_cancels_an_asked_stop",
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(SIGNALS_CHILD, "1")
            .stdin(std::process::Stdio::from(pty.slave))
            .process_group(0)
            .spawn()
            .expect("child test run");
        let pid = child.id() as libc::pid_t;
        let mut status = 0;
        // SAFETY: waits for the child just spawned, or for it to stop.
        assert_eq!(
            unsafe { libc::waitpid(pid, &mut status, libc::WUNTRACED) },
            pid
        );
        if libc::WIFSTOPPED(status) {
            // SAFETY: ends and reaps that child.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
                libc::waitpid(pid, &mut status, 0);
            }
            panic!("the client stopped itself after the continue");
        }
        assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_read_after_another_reader_took_the_input_returns() {
        use std::io::{Read as _, Write as _};
        use std::os::fd::AsFd as _;
        let pty = nix::pty::openpty(None, None).expect("openpty");
        let mut own = reopen_nonblocking(pty.slave.as_fd()).expect("reopen");
        let mut shell = std::fs::File::from(pty.slave);
        let mut master = std::fs::File::from(pty.master);
        master.write_all(b"fg\n").expect("type");
        let mut buf = [0u8; 16];
        // The other reader takes the line that a `poll` would have reported.
        assert_eq!(shell.read(&mut buf).expect("read"), 3);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(own.read(&mut buf).map_err(|err| err.kind())));
        let read = rx
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("the read blocked");
        assert_eq!(read, Err(std::io::ErrorKind::WouldBlock));
        // SAFETY: reads the flags of a descriptor this test owns.
        let flags = unsafe { libc::fcntl(std::os::fd::AsRawFd::as_raw_fd(&shell), libc::F_GETFL) };
        assert_eq!(flags & libc::O_NONBLOCK, 0, "the shared terminal");
    }
}
