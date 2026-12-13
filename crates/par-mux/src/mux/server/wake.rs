//! What lets the accept loop block instead of polling (IMP-004).
//!
//! The loop used to sleep 10 ms between looks at its listener, so an idle
//! daemon's main thread woke 100 times a second. It now parks in `poll(2)`
//! on two descriptors: the listener, and a [`WakePipe`] that anything can
//! poke from outside. [`ShutdownSignal`] is what the rest of the daemon
//! holds: the flag every loop checks, and the wake that reaches each one
//! where it is parked.
//!
//! Each connection's reader parks the same way, on its socket and a
//! [`WakePipe`] of its own that an evictor pokes: a connected client that
//! sends nothing used to wake twice every 200 ms to look at the eviction
//! flag. A pane endpoint's accept thread parks on its listener and a pipe
//! of its own as well, which the endpoint's drop pokes.
//!
//! Unix only for the pipe. A Windows named-pipe listener has no descriptor
//! to poll: there the accept loop waits on the channels its accept thread
//! and the pane endpoints feed (`server::accept`), and a shutdown request
//! reaches it through a small channel ([`ShutdownSignal`]) instead of the
//! pipe. Connection readers keep their timeouts, and pane-endpoint accept
//! threads keep their timed poll.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
#[cfg(unix)]
use std::time::Duration;

/// What a wake writes to the pipe: any byte would do.
#[cfg(unix)]
const WAKE_BYTE: u8 = b'x';

/// A non-blocking pipe. One byte in it means "wake"; any number of wakes
/// add up to that one byte, and the woken loop drains it.
#[cfg(unix)]
#[derive(Debug)]
pub(crate) struct WakePipe {
    read: std::os::fd::OwnedFd,
    write: std::os::fd::OwnedFd,
}

#[cfg(unix)]
impl WakePipe {
    pub(crate) fn new() -> std::io::Result<Self> {
        use std::os::fd::{FromRawFd, OwnedFd, RawFd};

        fn set(fd: RawFd, command: libc::c_int, argument: libc::c_int) -> std::io::Result<()> {
            // SAFETY: `fd` is an open descriptor owned by the caller, and
            // `fcntl` with F_SETFL or F_SETFD only reads `argument`.
            if unsafe { libc::fcntl(fd, command, argument) } == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        }

        let mut fds = [0; 2];
        // SAFETY: `fds` is a valid out-pointer for two descriptor ints.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: pipe(2) returned two new descriptors nobody else owns.
        let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        set(fds[0], libc::F_SETFL, libc::O_NONBLOCK)?;
        set(fds[0], libc::F_SETFD, libc::FD_CLOEXEC)?;
        set(fds[1], libc::F_SETFL, libc::O_NONBLOCK)?;
        set(fds[1], libc::F_SETFD, libc::FD_CLOEXEC)?;
        Ok(Self { read, write })
    }

    /// Poke the read end once. A full pipe already holds a pending wake, so
    /// nothing is waited for and no error is reported.
    pub(crate) fn wake(&self) {
        use std::os::fd::AsRawFd as _;

        let byte = WAKE_BYTE;
        loop {
            // SAFETY: the descriptor is open for as long as `self` lives, and
            // the write reads the one byte of `byte`.
            let written =
                unsafe { libc::write(self.write.as_raw_fd(), std::ptr::addr_of!(byte).cast(), 1) };
            if written >= 0 {
                return;
            }
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                return;
            }
        }
    }

    /// The write end's descriptor, for a signal handler: one `write(2)` of
    /// one byte to it is async-signal-safe, where [`Self::wake`] retries on
    /// `EINTR` and reads `errno`, which a handler must not rely on.
    pub(super) fn write_fd(&self) -> std::os::fd::RawFd {
        use std::os::fd::AsRawFd as _;
        self.write.as_raw_fd()
    }

    /// The read end's descriptor, to poll for input.
    pub(crate) fn read_raw_fd(&self) -> std::os::fd::RawFd {
        use std::os::fd::AsRawFd as _;
        self.read.as_raw_fd()
    }

    /// Empty the pipe: the byte in it has done its work.
    pub(super) fn drain(&self) {
        use std::os::fd::AsRawFd as _;

        let mut buffer = [0u8; 64];
        loop {
            // SAFETY: the descriptor is open for as long as `self` lives,
            // and the write stays inside `buffer`.
            let read = unsafe {
                libc::read(
                    self.read.as_raw_fd(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                )
            };
            // Empty (EAGAIN), interrupted, or closed: nothing more to do now.
            if read > 0 {
                continue;
            }
            return;
        }
    }
}

/// How a wait on a socket and a wake pipe ended.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Waited {
    /// The socket can be read.
    Readable,
    /// The wake pipe was poked: its reader drains it and looks again.
    Woken,
    /// Nothing happened for the whole `timeout`.
    TimedOut,
}

/// Block until the socket can be read or the wake pipe is poked, or
/// `timeout` passes. A signal ends the wait early, which counts as a
/// timeout; the caller simply calls again. When both are ready the socket
/// is reported and the wake stays pending for the next wait.
#[cfg(unix)]
pub(super) fn wait_readable(fds: [std::os::fd::RawFd; 2], timeout: Duration) -> Waited {
    let mut poll_fds = [
        libc::pollfd {
            fd: fds[0],
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: fds[1],
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let millis = timeout.as_millis().min(i32::MAX as u128) as libc::c_int;
    // SAFETY: `poll_fds` is valid for its two entries for the call, and
    // poll(2) writes only into it.
    let ready = unsafe {
        libc::poll(
            poll_fds.as_mut_ptr(),
            poll_fds.len() as libc::nfds_t,
            millis,
        )
    };
    if ready <= 0 {
        return Waited::TimedOut;
    }
    if poll_fds[0].revents != 0 {
        Waited::Readable
    } else {
        Waited::Woken
    }
}

/// A server's shutdown request, and the wake that reaches every loop parked
/// on it.
///
/// [`request`](Self::request) raises the flag the loops check and wakes
/// them where each one waits: the accept loop, parked on its listener, and
/// the cadence, host-probe and git-badge workers, each parked on its next
/// deadline. A loop that only sees the flag, stored without a wake through
/// the plain flag of [`super::MuxServer::shutdown_handle`], still ends: that
/// server's accept loop keeps its short idle poll, and wakes the rest on its
/// way out.
///
/// A signal handler cannot call `request`: it takes locks. It calls
/// [`request_from_signal_handler`](Self::request_from_signal_handler)
/// instead, which stores the flag and writes one byte to the pipe.
#[derive(Clone)]
pub struct ShutdownSignal {
    flag: Arc<AtomicBool>,
    #[cfg(unix)]
    pipe: Arc<WakePipe>,
    /// Windows: a one-slot channel the accept loop waits on beside its
    /// connections. A wake already waiting is as good as a new one, so a
    /// second request needs nothing done.
    #[cfg(windows)]
    wake: Arc<(
        crossbeam_channel::Sender<()>,
        crossbeam_channel::Receiver<()>,
    )>,
}

impl ShutdownSignal {
    pub(crate) fn new() -> std::io::Result<Self> {
        #[cfg(unix)]
        let pipe = Arc::new(WakePipe::new()?);
        Ok(Self {
            flag: Arc::new(AtomicBool::new(false)),
            #[cfg(unix)]
            pipe,
            #[cfg(windows)]
            wake: Arc::new(crossbeam_channel::bounded(1)),
        })
    }

    /// Ask every loop of this server to end.
    pub fn request(&self) {
        self.flag.store(true, Ordering::Relaxed);
        #[cfg(unix)]
        self.pipe.wake();
        #[cfg(windows)]
        let _ = self.wake.0.try_send(());
        crate::mux::background::wake();
    }

    /// [`Self::request`] for a signal handler: the same flag store and the
    /// same byte on the pipe, and nothing else. Async-signal-safe: it takes
    /// no lock and reports no error, where `request` retries an interrupted
    /// write and so reads `errno`. The background workers it does not wake
    /// are woken by the accept loop on its way out.
    pub fn request_from_signal_handler(&self) {
        self.flag.store(true, Ordering::Relaxed);
        #[cfg(unix)]
        {
            let byte = WAKE_BYTE;
            // SAFETY: `write` is async-signal-safe; it reads the one byte of
            // `byte` and writes it to the pipe's open write descriptor.
            unsafe {
                libc::write(self.pipe.write_fd(), std::ptr::addr_of!(byte).cast(), 1);
            }
        }
    }

    /// Wake every parked loop without asking anything of it. A test's
    /// seam: what makes a parked accept loop look at its listener again.
    #[cfg(all(test, unix))]
    pub(crate) fn poke(&self) {
        self.pipe.wake();
    }

    /// Whether a shutdown has been requested.
    pub fn requested(&self) -> bool {
        self.flag.load(Ordering::Relaxed)
    }

    /// Whether a shutdown has been requested (PM-013's fence reads it).
    pub(crate) fn is_raised(&self) -> bool {
        self.flag.load(Ordering::Relaxed)
    }

    pub(super) fn flag(&self) -> &Arc<AtomicBool> {
        &self.flag
    }

    #[cfg(unix)]
    pub(super) fn pipe(&self) -> &Arc<WakePipe> {
        &self.pipe
    }

    /// The receiving end of the Windows wake: what the accept loop waits on
    /// beside its connections.
    #[cfg(windows)]
    pub(super) fn wake_receiver(&self) -> &crossbeam_channel::Receiver<()> {
        &self.wake.1
    }

    /// The descriptor a signal handler writes one byte to after it stores
    /// the flag: what wakes an accept loop that is parked on its listener.
    #[cfg(unix)]
    pub fn wake_fd(&self) -> std::os::fd::RawFd {
        self.pipe.write_fd()
    }
}
