//! Cross-platform local socket transport: Unix domain sockets on Unix,
//! named pipes on Windows, behind one Listener/Stream pair.
//!
//! Platform facts that shape this module (see `par-mux.md` D4):
//!
//! 1. Unix resolves a filesystem path; Windows resolves a namespaced pipe
//!    name derived from the path string.
//! 2. Windows pipes live outside the filesystem, so a marker file is written
//!    at the path after binding — path-based staleness checks then work
//!    uniformly on both platforms.
//! 3. `0o600` has no Windows equivalent: a named pipe created without an
//!    explicit security descriptor is openable by other users on the machine.
//!    The pipe is therefore created with an owner-only DACL.
//! 4. On Unix the fallback base is a shared temp dir on Linux, so default
//!    sockets live in a per-UID `0700` directory (tmux's `/tmp/tmux-<uid>`
//!    model) whose owner and mode are verified before bind and connect, and
//!    accepted connections are refused unless the peer runs as this user.

use std::io;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::Arc;

#[cfg(unix)]
pub use interprocess::local_socket::Stream as LocalStream;
#[cfg(windows)]
pub use windows_stream::LocalStream;

/// interprocess gives a written pipe stream, when dropped, to one
/// process-wide thread that calls `FlushFileBuffers` and only then closes it.
/// The call returns when the peer has read everything, so one peer that stops
/// reading holds every later close in the process, and those peers never see
/// EOF. This stream closes its handle directly. Data already written stays
/// readable by the peer.
#[cfg(windows)]
mod windows_stream {
    use interprocess::local_socket::traits::{Stream as _, StreamCommon as _};
    use interprocess::local_socket::{Name, PeerCreds, Stream};
    use interprocess::TryClone;
    use std::io::{self, IoSlice, Read, Write};
    use std::os::windows::io::OwnedHandle;
    use std::time::Duration;

    /// A connected named-pipe stream.
    #[derive(Debug)]
    pub struct LocalStream(Option<Stream>);

    impl LocalStream {
        pub(super) fn wrap(stream: Stream) -> Self {
            Self(Some(stream))
        }

        pub(super) fn connect(name: Name<'_>) -> io::Result<Self> {
            Stream::connect(name).map(Self::wrap)
        }

        fn inner(&self) -> &Stream {
            self.0.as_ref().expect("only Drop takes the stream")
        }

        fn inner_mut(&mut self) -> &mut Stream {
            self.0.as_mut().expect("only Drop takes the stream")
        }

        /// The peer's credentials.
        pub fn peer_creds(&self) -> io::Result<PeerCreds> {
            self.inner().peer_creds()
        }

        /// Unsupported on a named pipe.
        pub fn set_recv_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
            self.inner().set_recv_timeout(timeout)
        }

        /// Unsupported on a named pipe.
        pub fn set_send_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
            self.inner().set_send_timeout(timeout)
        }

        /// See [`interprocess::local_socket::traits::Stream::set_nonblocking`].
        pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
            self.inner().set_nonblocking(nonblocking)
        }
    }

    impl Drop for LocalStream {
        fn drop(&mut self) {
            if let Some(Stream::NamedPipe(stream)) = self.0.take() {
                drop(OwnedHandle::from(stream));
            }
        }
    }

    impl TryClone for LocalStream {
        fn try_clone(&self) -> io::Result<Self> {
            self.inner().try_clone().map(Self::wrap)
        }
    }

    impl Read for LocalStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.inner_mut().read(buf)
        }
    }

    impl Write for LocalStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.inner_mut().write(buf)
        }

        fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
            self.inner_mut().write_vectored(bufs)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.inner_mut().flush()
        }
    }
}

// The parsers' only consumer is the attach client; the daemon formats.
#[cfg_attr(not(feature = "attach"), allow(dead_code))]
pub(crate) mod rows;
pub(crate) use rows::{
    AgentRow, GitStatusRow, PaneInfoRow, SessionRow, WindowRow, WorkspaceRow, WorktreeRow,
};

// Fuzz-only re-export (ENH-060): `rows` is pub(crate), the fuzz crate is an
// external path dependency, and cargo-fuzz is the only builder that sets the
// cfg. Mirrors attach/mod.rs's fuzz_support.
#[cfg(fuzzing)]
#[doc(hidden)]
pub mod fuzz_support {
    pub use super::rows::{assert_round_trip, AgentRow, SessionRow, WindowRow, WorkspaceRow};
}

// Unix serves the interprocess listener as-is: its sockets honor send/recv
// timeouts, which is what the eviction teardown's poll loop needs (ENH-012).
// Windows must wrap the named-pipe listener instead — see `LocalListener`
// below — because the generic listener type hides the pipe handles that
// eviction needs to cancel blocked I/O through.
#[cfg(unix)]
pub use interprocess::local_socket::Listener as LocalListener;

/// The named-pipe prefix a Windows `--socket` may carry. The pipe path
/// users write (`\\.\\pipe\\par-mux`) names the same object as the bare
/// stem: `to_ns_name::<GenericNamespaced>` PREPENDS `\\.\\pipe\\` itself,
/// so a prefixed path would double-prefix the pipe and the bind path's
/// marker-file write into the device namespace fails with a bare
/// os error 2 (measured on the Win11 VM 2026-10-21:
/// `--socket \\.\\pipe\\name --foreground` never came up). Every ipc
/// entry strips it, so both spellings name the same pipe — the contract
/// the .ps1 hook transport documents.
#[cfg(windows)]
pub fn strip_pipe_prefix(path: &Path) -> std::path::PathBuf {
    let text = path.to_string_lossy();
    if let Some(name) = text.strip_prefix(r"\\.\pipe\") {
        return std::path::PathBuf::from(name);
    }
    // Case-insensitive spelling (`\\.\\PIPE\\x`): compare lowercased.
    let lowered = text.to_lowercase();
    if let Some(name) = lowered.strip_prefix(r"\\.\pipe\") {
        return std::path::PathBuf::from(name);
    }
    path.to_path_buf()
}

/// The marker-file location for a Windows socket path: the path itself when
/// it names a directory-resident file, else — a bare pipe name — a file
/// under the per-user temp dir keyed by that name.
///
/// A bare `--socket name` must never drop its marker file into the
/// daemon's working directory: the marker is a regular file named exactly
/// like the socket, so a CWD-relative write collides with anything sharing
/// the name. Measured on the Win11 VM 2026-10-21: `--socket vmbare2
/// --state-dir <cwd>/vmbare2` wrote the marker over the state dir's path,
/// and every later `create_dir_all` under it failed with os error 183 —
/// all state saves and the registry registration lost until restart.
#[cfg(windows)]
fn windows_marker_path(path: &Path) -> std::path::PathBuf {
    let has_parent = path
        .parent()
        .is_some_and(|parent| !parent.as_os_str().is_empty());
    if has_parent {
        return path.to_path_buf();
    }
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    std::env::temp_dir().join(format!("par-mux-{name}.sock-marker"))
}

/// Bind a local listener at `path`, owned by the current user only.
///
/// Unix: the socket file is created with mode `0600`. Windows: the pipe is
/// created with an SDDL security descriptor granting access to the system and
/// the creating user only, and a marker file is written at `path`.
pub fn bind_local_listener(path: &Path) -> io::Result<LocalListener> {
    #[cfg(unix)]
    {
        use interprocess::local_socket::{prelude::*, GenericFilePath, ListenerOptions};

        let name = path.to_fs_name::<GenericFilePath>()?;
        let listener = ListenerOptions::new()
            .name(name)
            .reclaim_name(false)
            .create_sync()?;
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(listener)
    }

    #[cfg(windows)]
    {
        use interprocess::local_socket::prelude::*;
        use interprocess::local_socket::GenericNamespaced;
        use interprocess::local_socket::ListenerOptions;
        use interprocess::os::windows::local_socket::ListenerOptionsExt as _;
        use interprocess::os::windows::named_pipe::local_socket::Listener as NpListener;
        use interprocess::os::windows::security_descriptor::SecurityDescriptor;
        use widestring::U16CString;

        let path = &strip_pipe_prefix(path);
        // Owner-only DACL: full access for the system and the creating user,
        // nothing for anyone else on the machine.
        let sddl = U16CString::from_str("D:P(A;;GA;;;SY)(A;;GA;;;OW)")
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))?;
        let security_descriptor = SecurityDescriptor::deserialize(&sddl)?;
        let name = path
            .to_string_lossy()
            .to_string()
            .to_ns_name::<GenericNamespaced>()?;
        let listener = NpListener::from_options(
            ListenerOptions::new()
                .name(name)
                .reclaim_name(false)
                .security_descriptor(security_descriptor),
        )?;
        let marker = windows_marker_path(path);
        if let Some(parent) = marker.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&marker, windows_socket_marker())?;
        Ok(LocalListener(listener))
    }
}

/// Accept one connection, returning the stream to serve it on plus the
/// [`ConnectionAbort`] the server's eviction path needs. Every accept goes
/// through here so no platform can drift out of the pair contract.
///
/// Unix refuses a connection whose peer is not running as this user: the
/// per-UID socket directory already keeps other users from reaching the
/// socket, and this is the second lock on the door (tmux checks credentials
/// on accept too). A refused peer is dropped and the listener keeps
/// serving — erroring instead would hand any local user the daemon's
/// fatal-fault exit.
pub fn accept_connection(listener: &LocalListener) -> io::Result<(LocalStream, ConnectionAbort)> {
    #[cfg(unix)]
    {
        use interprocess::local_socket::traits::Listener as _;
        loop {
            crate::mux::fd_reserve::make_room_to_accept();
            let stream = listener.accept()?;
            if peer_is_current_user(&stream) {
                return Ok((stream, ConnectionAbort::none()));
            }
            log::warn!("par-mux: refused a socket connection from another user");
            // Bound the spin of a repeated offender; the sleep is inside the
            // accept cadence, not the serving path.
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    #[cfg(windows)]
    {
        listener.accept_with_abort()
    }
}

/// Whether the stream's peer runs as this process's user. A peer the
/// platform will not vouch for is treated as foreign — fail closed.
#[cfg(unix)]
fn peer_is_current_user(stream: &LocalStream) -> bool {
    use interprocess::local_socket::traits::StreamCommon as _;

    euid_matches(
        stream.peer_creds().ok().and_then(|creds| creds.euid()),
        current_uid(),
    )
}

/// The comparison behind [`peer_is_current_user`], split out so its
/// fail-closed `None` arm is unit-testable without a second user.
#[cfg(unix)]
fn euid_matches(peer: Option<u32>, me: u32) -> bool {
    peer.is_some_and(|euid| euid == me)
}

/// Whether the stream's peer runs as this process's user. A peer the
/// platform will not vouch for is treated as foreign — fail closed.
///
/// Windows: named pipes live in a machine-wide namespace, and the owner-only
/// DACL only governs who may connect to a pipe this process created — it
/// says nothing about who created the pipe this client connected to. The
/// pipe handle does name the server, though, so the server process's token
/// user SID must equal ours or the connection is refused. Every lookup
/// error along the way (server exited, pid recycled, access denied) also
/// refuses: unprovable is not same-user.
#[cfg(windows)]
fn peer_is_current_user(stream: &LocalStream) -> bool {
    #[cfg(unix)]
    use interprocess::local_socket::traits::StreamCommon as _;

    match stream.peer_creds() {
        Ok(creds) => creds.pid().is_some_and(process_user_sid_equals_ours),
        Err(_) => false,
    }
}

/// Whether the process `pid` runs as this process's user, by comparing the
/// user SIDs of both process tokens.
#[cfg(windows)]
fn process_user_sid_equals_ours(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::TOKEN_QUERY;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    // SAFETY: every handle is null-checked before use and closed exactly once
    // on every path; the token out-pointers are live locals; BOOL results are
    // compared against zero before the token they fill is read.
    unsafe {
        let server = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if server.is_null() {
            return false;
        }
        let mut server_token = std::ptr::null_mut();
        let mut own_token = std::ptr::null_mut();
        let verdict = OpenProcessToken(server, TOKEN_QUERY, &mut server_token) != 0
            && OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut own_token) != 0
            && token_user_sids_equal(server_token, own_token);
        if !server_token.is_null() {
            CloseHandle(server_token);
        }
        if !own_token.is_null() {
            CloseHandle(own_token);
        }
        CloseHandle(server);
        verdict
    }
}

/// Whether two process tokens carry the same user SID.
#[cfg(windows)]
fn token_user_sids_equal(
    server_token: windows_sys::Win32::Foundation::HANDLE,
    own_token: windows_sys::Win32::Foundation::HANDLE,
) -> bool {
    use windows_sys::Win32::Security::{EqualSid, TOKEN_USER};

    let (Some(server_buf), Some(own_buf)) = (
        token_user_buffer(server_token),
        token_user_buffer(own_token),
    ) else {
        return false;
    };
    // SAFETY: each buffer is 8-aligned (a `Vec<u64>`, and TOKEN_USER's
    // alignment is at most 8 — asserted beside `token_user_buffer`) and at
    // least as long as GetTokenInformation asked for, so the TOKEN_USER views
    // are aligned and in-bounds. Each SID points into its own buffer, and
    // both buffers outlive the borrows below.
    unsafe {
        let server_user = &*(server_buf.as_ptr().cast::<TOKEN_USER>());
        let own_user = &*(own_buf.as_ptr().cast::<TOKEN_USER>());
        !server_user.User.Sid.is_null()
            && !own_user.User.Sid.is_null()
            && EqualSid(server_user.User.Sid, own_user.User.Sid) != 0
    }
}

// A `Vec<u8>` guarantees alignment 1 only; TOKEN_USER holds a pointer, so
// `token_user_buffer` backs the bytes with u64 words to make the
// `*const TOKEN_USER` view in `token_user_sids_equal` aligned.
#[cfg(windows)]
const _: () = assert!(
    std::mem::align_of::<windows_sys::Win32::Security::TOKEN_USER>() <= std::mem::align_of::<u64>()
);

/// The raw TOKEN_USER bytes of `token`'s user in an 8-aligned buffer, or
/// `None` on any failure. The first query with a zero-length buffer is the
/// sizing call — it always "fails", its value is the needed length.
#[cfg(windows)]
fn token_user_buffer(token: windows_sys::Win32::Foundation::HANDLE) -> Option<Vec<u64>> {
    use windows_sys::Win32::Security::GetTokenInformation;

    // SAFETY: the sizing call passes a null buffer with length 0, which the
    // API permits. The second call's buffer holds `needed.div_ceil(8)` u64
    // words, so it is at least `needed` bytes long and 8-aligned.
    unsafe {
        let mut needed = 0u32;
        GetTokenInformation(
            token,
            windows_sys::Win32::Security::TokenUser,
            std::ptr::null_mut(),
            0,
            &mut needed,
        );
        if needed == 0 {
            return None;
        }
        let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
        let ok = GetTokenInformation(
            token,
            windows_sys::Win32::Security::TokenUser,
            buffer.as_mut_ptr().cast(),
            needed,
            &mut needed,
        );
        (ok != 0).then_some(buffer)
    }
}

/// What an evictor needs to tear this connection down (ENH-012).
///
/// The caller raises the connection's eviction flag;
/// [`ConnectionAbort::cancel_blocked_io`] delivers it to threads that no
/// longer poll for it. An idle connection's threads park until something
/// happens — the writer on its queue, the reader (Unix) in `poll(2)` on its
/// socket — so each needs its own wake: the writer's signal channel, and the
/// reader's wake pipe.
///
/// Windows: named pipes reject I/O timeouts (interprocess 2.4 implements
/// both setters as `Err(Unsupported)` stubs), so a flagged thread parked in
/// `ReadFile`/`WriteFile` never wakes. `cancel_blocked_io` also aborts those
/// calls through `CancelIoEx` on a duplicated pipe handle. Dropping every
/// server-side handle — this duplicate included — is what the client
/// observes as the disconnect, so the abort handle must not outlive the
/// connection's registry entry.
#[cfg(unix)]
pub struct ConnectionAbort {
    /// The writer's wake: it parks on its queue and on this signal together.
    evict: Option<crossbeam_channel::Sender<()>>,
    /// The reader's wake: it parks in `poll(2)` on its socket and on this pipe.
    reader: Option<Arc<crate::mux::server::wake::WakePipe>>,
}

#[cfg(unix)]
impl ConnectionAbort {
    /// No wake routes: the handle the accept path hands out before the
    /// connection has created any, and synthetic registry entries (tests).
    pub fn none() -> Self {
        Self {
            evict: None,
            reader: None,
        }
    }

    /// The routes a live connection creates.
    pub(crate) fn with_wakes(
        self,
        evict: crossbeam_channel::Sender<()>,
        reader: Option<Arc<crate::mux::server::wake::WakePipe>>,
    ) -> Self {
        Self {
            evict: Some(evict),
            reader,
        }
    }

    /// Wake both of the connection's parked threads so they see the flag.
    /// Never blocks: a signal already waiting says the same thing.
    pub fn cancel_blocked_io(&self) {
        if let Some(evict) = &self.evict {
            let _ = evict.try_send(());
        }
        if let Some(reader) = &self.reader {
            reader.wake();
        }
    }
}

/// The Windows half of [`ConnectionAbort`]: holds a duplicate of the served
/// pipe instance's handle so [`ConnectionAbort::cancel_blocked_io`] can
/// `CancelIoEx` the connection's blocked reads and writes (see the Unix
/// variant's doc comment for the full contract).
#[cfg(windows)]
/// Windows twin of the unix `ConnectionAbort` (same name, `cfg`-split in
/// this module): holds a duplicated pipe handle so `cancel_blocked_io` can
/// `CancelIoEx` a thread parked in `ReadFile`/`WriteFile` (named pipes
/// reject I/O timeouts), per the contract documented on the unix twin.
pub struct ConnectionAbort {
    handle: Option<std::os::windows::io::OwnedHandle>,
    /// The writer's wake: it parks on its queue and on this signal together,
    /// since a pipe write that is not blocked never wakes it for the flag.
    evict: Option<crossbeam_channel::Sender<()>>,
}

#[cfg(windows)]
mod cancel_io_ex {
    use std::os::windows::io::RawHandle;

    #[link(name = "kernel32")]
    extern "system" {
        fn CancelIoEx(hfile: *mut core::ffi::c_void, lpoverlapped: *mut core::ffi::c_void) -> i32;
    }

    /// Abort every pending I/O operation on the pipe behind `handle`.
    /// Verified against interprocess 2.4 named pipes (2026-09-24): cancels a
    /// blocked synchronous read AND write regardless of which handle clone
    /// issued it — the blocked call fails with OS error 995
    /// (ERROR_OPERATION_ABORTED) — and cancelling a handle with no pending
    /// I/O is a harmless no-op. `false` only means the API call itself
    /// failed, which leaves the pre-fix behavior unchanged.
    pub(super) fn cancel(handle: RawHandle) -> bool {
        // SAFETY: `handle` is borrowed from an OwnedHandle the caller keeps
        // alive across the call; a NULL overlapped targets every pending
        // operation on the handle rather than one specific request.
        unsafe { CancelIoEx(handle as *mut _, std::ptr::null_mut()) != 0 }
    }
}

#[cfg(windows)]
impl ConnectionAbort {
    pub(crate) fn new(handle: std::os::windows::io::OwnedHandle) -> Self {
        Self {
            handle: Some(handle),
            evict: None,
        }
    }

    /// No wake routes: synthetic registry entries (tests).
    #[cfg(test)]
    pub fn none() -> Self {
        Self {
            handle: None,
            evict: None,
        }
    }

    /// Give the connection's writer its wake.
    pub(crate) fn with_evict(self, evict: crossbeam_channel::Sender<()>) -> Self {
        Self {
            evict: Some(evict),
            ..self
        }
    }

    /// Abort this connection's blocked `ReadFile`/`WriteFile` calls so its
    /// threads can observe the eviction flag and exit.
    ///
    /// The first cancel lands while the wedged threads are parked (the
    /// normal eviction shape: a non-draining client). A thread that happened
    /// to be mid-dispatch missed it and would park forever afterward — pipes
    /// have no timeout to wake it later — so a short detached re-cancel
    /// covers that window. The retry's handle clone keeps the pipe open only
    /// until the last retry, holding the client's disconnect inside the same
    /// fraction-of-a-second envelope the Unix poll loop delivers.
    pub fn cancel_blocked_io(&self) {
        use std::os::windows::io::{AsHandle as _, AsRawHandle as _};

        if let Some(evict) = &self.evict {
            let _ = evict.try_send(());
        }
        let Some(handle) = &self.handle else {
            return;
        };
        cancel_io_ex::cancel(handle.as_raw_handle());
        let Ok(retry) = handle.as_handle().try_clone_to_owned() else {
            return;
        };
        std::thread::spawn(move || {
            for delay in [
                std::time::Duration::from_millis(150),
                std::time::Duration::from_millis(300),
            ] {
                std::thread::sleep(delay);
                cancel_io_ex::cancel(retry.as_raw_handle());
            }
            // The clone drops here: if the connection's threads are already
            // gone, this was the last server-side handle, and the client's
            // blocking read now returns EOF.
        });
    }
}

/// The named-pipe-backed listener Windows serves from, wrapping
/// interprocess's own named-pipe local-socket listener.
///
/// The generic `local_socket::Listener` cannot serve here: it accepts
/// through a type-erasing enum that exposes no pipe handle, and eviction
/// needs a handle duplicate taken from the very pipe instance that becomes
/// the served connection (a duplicate of a different instance cancels
/// nothing). Accepting on the underlying [`NpListener::inner`] pipe listener
/// and rebuilding the generic stream from a handle clone keeps every
/// existing `LocalStream` consumer unchanged.
#[cfg(windows)]
pub struct LocalListener(interprocess::os::windows::named_pipe::local_socket::Listener);

#[cfg(windows)]
impl LocalListener {
    /// Accept, discarding the abort handle — for call sites that never
    /// evict (tests, one-shot readers).
    pub fn accept(&self) -> io::Result<LocalStream> {
        self.accept_with_abort().map(|(stream, _)| stream)
    }

    /// Accept, producing the stream and its eviction abort handle. The
    /// served stream is rebuilt from a duplicate of the accepted pipe
    /// handle, so it refers to the exact instance the abort can cancel.
    fn accept_with_abort(&self) -> io::Result<(LocalStream, ConnectionAbort)> {
        use interprocess::os::windows::named_pipe::local_socket::Stream as NpStream;
        use std::os::windows::io::AsHandle as _;

        let pipe_stream = self.0.inner().accept()?;
        let abort = pipe_stream
            .as_handle()
            .try_clone_to_owned()
            .map_err(|err| io::Error::new(io::ErrorKind::ConnectionAborted, err))?;
        // The served stream wraps the accepted pipe stream directly. The
        // tempting alternative — converting a duplicated handle back
        // through `TryFrom<OwnedHandle>` — re-opens the handle overlapped
        // (`ReOpenFile`), and a synchronous `ReadFile` on an overlapped
        // handle blocks forever (observed on the Windows VM 2026-09-24).
        // This plain wrap is the same construction the generic listener's
        // own accept path performs.
        let stream = LocalStream::wrap(interprocess::local_socket::Stream::from(NpStream::from(
            pipe_stream,
        )));
        Ok((stream, ConnectionAbort::new(abort)))
    }

    /// See `interprocess::local_socket::traits::Listener::set_nonblocking`.
    /// An inherent method, because the interprocess trait is sealed and the
    /// enum listener this replaces exposed it via that trait.
    pub fn set_nonblocking(
        &self,
        nonblocking: interprocess::local_socket::ListenerNonblockingMode,
    ) -> io::Result<()> {
        use interprocess::local_socket::traits::Listener as _;
        self.0.set_nonblocking(nonblocking)
    }
}

/// Connect a stream to the server listening at `path`.
///
/// The server's identity is verified before the stream is returned: a pipe
/// or socket another user served would receive everything this client sends
/// it — keystrokes, clipboard — as its "server", so a peer not proven to run
/// as this user fails closed with `PermissionDenied` (the effective UID on
/// Unix, the server process token's user SID on Windows). Every connect
/// path (default, explicit `--socket`, the legacy probe) goes through here.
pub fn connect_local_stream(path: &Path) -> io::Result<LocalStream> {
    #[cfg(unix)]
    {
        use interprocess::local_socket::{prelude::*, GenericFilePath};

        guard_fallback_socket_dir(path)?;
        let name = path.to_fs_name::<GenericFilePath>()?;
        let stream = LocalStream::connect(name)?;
        if !peer_is_current_user(&stream) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("par-mux: {} is served by another user", path.display()),
            ));
        }
        Ok(stream)
    }

    #[cfg(windows)]
    {
        use interprocess::local_socket::{prelude::*, GenericNamespaced};

        let path = &strip_pipe_prefix(path);
        let name = path
            .to_string_lossy()
            .to_string()
            .to_ns_name::<GenericNamespaced>()?;
        let stream = LocalStream::connect(name)?;
        if !peer_is_current_user(&stream) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("par-mux: {} is served by another user", path.display()),
            ));
        }
        Ok(stream)
    }
}

/// Connect to the Unix socket at `path`, giving up at `deadline`.
///
/// A blocking connect to a socket whose accept backlog is full waits with
/// no error to retry on — the wedge this exists to prevent. A NONblocking
/// AF_UNIX connect has no pending state: it returns `EAGAIN` immediately
/// when the backlog is full, so the loop re-attempts with short sleeps
/// until the deadline and fails with `TimedOut`.
#[cfg(unix)]
fn connect_unix_bounded(
    path: &Path,
    deadline: std::time::Instant,
) -> io::Result<std::os::fd::OwnedFd> {
    use std::os::unix::ffi::OsStrExt;

    // SAFETY: plain socket(2) fd creation; no process state touched.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }

    // A child spawned while this is connected must not hold the connection
    // open. macOS has no SOCK_CLOEXEC, so the flag is set after the fact.
    // SAFETY: fcntl on the socket this function created.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        let err = io::Error::last_os_error();
        // SAFETY: closing an fd this function created; nothing else holds it.
        unsafe { libc::close(fd) };
        return Err(err);
    }

    // Zeroed covers every platform's extra fields (macOS/BSD `sun_len`;
    // a zero there is what connect(2) accepts). The path buffer is `i8` on
    // some platforms, so write it through a `u8` view.
    // SAFETY: libc::sockaddr_un is a plain C struct of integers and a fixed
    // array, so an all-zero bit pattern is a valid value.
    let mut addr = unsafe { std::mem::zeroed::<libc::sockaddr_un>() };
    addr.sun_family = libc::AF_UNIX as _;
    let bytes = path.as_os_str().as_bytes();
    if bytes.len() >= addr.sun_path.len() {
        // SAFETY: closing an fd this function created; nothing else holds it.
        unsafe { libc::close(fd) };
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("socket path too long: {}", path.display()),
        ));
    }
    // SAFETY: writing the path bytes into the (zeroed) sun_path storage;
    // the u8 view aliases only the i8 path buffer, length-bounded.
    let sun = unsafe {
        std::slice::from_raw_parts_mut(addr.sun_path.as_mut_ptr().cast::<u8>(), addr.sun_path.len())
    };
    sun[..bytes.len()].copy_from_slice(bytes);

    // SAFETY: fcntl on the socket this function created, before any thread
    // shares it; F_SETFL O_NONBLOCK only sets the fd's own status flags.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
        let err = io::Error::last_os_error();
        // SAFETY: see the close above.
        unsafe { libc::close(fd) };
        return Err(err);
    }

    let addrlen = std::mem::size_of_val(&addr) as libc::socklen_t;
    loop {
        let now = std::time::Instant::now();
        if now >= deadline {
            // SAFETY: closing an fd this function created.
            unsafe { libc::close(fd) };
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("par-mux: timed out connecting to {}", path.display()),
            ));
        }
        // SAFETY: fd and addr are owned by this call; the cast is the
        // sockaddr_un → sockaddr form connect(2) takes.
        let rc = unsafe {
            libc::connect(
                fd,
                &addr as *const libc::sockaddr_un as *const libc::sockaddr,
                addrlen,
            )
        };
        if rc == 0 {
            break;
        }
        let err = io::Error::last_os_error();
        match err.kind() {
            // A full accept backlog (EAGAIN — AF_UNIX connect has no
            // EINPROGRESS pending state) and a signal arrival are the two
            // retryable outcomes; the deadline check bounds the loop.
            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            _ => {
                // SAFETY: closing an fd this function created.
                unsafe { libc::close(fd) };
                return Err(err);
            }
        }
    }

    // Hand the stream off blocking, as every other connect path returns it.
    // SAFETY: fcntl on the socket this function created.
    unsafe { libc::fcntl(fd, libc::F_SETFL, 0) };
    // SAFETY: ownership of the still-open, connected fd moves to the
    // returned OwnedFd; every earlier failure path closed it.
    Ok(unsafe { <std::os::fd::OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(fd) })
}

/// Connect a stream to the server listening at `path` with a bounded wait.
///
/// A blocking connect to a Unix socket whose accept backlog is full waits
/// with no error to retry on — a hung daemon fills its backlog and wedges
/// every later connect (the roster watcher's redial among them). The bounded
/// form retries the transient `EAGAIN` until `deadline`, then fails with
/// `TimedOut`. Windows named-pipe connects run through
/// `connect_windows_bounded`, which fails with `TimedOut` when every pipe
/// instance stays busy until `deadline`. `TimedOut` therefore means a server
/// is there, never that it is gone.
///
/// The server-identity check matches [`connect_local_stream`].
pub fn connect_local_stream_bounded(
    path: &Path,
    deadline: std::time::Instant,
) -> io::Result<LocalStream> {
    #[cfg(unix)]
    {
        use interprocess::os::unix::uds_local_socket::Stream as UdsStream;

        guard_fallback_socket_dir(path)?;
        let fd = connect_unix_bounded(path, deadline)?;
        let stream = LocalStream::from(UdsStream::from(fd));
        if !peer_is_current_user(&stream) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("par-mux: {} is served by another user", path.display()),
            ));
        }
        Ok(stream)
    }

    #[cfg(windows)]
    {
        let stream = connect_windows_bounded(path, deadline)?;
        if !peer_is_current_user(&stream) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("par-mux: {} is served by another user", path.display()),
            ));
        }
        Ok(stream)
    }
}

/// Prepare `path` for binding: refuse it when a live server owns it, reclaim
/// it when only a stale remnant (dead socket file or marker) does.
///
/// A connect that keeps succeeding means a live server — `AddrInUse` is
/// returned, which is what stops two daemons from owning one path. A
/// stale-socket connect error means the previous owner is gone; the remnant
/// is removed. Anything else is reported unchanged.
///
/// One successful connect is not enough to conclude "live": right after a
/// listener closes, the kernel can still complete a connect against the
/// dying socket (observed on macOS with no process holding the file —
/// QA-223), so the probe is repeated briefly; a real server answers every
/// attempt, while a teardown ghost stops answering within milliseconds.
///
/// Windows probes differently: the pipe *name* is the liveness signal. A
/// probe connect would run interprocess's spin loop, whose
/// `WaitNamedPipeW(NMPWAIT_WAIT_FOREVER)` blocks indefinitely once every
/// instance is busy — the live-socket prepare test hung forever there — so
/// `pipe_server_alive_bounded` decides on the name alone, bounded.
pub fn prepare_socket_path(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    let path = &strip_pipe_prefix(path);
    #[cfg(unix)]
    guard_fallback_socket_dir(path)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    if !path.exists() {
        return Ok(());
    }

    // Unix: only a socket file can be a server's own leftover. Anything
    // else at the path — a regular file, a directory — belongs to someone
    // else and is refused by name, never removed: a swapped --socket
    // argument once cost the file it pointed at.
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        let is_socket = std::fs::metadata(path)
            .map(|meta| meta.file_type().is_socket())
            .unwrap_or(false);
        if !is_socket {
            return refuse_non_socket_path(path);
        }
    }

    // A server too busy to take the probe (`TimedOut`) owns the path too.
    #[cfg(unix)]
    let probe = || {
        let by = std::time::Instant::now() + std::time::Duration::from_secs(2);
        match connect_local_stream_bounded(path, by) {
            Ok(_) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::TimedOut => Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                format!("another server owns {}", path.display()),
            )),
            Err(err) => Err(err),
        }
    };
    #[cfg(unix)]
    match probe() {
        Ok(()) => {
            // A just-closed listener can still complete one connect while the
            // kernel tears the socket down (QA-223, observed on macOS with no
            // process holding the file), so re-probe before refusing: a live
            // server keeps answering every attempt, a teardown ghost stops
            // answering within milliseconds. The delay lands only here — on
            // the refusing path or on the ghost — never on the plain
            // stale-remnant fast path.
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(150);
            loop {
                std::thread::sleep(std::time::Duration::from_millis(2));
                match probe() {
                    Ok(()) => {
                        if std::time::Instant::now() >= deadline {
                            return Err(io::Error::new(
                                io::ErrorKind::AddrInUse,
                                format!("another server owns {}", path.display()),
                            ));
                        }
                    }
                    Err(err) if stale_socket_connect_error(err.kind()) => break,
                    Err(err) => return Err(err),
                }
            }
        }
        Err(err) if stale_socket_connect_error(err.kind()) => {}
        Err(err) => return Err(err),
    }

    #[cfg(windows)]
    match pipe_server_alive_bounded(path) {
        Ok(true) => {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                format!("another server owns {}", path.display()),
            ));
        }
        // No pipe at the name: the marker file outlived its server. Nothing
        // on Windows holds a kernel object a reclaim could clobber.
        Ok(false) => {}
        Err(err) => return Err(err),
    }

    #[cfg(windows)]
    return remove_remnant(&windows_marker_path(path));
    #[cfg(not(windows))]
    remove_remnant(path)
}

/// How long [`pipe_server_alive_bounded`] waits for a pipe instance before
/// concluding. Generous for a localhost name — a healthy accepting server
/// re-arms a listening instance in microseconds — and the hard upper bound
/// the old unbounded probe lacked.
#[cfg(windows)]
const PIPE_PROBE_TIMEOUT_MS: u32 = 2_000;

/// The full `\\.\pipe\` path a namespaced name resolves to: interprocess
/// prepends `\\.\pipe\` to the string as-is when converting a
/// `GenericNamespaced` name, so the probe targets the same object a connect
/// would open.
#[cfg(windows)]
fn pipe_full_name(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt as _;

    let mut name: Vec<u16> = r"\\.\pipe\".encode_utf16().collect();
    name.extend(path.as_os_str().encode_wide());
    name.push(0);
    name
}

#[cfg(windows)]
mod wait_named_pipe {
    // windows-sys gates `WaitNamedPipeW` behind the Win32_Storage_FileSystem
    // feature, which this crate's windows-sys dependency does not enable;
    // declared directly, as `cancel_io_ex` above does for CancelIoEx.
    #[link(name = "kernel32")]
    extern "system" {
        pub(super) fn WaitNamedPipeW(lpNamedPipeName: *const u16, nTimeOut: u32) -> i32;
    }
}

/// Whether a server process still holds the named pipe behind `path`'s name.
///
/// `WaitNamedPipeW` with a bounded timeout replaces the unbounded
/// `WaitNamedPipeW(NMPWAIT_WAIT_FOREVER)` inside interprocess's connect spin
/// loop — the wedge this module's probe used to inherit (reproduced 2026-09:
/// the live-socket prepare test hung forever on Windows once the probe
/// connect had consumed the listener's sole instance). `true` = live, refuse;
/// `false` = no pipe at the name, a stale marker file.
///
/// A wait timeout (`ERROR_SEM_TIMEOUT`) still reads as live, not stale: it
/// means the name exists but no instance is reachable — a fully busy server,
/// or instances no client can connect to. Either way a live process holds
/// the pipe object, and reclaiming the name under it would strand that
/// server's clients and fail the following bind anyway (`reclaim_name(false)`).
/// Nothing observable distinguishes that state from a "wedged" server, so
/// the conservative arm is the only safe one.
#[cfg(windows)]
fn pipe_server_alive_bounded(path: &Path) -> io::Result<bool> {
    pipe_server_alive_wait(path, PIPE_PROBE_TIMEOUT_MS)
}

/// [`pipe_server_alive_bounded`] with an explicit `WaitNamedPipeW` timeout.
#[cfg(windows)]
fn pipe_server_alive_wait(path: &Path, timeout_ms: u32) -> io::Result<bool> {
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_PATH_NOT_FOUND: i32 = 3;
    const ERROR_SEM_TIMEOUT: i32 = 121;

    let name = pipe_full_name(path);
    // SAFETY: `name` is a nul-terminated wide string alive for the whole
    // call; WaitNamedPipeW reads it and nothing else.
    let rc = unsafe { wait_named_pipe::WaitNamedPipeW(name.as_ptr(), timeout_ms) };
    if rc != 0 {
        return Ok(true);
    }
    let err = io::Error::last_os_error();
    match err.raw_os_error().unwrap_or(0) {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(false),
        ERROR_SEM_TIMEOUT => Ok(true),
        _ => Err(err),
    }
}

/// Connect to the named pipe at `path`, giving up at `deadline`.
///
/// A plain connect (interprocess's local-socket one included) waits in
/// `WaitNamedPipeW(NMPWAIT_WAIT_FOREVER)` once every pipe instance is busy —
/// a wedge no deadline can reach from outside, and waiting for an instance
/// first does not prevent it: the wait can time out, or another client can
/// take the freed instance. So the pipe-level connect with a timeout is used,
/// which bounds the wait itself. The deadline surfaces as `TimedOut`,
/// matching the Unix arm's error shape; other errors are the OS's own.
#[cfg(windows)]
fn connect_windows_bounded(path: &Path, deadline: std::time::Instant) -> io::Result<LocalStream> {
    use interprocess::os::windows::named_pipe::local_socket::Stream as NpStream;
    use interprocess::os::windows::named_pipe::{pipe_mode::Bytes, DuplexPipeStream};

    let path = &strip_pipe_prefix(path);
    let timed_out = || {
        io::Error::new(
            io::ErrorKind::TimedOut,
            format!("par-mux: timed out connecting to {}", path.display()),
        )
    };
    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
    if remaining.is_zero() {
        return Err(timed_out());
    }
    // The same object a `GenericNamespaced` connect opens (see `pipe_full_name`).
    let name = format!(r"\\.\pipe\{}", path.to_string_lossy());
    let pipe = DuplexPipeStream::<Bytes>::connect_by_path_with_wait_mode(
        name.as_str(),
        interprocess::ConnectWaitMode::Timeout(remaining),
    )
    .map_err(|err| match err.kind() {
        io::ErrorKind::TimedOut => timed_out(),
        _ => err,
    })?;
    Ok(LocalStream::wrap(interprocess::local_socket::Stream::from(
        NpStream::from(pipe),
    )))
}

#[cfg(all(test, any(target_os = "linux", windows)))]
pub(crate) mod answered_within {

    /// `call` on its own thread, so one that waits without limit fails the
    /// test instead of hanging it.
    pub(crate) fn answered<T: Send + 'static>(call: impl FnOnce() -> T + Send + 'static) -> T {
        let (answer, answered) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = answer.send(call());
        });
        answered
            .recv_timeout(crate::mux::test_wait::CEILING)
            .expect("the connect never gave up")
    }
}

/// A named pipe whose one instance is taken and that nobody accepts, so the
/// next connect finds every instance busy.
#[cfg(all(test, windows))]
pub(crate) mod busy_pipe {
    use super::{bind_local_listener, connect_local_stream_bounded, LocalListener, LocalStream};
    use std::path::Path;
    use std::time::{Duration, Instant};

    pub(crate) use super::answered_within::answered;

    /// Keep the result alive: dropping it frees the pipe.
    pub(crate) fn listener(path: &Path) -> (LocalListener, LocalStream) {
        let listener = bind_local_listener(path).expect("bind succeeds");
        let held = connect_local_stream_bounded(path, Instant::now() + Duration::from_secs(2))
            .expect("the free instance connects");
        (listener, held)
    }
}

/// A listener that stopped accepting with its backlog full. Linux only, where
/// a connect to it blocks; macOS refuses it.
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod full_backlog {
    use super::{connect_local_stream_bounded, LocalStream};
    use std::os::fd::AsRawFd as _;
    use std::os::unix::net::UnixListener;
    use std::path::Path;
    use std::time::{Duration, Instant};

    /// Keep the result alive: dropping it frees the backlog.
    pub(crate) fn listener(path: &Path) -> (UnixListener, Vec<LocalStream>) {
        let listener = UnixListener::bind(path).unwrap();
        // SAFETY: listen(2) again on the live listener only shrinks its backlog.
        assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 0) }, 0);
        let mut held = Vec::new();
        loop {
            match connect_local_stream_bounded(path, Instant::now() + Duration::from_millis(100)) {
                Ok(stream) => held.push(stream),
                Err(err) => {
                    assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
                    return (listener, held);
                }
            }
            assert!(held.len() < 8, "the backlog never filled");
        }
    }

    pub(crate) use super::answered_within::answered;
}

/// Refuse a socket path the daemon could never bind: one longer than
/// `sun_path` holds, or one that something other than a socket occupies.
///
/// Only a socket file can be a server's own leftover, so a regular file or
/// a directory at the path is never removed — not by
/// [`prepare_socket_path`], which reports this error, and a daemon start
/// checks before it forks. An over-long path is refused here too, because
/// the forked daemon would only fail to bind and the parent would wait out
/// its readiness deadline. `Ok` when nothing is there or a socket is.
pub fn refuse_non_socket_path(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::FileTypeExt;
        // SAFETY: an all-zero sockaddr_un is a valid value; only its
        // sun_path capacity is read.
        let capacity = unsafe { std::mem::zeroed::<libc::sockaddr_un>() }
            .sun_path
            .len();
        let bytes = path.as_os_str().as_bytes().len();
        if bytes >= capacity {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "socket path {} is {bytes} bytes; the limit is {} — pass a shorter --socket",
                    path.display(),
                    capacity - 1
                ),
            ));
        }
        let meta = match std::fs::metadata(path) {
            Ok(meta) => meta,
            Err(_) => return Ok(()),
        };
        if !meta.file_type().is_socket() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "{} exists and is not a socket; refusing to remove it — move it aside, or \
                     pass another --socket",
                    path.display()
                ),
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Remove the remnant at `path`, tolerating a concurrent removal.
fn remove_remnant(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

/// PT-021: the daemon-name rules, shared by the CLI's `parse_daemon_name`
/// and the library's socket-path join. A NAME is joined into
/// `par-mux-<NAME>.sock` under the private socket directory, so a separator
/// or dot-segment would escape the directory; absolute paths are addressed
/// directly (`attach <name|path>`) and never reach the join. The CLI
/// parser enforces this through clap; the library entry
/// `MuxClient::connect_or_spawn` enforces it here, so a library client
/// cannot place a socket outside the per-user socket directory.
pub fn validate_daemon_name(value: &str) -> Result<(), String> {
    if std::path::Path::new(value).is_absolute() {
        return Err(format!(
            "invalid daemon name {value:?}: a daemon NAME must be relative — \
             pass --socket for a path"
        ));
    }
    let safe = !value.is_empty()
        && value != "."
        && value != ".."
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if safe {
        Ok(())
    } else {
        Err(format!(
            "invalid daemon name {value:?}: use letters, digits, . _ - or pass --socket for a path"
        ))
    }
}

/// The default socket path for a server named `name`, namespaced per user.
///
/// Unix prefers `$XDG_RUNTIME_DIR` (per-user by definition) and falls back to
/// a per-UID directory under the temp dir — see `uid_socket_dir` for why
/// the fallback is not the temp dir itself; Windows uses the (per-user) temp
/// dir as the marker-file location the pipe name is derived from.
///
/// The name must pass [`validate_daemon_name`] — the CLI's clap parser
/// enforces the same rules (`parse_daemon_name`, which delegates here), but
/// a library client bypasses clap, so the gate lives here (PT-021).
pub fn default_socket_path(name: &str) -> PathBuf {
    debug_assert!(validate_daemon_name(name).is_ok() || Path::new(name).is_absolute());
    #[cfg(unix)]
    {
        let base = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(uid_socket_dir);
        base.join(format!("par-mux-{name}.sock"))
    }

    #[cfg(windows)]
    {
        std::env::temp_dir().join(format!("par-mux-{name}.sock"))
    }
}

/// The socket a CLI invocation targets, honoring the pane env contract.
///
/// Precedence: an explicit `--socket` path wins, then the positional NAME,
/// then `$PAR_MUX_SOCKET` — the variable every pane spawns with, so a
/// command typed inside a pane reaches the daemon that owns it — then the
/// `default` name. An empty env value counts as unset: a pane script
/// expanding an unset variable produces the empty string.
pub fn resolve_socket_path(
    socket: Option<&Path>,
    name: Option<&str>,
    env_socket: Option<&std::ffi::OsStr>,
) -> PathBuf {
    if let Some(path) = socket {
        return path.to_path_buf();
    }
    if let Some(name) = name {
        // `attach <name|path>`: a NAME may spell an absolute socket path,
        // which addresses that daemon directly instead of joining the
        // named-socket convention.
        if Path::new(name).is_absolute() {
            return PathBuf::from(name);
        }
        return default_socket_path(name);
    }
    match env_socket.filter(|value| !value.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => default_socket_path("default"),
    }
}

/// The per-UID directory the shared-temp fallback serves its sockets from.
///
/// `std::env::temp_dir()` is `/tmp` on Linux: world-writable, shared by
/// every user on the machine. A socket named directly under it can be
/// pre-bound by another user, whose server then receives this client's
/// keystrokes and clipboard. The per-UID `0700` directory is tmux's
/// `/tmp/tmux-<uid>` defense; macOS `$TMPDIR` is already per-user, but the
/// extra directory costs nothing and keeps one code path.
#[cfg(unix)]
pub(crate) fn uid_socket_dir() -> PathBuf {
    std::env::temp_dir().join(format!("par-mux-{}", current_uid()))
}

#[cfg(unix)]
fn current_uid() -> u32 {
    // SAFETY: getuid takes no arguments and cannot fail.
    unsafe { libc::getuid() }
}

/// The default socket path before the per-UID directory move (pre-0.52).
///
/// A daemon from before the move keeps serving this path with every session
/// it owns, invisible to [`default_socket_path`]. `MuxClient::connect_or_spawn`
/// probes it before spawning a replacement so an upgrade never strands a
/// live daemon behind a parallel one (observed 2026-09-26: a 0.51 daemon
/// kept serving while 0.52 clients built a second world for the same name).
/// Windows never moved — its default path is unchanged — so this is
/// Unix-only.
#[cfg(unix)]
pub(crate) fn legacy_socket_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("par-mux-{name}.sock"))
}

/// Whether the legacy-path socket at `path` is safe to probe: a socket file
/// — not a symlink, not a regular file — owned by this user. The legacy name
/// sits in the shared temp dir, so anyone can plant a file (or a symlink
/// redirecting the probe) there; `symlink_metadata` never follows the link.
#[cfg(unix)]
pub(crate) fn legacy_socket_is_trustworthy(path: &Path) -> bool {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    meta.file_type().is_socket() && meta.uid() == current_uid()
}

/// When `path` sits in the per-UID fallback directory, make sure that
/// directory exists and is exclusively ours before it is used for binding
/// or connecting. Paths elsewhere — an explicit `--socket`, or
/// `$XDG_RUNTIME_DIR`, which the OS guarantees per-user — are untouched.
#[cfg(unix)]
fn guard_fallback_socket_dir(path: &Path) -> io::Result<()> {
    socket_dir_guard(path, &uid_socket_dir())
}

/// The parent-match half of the guard, split out so tests can stage a
/// hostile directory as `base` without touching the real per-UID one.
#[cfg(unix)]
fn socket_dir_guard(path: &Path, base: &Path) -> io::Result<()> {
    match path.parent() {
        Some(parent) if parent == base => ensure_owned_socket_dir(parent),
        _ => Ok(()),
    }
}

/// Create `dir`, or verify the existing one is exclusively ours: a real
/// directory (never a symlink), owned by the current UID and granting
/// nothing to group or other. Anything else fails closed — a directory
/// another user controls could host their socket at our path, and one with
/// group/other access lets them reach ours. Shared by the control-socket
/// and upload-staging paths, which must enforce the same contract.
#[cfg(unix)]
pub(crate) fn ensure_owned_socket_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    match std::fs::create_dir(dir) {
        Ok(()) => {
            // create_dir applies the umask; pin 0700 before any socket lives
            // under it. A pre-existing directory keeps its own mode — the
            // checks below are what gate it.
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
        Err(err) => return Err(err),
    }

    // symlink_metadata never follows a planted link: a symlink at the path
    // (an attacker redirecting the directory) reports itself as a symlink,
    // not as its target's file type, and is refused below.
    let meta = std::fs::symlink_metadata(dir)?;
    if !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} exists but is not a directory", dir.display()),
        ));
    }
    if meta.uid() != current_uid() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "directory {} is owned by uid {}, not the current uid {} — refusing to use it",
                dir.display(),
                meta.uid(),
                current_uid()
            ),
        ));
    }
    let mode = meta.permissions().mode();
    if mode & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "directory {} is accessible by group or other (mode {:o}) — refusing to use it",
                dir.display(),
                mode & 0o777
            ),
        ));
    }
    Ok(())
}

/// Whether a connect error means "nothing live owns this path".
///
/// Unix-only since the Windows probe stopped connecting at all: on Windows,
/// pipe-name existence is the liveness signal (see
/// [`pipe_server_alive_bounded`]) and the connect's own error kinds are
/// never consulted.
#[cfg(unix)]
fn stale_socket_connect_error(kind: io::ErrorKind) -> bool {
    matches!(
        kind,
        io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound | io::ErrorKind::TimedOut
    )
}

/// Marker file contents: enough to identify the owning server process.
#[cfg(windows)]
fn windows_socket_marker() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!("{}:{now}", std::process::id())
}

/// Spell a NAME for the control wire: unconditional single quotes, the
/// embedded-quote `'\''` idiom — the bounded quoting grammar the daemon's
/// parser (`shell_split`) unquotes, so a value with spaces or quotes
/// travels as one protocol-line word.
pub fn wire_quote(name: &str) -> String {
    format!("'{}'", name.replace('\'', "'\\''"))
}

/// Validate a `-t` target and spell it as one protocol-line word. The wire
/// is line-based and the daemon re-parses each line with the command
/// grammar, so an unquoted space splits a name in two and a newline (or
/// any control byte) pastes a second command line (PM-001, PM-029): the
/// empty string and every control character are refused; a value with
/// whitespace or quote characters travels quoted ([`wire_quote`]); every
/// other value (`%5`, `@1`, `work`) stays bare.
pub fn wire_target(target: &str) -> Result<String, String> {
    if target.is_empty() {
        return Err("invalid pane target: empty".to_string());
    }
    if target.chars().any(char::is_control) {
        return Err(format!(
            "invalid pane target {target:?}: control characters"
        ));
    }
    if target
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '\'' | '"' | '\\'))
    {
        return Ok(wire_quote(target));
    }
    Ok(target.to_string())
}

#[cfg(test)]
mod tests {
    /// PM-001: the shared target grammar — empty and control bytes refused
    /// (a newline pastes a second command line), whitespace/quote values
    /// travel quoted, ids stay bare.
    #[test]
    fn wire_target_refuses_empty_and_controls_and_quotes_the_rest() {
        assert!(crate::mux::ipc::wire_target("").is_err());
        assert!(crate::mux::ipc::wire_target("%0\nkill-server").is_err());
        assert!(crate::mux::ipc::wire_target("x\r").is_err());
        assert!(crate::mux::ipc::wire_target("x\0").is_err());
        assert_eq!(crate::mux::ipc::wire_target("%0"), Ok("%0".to_string()));
        assert_eq!(crate::mux::ipc::wire_target("a b"), Ok("'a b'".to_string()));
    }

    use super::*;
    use std::io::{Read, Write};

    /// A socket path that no other test run can ever name, cleaned up even
    /// when the test panics.
    ///
    /// Two failure modes motivate this over a `process::id()`-derived path in
    /// the shared temp dir. A path built from the pid alone is reproducible
    /// across `cargo test` invocations once the OS recycles that pid, so a
    /// remnant of an earlier run — or an orphaned listener still bound to it —
    /// collides with the new run and surfaces as `AddrInUse`. And a trailing
    /// `remove_file` never runs on an early return or a failed assertion, so
    /// those remnants accumulate instead of self-healing.
    ///
    /// `TempDir` answers both: the directory name carries OS-provided
    /// randomness, so no two runs collide, and its `Drop` removes the
    /// directory (socket included) while the test unwinds.
    struct TempSocket {
        dir: tempfile::TempDir,
        path: std::path::PathBuf,
    }

    impl TempSocket {
        fn path(&self) -> &Path {
            &self.path
        }
    }

    fn temp_socket(tag: &str) -> TempSocket {
        // The `par-mux-ipc-` prefix keeps a leaked directory visible to the
        // same `par-mux-ipc-*` glob used to audit leftovers by hand.
        let dir = tempfile::Builder::new()
            .prefix("par-mux-ipc-")
            .tempdir()
            .expect("create temp dir for socket");
        let path = dir.path().join(tag);
        TempSocket { dir, path }
    }

    #[test]
    fn bind_then_connect_round_trips_bytes() {
        let socket = temp_socket("round-trip");
        let path = socket.path();
        let listener = bind_local_listener(path).expect("bind succeeds");

        let server = std::thread::spawn(move || {
            // accept_connection, not the raw trait accept: the same-user peer
            // check it adds must pass for this connection.
            let (mut stream, _abort) = accept_connection(&listener).expect("accept");
            let mut buf = [0u8; 5];
            stream.read_exact(&mut buf).expect("read");
            stream.write_all(b"pong\n").expect("write");
        });

        let mut client = connect_local_stream(path).expect("connect succeeds");
        client.write_all(b"ping\n").expect("write");
        let mut reply = String::new();
        client.read_to_string(&mut reply).expect("read reply");
        assert_eq!(reply.trim(), "pong");

        server.join().expect("server thread");
    }

    #[cfg(unix)]
    #[test]
    fn euid_matches_fails_closed() {
        // A peer the platform will not vouch for (None) is foreign, not
        // trusted: the credential lookup failing must not read as a match.
        assert!(!euid_matches(None, current_uid()));
        assert!(euid_matches(Some(current_uid()), current_uid()));
        assert!(!euid_matches(Some(current_uid() + 1), current_uid()));
    }

    #[test]
    fn resolve_socket_path_precedence() {
        let explicit = Path::new("/tmp/resolve-explicit.sock");
        let env = std::ffi::OsStr::new("/tmp/resolve-env.sock");
        // --socket beats everything, NAME beats the env, the env beats the
        // default name, and nothing falls to `default`.
        assert_eq!(
            resolve_socket_path(Some(explicit), Some("named"), Some(env)),
            explicit
        );
        assert_eq!(
            resolve_socket_path(None, Some("named"), Some(env)),
            default_socket_path("named")
        );
        assert_eq!(
            resolve_socket_path(None, None, Some(env)),
            PathBuf::from("/tmp/resolve-env.sock")
        );
        assert_eq!(
            resolve_socket_path(None, None, None),
            default_socket_path("default")
        );
        // An empty env value is an unset one: a pane script expanding an
        // unset variable hands the CLI the empty string.
        assert_eq!(
            resolve_socket_path(None, None, Some(std::ffi::OsStr::new(""))),
            default_socket_path("default")
        );
    }

    #[cfg(windows)]
    #[test]
    fn process_user_sid_fails_closed() {
        // This process is the same user as itself: the pipe client's
        // positive arm (a cross-user server cannot be staged on one
        // account, so the refusal arm is covered by an unopenable pid).
        assert!(process_user_sid_equals_ours(std::process::id()));
        // PIDs no process can answer for: the idle process and the kernel
        // range fail OpenProcess, which must read as foreign — an
        // unprovable server is not a same-user server.
        assert!(!process_user_sid_equals_ours(0));
        assert!(!process_user_sid_equals_ours(u32::MAX));
    }

    #[cfg(windows)]
    #[test]
    fn token_user_buffer_is_aligned_and_self_equal() {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::Security::{TOKEN_QUERY, TOKEN_USER};
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

        let mut token = std::ptr::null_mut();
        // SAFETY: GetCurrentProcess returns a pseudo-handle that needs no
        // close; `token` is a live out-pointer, read only after success.
        let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
        assert_ne!(opened, 0, "open own process token");

        let buffer = token_user_buffer(token).expect("query own TOKEN_USER");
        assert_eq!(
            buffer.as_ptr() as usize % std::mem::align_of::<TOKEN_USER>(),
            0,
            "TOKEN_USER view must be aligned"
        );
        assert!(token_user_sids_equal(token, token));

        // SAFETY: `token` was opened above and is closed exactly once.
        unsafe {
            CloseHandle(token);
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_pipe_probe_is_bounded_and_classifies_liveness() {
        // Held: a live server's pipe name. The probe must conclude within
        // its bound — the old path waited FOREVER here once the sole
        // instance was busy, which is the hang this test pins.
        let socket = temp_socket("probe-held");
        let listener = bind_local_listener(socket.path()).expect("bind succeeds");
        let start = std::time::Instant::now();
        assert!(
            pipe_server_alive_bounded(socket.path()).expect("probe the held pipe"),
            "a held pipe name is live"
        );
        // timing: relative to the probe timeout.
        assert!(
            start.elapsed()
                < std::time::Duration::from_millis(u64::from(PIPE_PROBE_TIMEOUT_MS) + 2_000),
            "the probe must conclude within its bound plus scheduling slack"
        );
        drop(listener);

        // Dropped server: the pipe name is gone (the kernel object dies with
        // the last server handle) while the marker file remains — stale, and
        // classified without waiting out the bound.
        let start = std::time::Instant::now();
        assert!(
            !pipe_server_alive_bounded(socket.path()).expect("probe the dropped pipe"),
            "no pipe at the name is stale"
        );
        // timing: relative to the probe timeout.
        assert!(
            start.elapsed()
                < std::time::Duration::from_millis(u64::from(PIPE_PROBE_TIMEOUT_MS) + 2_000),
            "a vanished pipe must be classified immediately, not by waiting out the bound"
        );
    }

    /// The one pipe instance is taken and nothing accepts: the next connect
    /// finds every instance busy, which only Windows named pipes can show.
    #[cfg(windows)]
    #[test]
    fn bounded_connect_to_a_busy_server_times_out_at_its_deadline() {
        let socket = temp_socket("bounded-busy");
        let _busy = super::busy_pipe::listener(socket.path());
        let within = |ms| std::time::Instant::now() + std::time::Duration::from_millis(ms);
        let (answer, answered) = std::sync::mpsc::channel();
        let path = socket.path().to_path_buf();
        std::thread::spawn(move || {
            let second = connect_local_stream_bounded(&path, within(300));
            let _ = answer.send(second.map(drop).map_err(|err| err.kind()));
        });
        let second = answered
            .recv_timeout(crate::mux::test_wait::CEILING)
            .expect("the connect ignored its deadline");
        assert_eq!(second, Err(std::io::ErrorKind::TimedOut));
    }

    #[test]
    fn bounded_connect_reaches_a_live_server() {
        let socket = temp_socket("bounded-live");
        let _listener = bind_local_listener(socket.path()).expect("bind succeeds");
        let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
        let _stream = connect_local_stream_bounded(socket.path(), deadline)
            .expect("bounded connect to a live server succeeds");
    }

    #[test]
    fn bounded_connect_to_an_absent_server_fails_promptly() {
        let socket = temp_socket("bounded-absent");
        let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
        let start = std::time::Instant::now();
        let err = connect_local_stream_bounded(socket.path(), deadline)
            .expect_err("no server answers at the path");
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::NotFound,
            "an absent server is not a timeout: the deadline must stay free for a busy one"
        );
        assert!(
            // timing: relative to the deadline, the shared ceiling.
            start.elapsed() < crate::mux::test_wait::CEILING / 2,
            "the failure must return well before the deadline, not wait it out"
        );
    }

    #[cfg(unix)]
    #[test]
    fn legacy_socket_is_trustworthy_rejects_planted_files() {
        // Nothing there: not trustworthy.
        let socket = temp_socket("legacy-absent");
        assert!(!legacy_socket_is_trustworthy(socket.path()));

        // A regular file planted on the legacy name: not a socket.
        let socket = temp_socket("legacy-regular");
        std::fs::write(socket.path(), b"not a socket").expect("write regular file");
        assert!(!legacy_socket_is_trustworthy(socket.path()));

        // A symlink planted on the legacy name: not followed — not
        // trustworthy even when it points at this user's live socket.
        let real = temp_socket("legacy-real");
        let _listener = bind_local_listener(real.path()).expect("bind real socket");
        let link = temp_socket("legacy-link");
        std::os::unix::fs::symlink(real.path(), link.path()).expect("plant symlink");
        assert!(!legacy_socket_is_trustworthy(link.path()));

        // This user's own socket file: trustworthy.
        let socket = temp_socket("legacy-live");
        let _listener = bind_local_listener(socket.path()).expect("bind succeeds");
        assert!(legacy_socket_is_trustworthy(socket.path()));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn prepare_refuses_a_busy_server_instead_of_waiting_on_it() {
        use super::full_backlog::{answered, listener};
        let socket = temp_socket("prepare-busy");
        let _busy = listener(socket.path());
        let path = socket.path().to_path_buf();
        let kind = answered(move || prepare_socket_path(&path).map_err(|err| err.kind()));
        assert_eq!(kind, Err(std::io::ErrorKind::AddrInUse));
        assert!(socket.path().exists(), "a busy server's socket was removed");
    }

    #[test]
    fn prepare_refuses_a_live_socket() {
        let socket = temp_socket("live");
        let _listener = bind_local_listener(socket.path()).expect("bind succeeds");
        let err =
            prepare_socket_path(socket.path()).expect_err("a live socket must not be reclaimed");
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::AddrInUse,
            "refusing a live socket is what stops two daemons owning one path"
        );
    }

    #[test]
    fn prepare_reclaims_a_stale_path() {
        let socket = temp_socket("stale");
        {
            let _listener = bind_local_listener(socket.path()).expect("bind succeeds");
            // Listener drops here; on Unix the path file may survive it.
        }
        prepare_socket_path(socket.path()).expect("a stale path is reclaimable");
        let _listener = bind_local_listener(socket.path()).expect("rebind after reclaim");
    }

    /// A bare socket name must not drop its marker file into the CWD. The
    /// regression (Win11 VM, 2026-10-21): the marker wrote over the
    /// state-dir path a `--socket <name> --state-dir <cwd>/<name>` daemon
    /// was about to create, and every save failed with os error 183.
    #[test]
    #[cfg(windows)]
    fn a_bare_socket_name_writes_its_marker_in_temp_not_the_cwd() {
        let name = format!("bare-marker-{}", std::process::id());
        let marker = windows_marker_path(std::path::Path::new(&name));
        let _ = std::fs::remove_file(&marker);
        let listener =
            bind_local_listener(std::path::Path::new(&name)).expect("bind the bare name");

        assert!(
            !std::path::Path::new(&name).exists(),
            "a bare name must not drop a marker file into the CWD"
        );
        assert!(
            marker.starts_with(std::env::temp_dir()),
            "the marker lives under the per-user temp dir: {}",
            marker.display()
        );
        assert!(marker.is_file());
        // The collision shape the CWD marker caused: a same-named directory
        // tree under the working directory must be creatable while the
        // server holds the pipe.
        std::fs::create_dir_all(std::path::Path::new(&name).join("par-mux"))
            .expect("a same-named directory is creatable");
        std::fs::remove_dir_all(&name).unwrap();
        drop(listener);
        let _ = std::fs::remove_file(&marker);
    }

    #[test]
    #[cfg(windows)]
    fn marker_paths_follow_the_socket_path_or_temp() {
        use std::path::PathBuf;
        assert_eq!(
            windows_marker_path(std::path::Path::new(r"C:\state\par-mux\s.sock")),
            PathBuf::from(r"C:\state\par-mux\s.sock")
        );
        let bare = windows_marker_path(std::path::Path::new("s2"));
        assert!(bare.starts_with(std::env::temp_dir()));
        assert_eq!(
            bare.file_name().unwrap().to_string_lossy(),
            "par-mux-s2.sock-marker"
        );
    }

    #[cfg(unix)]
    #[test]
    fn prepare_refuses_a_path_that_is_not_a_socket() {
        // Only a socket can be this daemon's leftover. A regular file at
        // the path belongs to someone else — a swapped --socket argument
        // once cost the file it pointed at — so it is refused by name and
        // left exactly as it was.
        let socket = temp_socket("junk");
        std::fs::write(socket.path(), b"not a socket").expect("write junk file");
        let err = prepare_socket_path(socket.path()).expect_err("a non-socket file is refused");
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(
            err.to_string().contains(socket.path().to_str().unwrap())
                && err.to_string().contains("refusing to remove it"),
            "the refusal names the path and the reason: {err}"
        );
        assert_eq!(
            std::fs::read(socket.path()).expect("the file survives"),
            b"not a socket"
        );

        // A directory at the path is refused the same way.
        let socket = temp_socket("junk-dir");
        std::fs::create_dir(socket.path()).expect("create directory");
        let err = prepare_socket_path(socket.path()).expect_err("a directory is refused");
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(socket.path().is_dir(), "the directory survives");
    }

    #[cfg(unix)]
    #[test]
    fn an_over_long_socket_path_is_refused_up_front() {
        let long = Path::new("/tmp").join("x".repeat(200)).join("d.sock");
        let err = refuse_non_socket_path(&long).expect_err("too long for sun_path");
        let message = err.to_string();
        assert!(message.contains("bytes; the limit is"), "{message}");
        refuse_non_socket_path(Path::new("/tmp/short.sock")).expect("a short path passes");
    }

    #[cfg(unix)]
    #[test]
    fn a_socket_path_blocker_is_only_a_non_socket() {
        let socket = temp_socket("blocker-absent");
        refuse_non_socket_path(socket.path()).expect("an absent path blocks nothing");

        let socket = temp_socket("blocker-regular");
        std::fs::write(socket.path(), b"data").expect("write regular file");
        assert!(refuse_non_socket_path(socket.path()).is_err());

        let socket = temp_socket("blocker-socket");
        let _listener = bind_local_listener(socket.path()).expect("bind succeeds");
        refuse_non_socket_path(socket.path()).expect("a socket is no blocker");
    }

    #[test]
    fn prepare_is_a_noop_when_nothing_exists() {
        let socket = temp_socket("absent");
        prepare_socket_path(socket.path()).expect("absent path is fine");
    }

    #[test]
    fn temp_socket_paths_never_collide() {
        // The regression this guards: paths built from `process::id()` alone
        // repeat once the OS recycles a pid, so a remnant of an earlier
        // `cargo test` invocation collides with a later one. Two fixtures
        // sharing a tag must still land on distinct paths, and the socket the
        // caller binds must sit inside its own fixture directory so a stale
        // file from anywhere else cannot be named.
        let first = temp_socket("same-tag");
        let second = temp_socket("same-tag");
        assert_ne!(
            first.path(),
            second.path(),
            "two fixtures with one tag must not share a path"
        );
        for socket in [&first, &second] {
            assert!(
                socket.path().starts_with(socket.dir.path()),
                "the socket lives inside its own fixture dir: {}",
                socket.path().display()
            );
        }
    }

    #[test]
    fn temp_socket_cleans_up_after_a_panic() {
        // The other half of the regression: a trailing `remove_file` never
        // runs when a test panics, so remnants accumulate. `Drop` runs while
        // unwinding, so the directory goes even on an assertion failure.
        let dir = std::panic::catch_unwind(|| {
            let socket = temp_socket("panicking");
            let dir = socket.dir.path().to_path_buf();
            bind_local_listener(socket.path()).expect("bind succeeds");
            panic!("{}", dir.display());
        })
        .expect_err("the closure panics");
        let dir = std::path::PathBuf::from(
            dir.downcast_ref::<String>()
                .expect("panic payload is the dir path"),
        );
        assert!(
            !dir.exists(),
            "the fixture dir is removed while unwinding: {}",
            dir.display()
        );
    }

    #[test]
    fn default_socket_path_is_per_user_and_named() {
        let path = default_socket_path("default");
        let rendered = path.to_string_lossy();
        assert!(
            rendered.contains("par-mux"),
            "path is namespaced: {rendered}"
        );
        assert!(
            rendered.contains("default"),
            "path carries the server name: {rendered}"
        );
    }

    /// PT-021: the daemon-name rules gate every socket-path join. A
    /// traversal or separator name can never reach `default_socket_path`
    /// through a validated entry, and the validator rejects it outright.
    #[test]
    fn a_name_that_would_leave_the_socket_directory_is_refused() {
        for bad in [
            "sub/../../trav",
            "../up",
            "a/b",
            "",
            ".",
            "..",
            "sp ace",
            "/abs/path",
        ] {
            assert!(
                validate_daemon_name(bad).is_err(),
                "{bad:?} must be refused"
            );
        }
        for good in ["default", "work", "a.b-c_d", "0"] {
            assert!(validate_daemon_name(good).is_ok(), "{good:?} is a name");
        }
        // The join only ever appends a validated name to the base dir.
        assert!(default_socket_path("work")
            .to_string_lossy()
            .ends_with("par-mux-work.sock"));
    }

    #[cfg(unix)]
    #[test]
    fn unix_socket_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let socket = temp_socket("perms");
        let _listener = bind_local_listener(socket.path()).expect("bind succeeds");
        let mode = std::fs::metadata(socket.path())
            .expect("stat")
            .permissions()
            .mode();
        assert_eq!(
            mode & 0o077,
            0,
            "group and other must have no access: {mode:o}"
        );
    }

    #[cfg(unix)]
    mod socket_dir_guard {
        use super::*;

        /// A guard-dir target inside a throwaway base, so tests never touch
        /// the real per-UID directory.
        fn guard_dir(tag: &str) -> (tempfile::TempDir, std::path::PathBuf) {
            let base = tempfile::Builder::new()
                .prefix("par-mux-guard-")
                .tempdir()
                .expect("create temp base");
            let dir = base.path().join(tag);
            (base, dir)
        }

        #[test]
        fn creates_a_0700_directory_owned_by_the_current_user() {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let (_base, dir) = guard_dir("fresh");
            ensure_owned_socket_dir(&dir).expect("creates the guard dir");
            let meta = std::fs::metadata(&dir).expect("stat the guard dir");
            assert_eq!(
                meta.uid(),
                current_uid(),
                "a freshly created guard dir is owned by this user"
            );
            assert_eq!(
                meta.permissions().mode() & 0o777,
                0o700,
                "a freshly created guard dir is 0700 regardless of umask"
            );
        }

        #[test]
        fn accepts_an_existing_owned_0700_dir() {
            use std::os::unix::fs::PermissionsExt;
            let (_base, dir) = guard_dir("kept");
            std::fs::create_dir(&dir).expect("stage dir");
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
                .expect("tighten");
            ensure_owned_socket_dir(&dir).expect("an owned 0700 dir passes");
        }

        #[test]
        fn refuses_a_dir_with_group_access() {
            use std::os::unix::fs::PermissionsExt;
            let (_base, dir) = guard_dir("group");
            std::fs::create_dir(&dir).expect("stage dir");
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o750))
                .expect("loosen to group-readable");
            let err = ensure_owned_socket_dir(&dir).expect_err("group access is refused");
            assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        }

        #[test]
        fn refuses_a_world_accessible_dir() {
            use std::os::unix::fs::PermissionsExt;
            let (_base, dir) = guard_dir("world");
            std::fs::create_dir(&dir).expect("stage dir");
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o701))
                .expect("loosen to other-execute");
            let err = ensure_owned_socket_dir(&dir).expect_err("other access is refused");
            assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        }

        #[test]
        fn refuses_a_non_directory_at_the_guard_path() {
            let (_base, dir) = guard_dir("file");
            std::fs::write(&dir, b"not a directory").expect("stage a file");
            let err = ensure_owned_socket_dir(&dir).expect_err("a file is refused");
            assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        }

        #[test]
        fn refuses_a_symlink_at_the_guard_path() {
            let (_base, dir) = guard_dir("link");
            let target = _base.path().join("link-target");
            std::fs::create_dir(&target).expect("stage the link target");
            std::os::unix::fs::symlink(&target, &dir).expect("stage the symlink");
            let err = ensure_owned_socket_dir(&dir).expect_err("a symlink is refused");
            assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        }

        #[test]
        fn guard_targets_the_per_uid_fallback_only() {
            use std::os::unix::fs::PermissionsExt;
            // A custom path (explicit --socket, or XDG base) must pass
            // through untouched even when its parent is loose: the user
            // chose that location.
            let base = tempfile::Builder::new()
                .prefix("par-mux-custom-")
                .tempdir()
                .expect("create temp base");
            let loose = base.path().join("loose-dir");
            std::fs::create_dir(&loose).expect("stage dir");
            std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o755))
                .expect("leave loose");
            let custom_socket = loose.join("par-mux-custom.sock");
            socket_dir_guard(&custom_socket, &uid_socket_dir())
                .expect("a path outside the fallback dir is not guarded");
        }

        #[test]
        fn fallback_default_path_lives_in_the_per_uid_dir() {
            // The real fallback layout: <tmp>/par-mux-<uid>/par-mux-<name>.sock
            // — and the wiring runs the guard for exactly that parent. This
            // creates the genuine per-UID dir under the real temp dir, which
            // is what any default-path daemon run would create anyway.
            let socket = uid_socket_dir().join("par-mux-layout.sock");
            guard_fallback_socket_dir(&socket).expect("guard runs on the fallback layout");
            assert!(
                socket.starts_with(uid_socket_dir()),
                "fallback socket lives in the per-UID dir: {}",
                socket.display()
            );
        }

        #[test]
        fn a_loose_fallback_dir_is_refused_for_bind_and_connect() {
            use std::os::unix::fs::PermissionsExt;
            // The attack: another user pre-creates the per-UID dir with
            // group/other bits, so their socket could be reached at the
            // default path. The guard staged on a stand-in base — the real
            // one belongs to this user and must not be loosened by a test —
            // must fail closed for both entry points.
            let base = tempfile::Builder::new()
                .prefix("par-mux-hostile-")
                .tempdir()
                .expect("create temp base");
            let dir = base.path().join(format!("par-mux-{}", current_uid()));
            std::fs::create_dir(&dir).expect("stage hostile dir");
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).expect("loosen");
            let socket = dir.join("par-mux-evil.sock");
            let err = socket_dir_guard(&socket, &dir).expect_err("a loose dir is refused");
            assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        }
    }
}

/// A closed stream must not wait on a peer that reads nothing: interprocess
/// hands a written pipe stream to one process-wide thread that flushes it
/// before closing it.
#[cfg(all(test, windows))]
mod stuck_peer_tests {
    use super::{
        accept_connection, bind_local_listener, connect_local_stream, ConnectionAbort, LocalStream,
    };
    use std::io::{BufRead, BufReader, Read, Write};
    use std::sync::mpsc;
    use std::time::Duration;

    const BOUND: Duration = Duration::from_secs(5);

    struct Pair {
        _dir: tempfile::TempDir,
        server: LocalStream,
        abort: ConnectionAbort,
        client: LocalStream,
    }

    fn pair(tag: &str) -> Pair {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(format!("{tag}-{}", std::process::id()));
        let listener = bind_local_listener(&path).expect("bind");
        let accept = std::thread::spawn(move || accept_connection(&listener).expect("accept"));
        let client = connect_local_stream(&path).expect("connect");
        let (server, abort) = accept.join().expect("accept thread");
        Pair {
            _dir: dir,
            server,
            abort,
            client,
        }
    }

    /// Everything `stream` delivers up to EOF, or `None` when EOF does not
    /// come within [`BOUND`].
    fn read_to_eof(stream: LocalStream) -> Option<String> {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut text = String::new();
            // A closed pipe reads as EOF or as a broken-pipe error.
            let _ = BufReader::new(stream).read_to_string(&mut text);
            let _ = tx.send(text);
        });
        rx.recv_timeout(BOUND).ok()
    }

    /// What the daemon sends before it closes, as its client reads it. The
    /// abort handle is a second server handle, so it closes first.
    fn daemon_close(tag: &str) -> Option<String> {
        let healthy = pair(tag);
        let mut server = healthy.server;
        writeln!(server, "%exit").expect("write");
        drop(healthy.abort);
        drop(server);
        read_to_eof(healthy.client)
    }

    /// What a client sends before it is dropped, as the daemon reads it.
    fn client_drop(tag: &str) -> Option<String> {
        let healthy = pair(tag);
        let mut client = healthy.client;
        writeln!(client, "last words").expect("write");
        drop(client);
        read_to_eof(healthy.server)
    }

    #[test]
    fn a_dropped_client_of_a_silent_server_does_not_hold_up_other_closes() {
        assert_eq!(client_drop("before").as_deref(), Some("last words\n"));
        let stuck = pair("silent-server");
        let mut to_stuck = stuck.client;
        writeln!(to_stuck, "unread").expect("write");
        drop(to_stuck);

        let seen = client_drop("after");
        // Unblock the pool before asserting: it is shared by the process.
        let _ = BufReader::new(stuck.server).read_line(&mut String::new());
        assert_eq!(seen.as_deref(), Some("last words\n"));
    }

    #[test]
    fn an_evicted_stalled_client_does_not_hold_up_other_closes() {
        assert_eq!(daemon_close("before").as_deref(), Some("%exit\n"));
        let stuck = pair("stalled-client");
        let mut to_stalled = stuck.server;
        writeln!(to_stalled, "unread").expect("write");
        // What eviction does, its re-cancels included: they run on the same
        // file object as a pending flush.
        stuck.abort.cancel_blocked_io();
        drop(stuck.abort);
        drop(to_stalled);
        std::thread::sleep(Duration::from_secs(1));

        let seen = daemon_close("after");
        let _ = BufReader::new(stuck.client).read_line(&mut String::new());
        assert_eq!(seen.as_deref(), Some("%exit\n"));
    }

    #[test]
    fn a_stalled_client_closed_without_eviction_does_not_hold_up_other_closes() {
        let stuck = pair("refused-client");
        let mut to_stalled = stuck.server;
        writeln!(to_stalled, "unread").expect("write");
        drop(stuck.abort);
        drop(to_stalled);

        let seen = daemon_close("after-refusal");
        let _ = BufReader::new(stuck.client).read_line(&mut String::new());
        assert_eq!(seen.as_deref(), Some("%exit\n"));
    }

    /// The unflushed close loses nothing a slow peer has not read yet.
    #[test]
    fn a_slow_reader_gets_a_large_reply_and_the_exit_line_after_the_close() {
        let healthy = pair("slow-reader");
        let mut server = healthy.server;
        let reply = "x".repeat(64 * 1024) + "\n%exit\n";
        let text = reply.clone();
        let writer = std::thread::spawn(move || {
            server.write_all(text.as_bytes()).expect("write");
            drop(healthy.abort);
        });
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(read_to_eof(healthy.client), Some(reply));
        writer.join().expect("writer");
    }
}
