//! Piped subprocess reads that end when the child exits, not when the pipe
//! closes.
//!
//! On macOS a pipe made for one subprocess's output can be inherited by a
//! process another thread spawns at that instant: the pipe's close-on-exec
//! flag is set only after the pipe exists, so a fork in that window copies
//! the still-inheritable write end. A leaked write end keeps a read to end
//! of file waiting for an end of file that never comes. The daemon creates
//! piped subprocesses from background threads while other threads fork
//! panes and hooks, so every piped read in the daemon goes through this
//! module instead of `std::process::Command::output`.
//!
//! The one semantic difference from std: output written by an orphaned
//! grandchild after the child has exited, and after the readers were told to
//! stop, is not collected.

use std::io;
use std::process::{Child, Command, ExitStatus, Output, Stdio};

/// Run `command` with stdin null and stdout and stderr piped, and collect
/// its output. The result has the same shape and status as
/// [`std::process::Command::output`] for an ordinary command, but it is
/// returned when the child exits rather than when the pipes reach end of
/// file, so a process that inherited a pipe by accident cannot hold the call
/// open. Output an orphaned grandchild writes after the child has exited is
/// not collected. On Windows this is `Command::output`, because handle
/// inheritance is explicit there.
pub fn output(command: &mut Command) -> io::Result<Output> {
    #[cfg(unix)]
    {
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let (status, stdout, stderr) = collect(child)?;
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    }
    #[cfg(windows)]
    {
        command.stdin(Stdio::null()).output()
    }
}

/// Wait for `child` and return its status with everything it wrote to its
/// piped stdout and stderr. A stream that was not piped comes back empty.
/// The wait ends when the child exits, and the readers stop once nothing
/// more is immediately readable, so no thread is left blocked on a pipe a
/// stray process still holds open. Output an orphaned grandchild writes
/// after the child has exited is not collected. The child's stdin handle, if
/// any, is closed first, as `Child::wait_with_output` does.
pub fn collect(mut child: Child) -> io::Result<(ExitStatus, Vec<u8>, Vec<u8>)> {
    drop(child.stdin.take());
    match collect_while(&mut child, usize::MAX, |child| child.wait().map(Some)) {
        Ok((Some(status), stdout, stderr)) => Ok((status, stdout, stderr)),
        Ok((None, ..)) => Err(io::Error::other("child wait gave up")),
        Err(err) => {
            // A reader could not start, so the child was killed.
            let _ = child.wait();
            Err(err)
        }
    }
}

/// [`collect`] with the waiting policy and a stdout cap supplied by the
/// caller. `wait` blocks until the child exits and returns its status, or
/// returns `Ok(None)` after giving up (a deadline, a shutdown flag), in
/// which case it must have killed the child. At most `stdout_cap` bytes of
/// stdout are kept, and the read end is closed once the cap is reached so a
/// chatty child fails its next write instead of blocking on a full pipe.
/// stderr is kept whole. The caller still owns `child` afterwards and reaps
/// it when `wait` gave up.
pub fn collect_while<W>(
    child: &mut Child,
    stdout_cap: usize,
    wait: W,
) -> io::Result<(Option<ExitStatus>, Vec<u8>, Vec<u8>)>
where
    W: FnOnce(&mut Child) -> io::Result<Option<ExitStatus>>,
{
    imp::collect_while(child, stdout_cap, wait)
}

#[cfg(unix)]
mod imp {
    use std::fs::File;
    use std::io::{self, Read};
    use std::os::fd::{AsRawFd, OwnedFd, RawFd};
    use std::process::{Child, ExitStatus};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    /// How long a reader sleeps in `poll` before it re-checks the stop flag.
    const POLL_INTERVAL_MS: libc::c_int = 20;

    fn set_nonblocking(fd: RawFd) -> io::Result<()> {
        // SAFETY: `fd` is a descriptor the caller owns for the whole call.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            if flags < 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    fn wait_readable(fd: RawFd) {
        let mut entry = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `entry` is one valid pollfd and the count says so. An
        // interrupted or failed poll only makes the caller re-read.
        unsafe {
            libc::poll(&mut entry, 1, POLL_INTERVAL_MS);
        }
    }

    /// Read `pipe` until end of file, `cap` bytes, or `stop` being set and
    /// nothing left to read. `stop` is sampled before each read, so data
    /// written before it was set is always drained.
    fn drain(pipe: OwnedFd, cap: usize, stop: &AtomicBool) -> io::Result<Vec<u8>> {
        let fd = pipe.as_raw_fd();
        set_nonblocking(fd)?;
        let mut file = File::from(pipe);
        let mut out = Vec::new();
        let mut buf = [0u8; 16 * 1024];
        loop {
            let stopping = stop.load(Ordering::Acquire);
            match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let room = cap - out.len();
                    out.extend_from_slice(&buf[..n.min(room)]);
                    if out.len() >= cap {
                        break;
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    if stopping {
                        break;
                    }
                    wait_readable(fd);
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => return Err(err),
            }
        }
        Ok(out)
    }

    pub(super) fn collect_while<W>(
        child: &mut Child,
        stdout_cap: usize,
        wait: W,
    ) -> io::Result<(Option<ExitStatus>, Vec<u8>, Vec<u8>)>
    where
        W: FnOnce(&mut Child) -> io::Result<Option<ExitStatus>>,
    {
        let stdout = child.stdout.take().map(OwnedFd::from);
        let stderr = child.stderr.take().map(OwnedFd::from);
        let stop = AtomicBool::new(false);
        thread::scope(|scope| {
            let spawn = |name: &str, pipe: Option<OwnedFd>, cap: usize| {
                let stop = &stop;
                pipe.map(|pipe| {
                    thread::Builder::new()
                        .name(name.to_string())
                        .spawn_scoped(scope, move || drain(pipe, cap, stop))
                })
            };
            let out_reader = spawn("par-mux-pipe-stdout", stdout, stdout_cap);
            let err_reader = spawn("par-mux-pipe-stderr", stderr, usize::MAX);
            let spawn_failed = [&out_reader, &err_reader]
                .iter()
                .any(|reader| matches!(reader, Some(Err(_))));
            let waited = if spawn_failed {
                // The caller reaps; waiting here could block on a child
                // that never dies.
                let _ = child.kill();
                Ok(None)
            } else {
                wait(child)
            };
            stop.store(true, Ordering::Release);
            let join = |reader: Option<io::Result<thread::ScopedJoinHandle<'_, _>>>| match reader {
                None => Ok(Vec::new()),
                Some(Err(err)) => Err(err),
                Some(Ok(handle)) => handle
                    .join()
                    .unwrap_or_else(|_| Err(io::Error::other("pipe reader panicked"))),
            };
            let stdout = join(out_reader);
            let stderr = join(err_reader);
            Ok((waited?, stdout?, stderr?))
        })
    }
}

#[cfg(windows)]
mod imp {
    use std::io::{self, Read};
    use std::process::{Child, ExitStatus};
    use std::sync::mpsc::{channel, Receiver};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Duration;

    /// How long a finished child's output may take to arrive from a reader
    /// thread. A grandchild still holding the pipe open is not waited for.
    const GRACE: Duration = Duration::from_millis(250);

    type Shared = (Arc<Mutex<Vec<u8>>>, Receiver<()>);

    fn spawn_reader<R: Read + Send + 'static>(mut pipe: R, cap: usize) -> io::Result<Shared> {
        let sink = Arc::new(Mutex::new(Vec::new()));
        let (done_tx, done_rx) = channel();
        let writer = Arc::clone(&sink);
        thread::Builder::new()
            .name("par-mux-pipe-reader".to_string())
            .spawn(move || {
                let mut buf = [0u8; 16 * 1024];
                while let Ok(n) = pipe.read(&mut buf) {
                    let mut out = writer.lock().unwrap_or_else(|e| e.into_inner());
                    let room = cap - out.len();
                    out.extend_from_slice(&buf[..n.min(room)]);
                    if n == 0 || out.len() >= cap {
                        break;
                    }
                }
                let _ = done_tx.send(());
            })?;
        Ok((sink, done_rx))
    }

    fn take(shared: Option<Shared>) -> Vec<u8> {
        shared.map_or_else(Vec::new, |(sink, done)| {
            let _ = done.recv_timeout(GRACE);
            std::mem::take(&mut *sink.lock().unwrap_or_else(|e| e.into_inner()))
        })
    }

    pub(super) fn collect_while<W>(
        child: &mut Child,
        stdout_cap: usize,
        wait: W,
    ) -> io::Result<(Option<ExitStatus>, Vec<u8>, Vec<u8>)>
    where
        W: FnOnce(&mut Child) -> io::Result<Option<ExitStatus>>,
    {
        let stdout = child
            .stdout
            .take()
            .map(|pipe| spawn_reader(pipe, stdout_cap))
            .transpose()?;
        let stderr = child
            .stderr
            .take()
            .map(|pipe| spawn_reader(pipe, usize::MAX))
            .transpose()?;
        let status = wait(child)?;
        Ok((status, take(stdout), take(stderr)))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::mpsc::{channel, RecvTimeoutError};
    use std::time::Duration;

    /// `sh -c 'sleep <seconds> & printf hello'`: the background sleep
    /// holds stdout open after the shell has exited.
    fn sleeper(seconds: u32) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", &format!("sleep {seconds} & printf hello")]);
        command
    }

    /// Positive control: std's `output` waits for end of file, and the
    /// background `sleep` holds stdout open, so it cannot return in 1 s.
    #[test]
    fn std_output_waits_for_a_grandchild_holding_the_pipe() {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(sleeper(3).output());
        });
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(1)).map(|_| ()),
            Err(RecvTimeoutError::Timeout),
            "std output() returned while the grandchild still held stdout"
        );
        let late = rx
            .recv_timeout(crate::mux::test_wait::CEILING)
            .expect("std output() returns once the sleep exits")
            .expect("sh runs");
        assert_eq!(late.stdout, b"hello");
    }

    /// Treatment: the helper returns when the child exits. The grandchild
    /// outlives the bound by far, so only the helper's own speed is tested.
    #[test]
    fn helper_returns_when_the_child_exits_not_when_the_pipe_closes() {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(output(&mut sleeper(30)));
        });
        let out = rx
            .recv_timeout(crate::mux::test_wait::CEILING)
            .expect("helper returns within 5 s while the grandchild sleeps 30 s")
            .expect("sh runs");
        assert_eq!(out.stdout, b"hello");
        assert!(out.stderr.is_empty());
        assert!(out.status.success());
    }

    #[test]
    fn helper_matches_std_for_a_plain_command() {
        let mut command = Command::new("sh");
        command.args(["-c", "printf out; printf err >&2; exit 3"]);
        let ours = output(&mut command).expect("helper runs");
        let theirs = command.output().expect("std runs");
        assert_eq!(ours.status, theirs.status);
        assert_eq!(ours.status.code(), Some(3));
        assert_eq!(ours.stdout, theirs.stdout);
        assert_eq!(ours.stderr, theirs.stderr);
        assert_eq!(ours.stdout, b"out");
        assert_eq!(ours.stderr, b"err");
    }

    #[test]
    fn output_larger_than_a_pipe_buffer_comes_back_whole_and_in_order() {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "i=0; while [ $i -lt 30000 ]; do printf '%09d\\n' $i; i=$((i+1)); done; \
             printf big-err >&2",
        ]);
        let out = output(&mut command).expect("helper runs");
        assert_eq!(out.stdout.len(), 300_000);
        let expected: Vec<u8> = (0..30_000)
            .flat_map(|i| format!("{i:09}\n").into_bytes())
            .collect();
        assert_eq!(out.stdout, expected);
        assert_eq!(out.stderr, b"big-err");
    }

    #[test]
    fn empty_output_is_empty_and_a_failed_spawn_reports_what_std_reports() {
        let out = output(&mut Command::new("true")).expect("true runs");
        assert!(out.status.success());
        assert!(out.stdout.is_empty() && out.stderr.is_empty());

        let ours = output(&mut Command::new("nonexistent-binary-xyz")).unwrap_err();
        let theirs = Command::new("nonexistent-binary-xyz").output().unwrap_err();
        assert_eq!(ours.kind(), theirs.kind());
        assert_eq!(ours.to_string(), theirs.to_string());
    }

    /// The stdout cap keeps the first bytes and stops reading.
    #[test]
    fn collect_while_caps_stdout_and_keeps_stderr_whole() {
        let mut child = Command::new("sh")
            .args(["-c", "printf 0123456789; printf e >&2"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("sh spawns");
        let (status, stdout, stderr) =
            collect_while(&mut child, 4, |c| c.wait().map(Some)).expect("collects");
        assert!(status.is_some_and(|s| s.success()));
        assert_eq!(stdout, b"0123");
        assert_eq!(stderr, b"e");
    }
}
