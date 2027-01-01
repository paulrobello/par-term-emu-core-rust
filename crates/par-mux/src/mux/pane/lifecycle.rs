//! PTY spawn, environment, and child-process lifetime.

use super::{MuxError, MuxPane, OutputSink};
use crate::mux::agent_resume::render_surviving;
use crate::mux::ids::{PaneId, SessionId, WindowId};
use par_term_emu_core::pty_session::PtySession;
use parking_lot::Mutex;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// Default scrollback retained per pane.
pub const DEFAULT_SCROLLBACK: usize = 10_000;

/// Default daemon-wide scrollback budget, in cells reserved at pane spawn.
/// Zero means unlimited: the budget is opt-in, so a default daemon keeps
/// every pane at its full depth. One full-depth 80-column pane reserves
/// 800 000 cells, and a flooded pane costs about 117 bytes a cell (measured
/// 2026-12-09: 94 MB for a 10 000-line, 80-column pane).
/// cap: Scrollback cells the daemon reserves across all live panes before new panes shrink (0 = no budget).
pub const DEFAULT_SCROLLBACK_BUDGET_CELLS: usize = 0;

/// The fewest scrollback lines a pane gets once the budget is spent.
const MIN_BUDGET_SCROLLBACK: usize = 200;

/// The daemon-wide scrollback budget: every live pane holds a reservation
/// of `lines x cols` cells, taken at spawn and returned when the pane is
/// dropped. A pane spawned after the budget is spent gets the remainder, no
/// fewer than 200 lines, so a flood of panes costs a
/// bounded amount of memory instead of aborting the daemon on allocation.
#[derive(Debug)]
pub struct ScrollbackBudget {
    total_cells: usize,
    used_cells: Arc<std::sync::atomic::AtomicUsize>,
}

impl ScrollbackBudget {
    /// A budget of `total_cells`; 0 means unlimited.
    #[must_use]
    pub fn new(total_cells: usize) -> Self {
        Self {
            total_cells,
            used_cells: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }

    /// Reserve scrollback for a pane `cols` wide that wants `want` lines.
    fn reserve(&self, cols: usize, want: usize) -> ScrollbackGrant {
        use std::sync::atomic::Ordering;
        let cols = cols.max(1);
        let mut lines = want;
        if self.total_cells > 0 {
            let remaining = self
                .total_cells
                .saturating_sub(self.used_cells.load(Ordering::Relaxed));
            lines = want.min((remaining / cols).max(MIN_BUDGET_SCROLLBACK.min(want)));
        }
        let cells = lines.saturating_mul(cols);
        self.used_cells.fetch_add(cells, Ordering::Relaxed);
        ScrollbackGrant {
            lines,
            held: Some((Arc::clone(&self.used_cells), cells)),
        }
    }

    /// Cells currently reserved by live panes.
    #[must_use]
    pub fn used_cells(&self) -> usize {
        self.used_cells.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// One pane's scrollback allowance: the line count its grid keeps and, when
/// a budget issued it, the reservation returned on drop.
#[derive(Debug)]
pub struct ScrollbackGrant {
    lines: usize,
    held: Option<(Arc<std::sync::atomic::AtomicUsize>, usize)>,
}

impl ScrollbackGrant {
    /// The scrollback lines this pane's grid keeps.
    #[must_use]
    pub fn lines(&self) -> usize {
        self.lines
    }

    /// Whether a budget issued this grant (a factory with no budget leaves
    /// the pane's depth to whatever a restored snapshot carries).
    #[must_use]
    pub fn is_budgeted(&self) -> bool {
        self.held.is_some()
    }
}

impl Drop for ScrollbackGrant {
    fn drop(&mut self) {
        if let Some((used, cells)) = self.held.take() {
            used.fetch_sub(cells, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

impl MuxPane {
    /// The command this pane was spawned with, if any — what a restore
    /// respawns.
    pub fn spawn_command(&self) -> Option<&str> {
        self.spawn_command.as_deref()
    }

    /// Overwrite the recorded start command — restore's seam for keeping a
    /// resumed pane's respawn default at its PERSISTED command: the factory
    /// records the daemon-generated resume wrapper it executed, which must
    /// not become what the next restore respawns (card 01a1a75c).
    pub(crate) fn set_spawn_command(&mut self, command: Option<String>) {
        self.spawn_command = command;
    }

    /// Whether this pane restores via its start command (`--restore
    /// start-command` at creation), not an agent resume invocation.
    pub(crate) fn restore_start_command(&self) -> bool {
        self.restore_start_command
    }

    /// Record the restore-start-command choice — the create commands'
    /// `--restore start-command` flag at dispatch, or the respawn's carry
    /// of the replaced pane's choice.
    pub(crate) fn set_restore_start_command(&mut self, on: bool) {
        self.restore_start_command = on;
    }

    /// Record the directory this pane was spawned in — the persistence
    /// floor (see the `spawn_cwd` field). The factory calls this at
    /// creation; the restore calls it with the persisted cwd so a
    /// re-restored pane keeps a floor too.
    pub(crate) fn set_spawn_cwd(&mut self, cwd: Option<&std::path::Path>) {
        self.spawn_cwd = cwd.map(std::path::Path::to_path_buf);
    }

    /// The scrollback depth the daemon's budget granted this pane, or `None`
    /// when no budget issued it. A restore re-applies it after adopting a
    /// saved snapshot so a restore cannot step outside the budget.
    pub(crate) fn budgeted_scrollback(&self) -> Option<usize> {
        self._scrollback_grant
            .is_budgeted()
            .then(|| self._scrollback_grant.lines())
    }

    /// Whether the pane's child process is still running.
    pub fn is_running(&self) -> bool {
        self.session.is_running()
    }

    /// Liveness for the reaper's periodic pass — the reader flag plus the OS
    /// child handle. On Windows ConPTY the reader never observes EOF after
    /// the child exits, so [`Self::is_running`] alone would leave an exited
    /// pane in the tree forever; see [`PtySession::poll_running`].
    pub fn poll_running(&mut self) -> bool {
        self.session.poll_running()
    }

    /// Whether the pane's output has ended and the child's exit status is
    /// not readable yet: the reaper asks again shortly
    /// ([`par_term_emu_core::pty_session::PtySession::exit_status_pending`]).
    pub fn exit_status_pending(&mut self) -> bool {
        self.session.exit_status_pending()
    }

    /// The pid of a program that still runs although the pane counts as
    /// dead: it closed its terminal (the liveness pass's backstop).
    pub(crate) fn running_after_death(&mut self) -> Option<u32> {
        if matches!(self.session.try_wait(), Ok(None)) {
            self.session.child_pid()
        } else {
            None
        }
    }

    /// Whether a liveness pass has observed this pane's process dead.
    /// A dead pane is held (remain-on-exit): its frozen screen stays in
    /// the tree until `respawn-pane` restarts it or `kill-pane` removes
    /// it.
    pub fn dead(&self) -> bool {
        self.dead
    }

    /// Record the death this pane's process has already been observed to
    /// reach ([`Self::poll_running`] returned false), capturing the exit
    /// code while the child handle can still be asked. An earlier reap
    /// serves its recorded code (SEC-125). Best-effort: a code the OS
    /// could not report records `None`.
    pub fn mark_dead(&mut self) {
        let code = self.session.try_wait().ok().flatten();
        self.mark_dead_with_code(code);
    }

    /// Clear the held-dead flag on a process-free fixture pane, so a test
    /// about report handling can report on a pane the dead-pane factory
    /// made (hook reports refuse a dead pane).
    #[cfg(test)]
    pub(crate) fn revive_for_test(&mut self) {
        self.dead = false;
    }

    /// Record a death with an already-known exit code, without asking the
    /// OS child handle. The restore path's seam (ARC-114): a pane persisted
    /// held-dead comes back with no process, so [`Self::mark_dead`] would
    /// read no handle and clobber the persisted code with `None`.
    pub fn mark_dead_with_code(&mut self, exit_code: Option<i32>) {
        self.dead = true;
        self.exit_code = exit_code;
    }

    /// How long ago this pane's process was spawned.
    pub fn age(&self) -> std::time::Duration {
        self.spawned_at.elapsed()
    }

    /// The exit code captured at [`Self::mark_dead`] — `None` before the
    /// death was observed or when the code was unreadable.
    pub fn exit_code(&self) -> Option<i32> {
        self.exit_code
    }

    /// The pane's child process id, if it has been spawned.
    pub fn child_pid(&self) -> Option<u32> {
        self.session.child_pid()
    }

    /// Whether the child still has no exit to observe. [`Self::kill`] bounds
    /// its own wait, so it can return with the child not yet reaped.
    pub(crate) fn exit_unseen(&mut self) -> bool {
        matches!(self.session.try_wait(), Ok(None))
    }

    /// Terminate the pane's child process. Its output stops forwarding
    /// first, so a SIGHUP handler's parting bytes never reach the sink.
    pub fn kill(&mut self) -> Result<(), MuxError> {
        self.detach_output();
        // Named before the kill, and only for a child not yet reaped: a
        // reaped one's id may already belong to another process.
        #[cfg(unix)]
        let group = matches!(self.session.try_wait(), Ok(None))
            .then(|| self.session.child_pid())
            .flatten();
        self.session.kill().map_err(MuxError::from)?;
        #[cfg(unix)]
        if let Some(group) = group {
            kill_group(group);
        }
        Ok(())
    }
}

/// SIGKILL what is left of a killed pane's process group after a short
/// grace. The pane's child is often a shell around the command, and the kill
/// reaches the shell alone. A job an interactive shell put in a group of its
/// own is not touched.
#[cfg(unix)]
fn kill_group(leader: u32) {
    let Some(group) = libc::pid_t::try_from(leader).ok().filter(|&id| id > 1) else {
        return;
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
    // SAFETY: signal 0 only asks whether the group has a member.
    while unsafe { libc::killpg(group, 0) } == 0 {
        if std::time::Instant::now() >= deadline {
            // SAFETY: `group` is the pane child's own group, id above 1.
            unsafe { libc::killpg(group, libc::SIGKILL) };
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Where a new pane lands: the identity and environment its spawn inherits.
///
/// The tree builds one per spawn from the session and window the pane is
/// created in. [`Default`] is a pane outside any session (tests, embedders
/// driving a factory directly): no identity vars, no session environment,
/// no per-spawn cwd, no output sink.
#[derive(Debug, Clone, Copy, Default)]
pub struct SpawnContext<'a> {
    /// The owning session's id and name, exported as `PAR_MUX_SESSION_ID`
    /// and `PAR_MUX_SESSION`.
    pub session: Option<(SessionId, &'a str)>,
    /// The owning window, exported as `PAR_MUX_WINDOW_ID`.
    pub window: Option<WindowId>,
    /// The session's environment (`set-environment`, `new-session -e`),
    /// applied on top of the daemon's own environment.
    pub env: Option<&'a BTreeMap<String, String>>,
    /// The spawn's working directory — the per-pane override a restore
    /// hands the factory so a pane re-lands where it left off. Wins over
    /// [`ShellPaneFactory::cwd`] (the daemon-wide default); `None` keeps
    /// the factory's value.
    pub cwd: Option<&'a std::path::Path>,
    /// The pane's output sink, installed on the PTY before the child
    /// spawns so the first bytes it prints are forwarded. Factories that
    /// build their own `PtySession` must do the same, or they lose the
    /// first output (the dispatcher re-installs it after the spawn).
    pub output: Option<&'a OutputSink>,
    /// Content the pane's terminal holds before its child starts, so that
    /// nothing the child prints is written over. Factories that build their
    /// own `PtySession` apply it before the spawn; a caller sees an unapplied
    /// one by its closure never having run.
    pub seed: Option<TerminalSeed<'a>>,
}

/// [`SpawnContext::seed`]: fills a new pane's terminal. The second argument is
/// the scrollback depth the daemon's budget granted the pane, `None` when no
/// budget issued one.
#[derive(Clone, Copy)]
pub struct TerminalSeed<'a>(
    pub &'a dyn Fn(&mut par_term_emu_core::terminal::Terminal, Option<usize>),
);

impl std::fmt::Debug for TerminalSeed<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TerminalSeed(..)")
    }
}

/// Creates panes on demand — extension seam S1.
///
/// Mirrors the streaming crate's `SessionFactory` deliberately. An agent layer
/// later ships an implementation that spawns an agent CLI, seeds the child
/// environment, and tags [`MuxPane::metadata`], with no change to this trait
/// or to the server that calls it.
pub trait PaneFactory: Send + Sync {
    /// Create a pane, spawning its process.
    fn create_pane(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        command: Option<&str>,
        context: &SpawnContext<'_>,
    ) -> Result<MuxPane, MuxError>;

    /// Create a pane from STRUCTURED argv — the restore path's agent-resume
    /// seam. Windows cannot carry an argv through a cmd.exe string
    /// re-parse (the spawn layer quotes for CreateProcess, which cmd then
    /// re-tokenizes with its own rules), so implementors that can spawn
    /// argv without a shell should override. The default renders through
    /// `agent_resume::render_surviving` into the string path — exact on
    /// POSIX `sh`, and the historical behavior every factory shipped with.
    fn create_argv_pane(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        argv: &[String],
        context: &SpawnContext<'_>,
    ) -> Result<MuxPane, MuxError> {
        if argv.is_empty() {
            return self.create_pane(id, cols, rows, None, context);
        }
        self.create_pane(id, cols, rows, Some(&render_surviving(argv)), context)
    }

    /// Create a pane that is born held-dead (ARC-114): no process is
    /// spawned. The restore path's seam for a pane persisted as dead, whose
    /// frozen screen is re-hung afterwards and whose `respawn-pane` later
    /// starts a process in place. No default implementation: a
    /// [`MuxPane`] always owns a session, which only a factory knows how
    /// to build.
    fn create_dead_pane(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        command: Option<&str>,
        exit_code: Option<i32>,
    ) -> Result<MuxPane, MuxError>;
}

/// The default factory: spawns the user's shell, or an explicit command.
#[derive(Debug, Default)]
pub struct ShellPaneFactory {
    /// Working directory for new panes; the process default when `None`.
    pub cwd: Option<std::path::PathBuf>,
    /// Control-socket path exported as `PAR_MUX_SOCKET` (with
    /// `PAR_MUX_ENV=1`) so hook scripts running inside a pane can report
    /// agent state back to this server — the Phase 5 env contract.
    /// `None` (tests, embedders without a socket) seeds nothing.
    pub socket_path: Option<String>,
    /// The daemon executable, exported as `PAR_MUX_BIN` so a pane script can
    /// run client mode (`$PAR_MUX_BIN --socket "$PAR_MUX_SOCKET" --cmd …`)
    /// without `par-mux` on `PATH`. Set by the binary: in library code
    /// `current_exe()` would name whatever process embeds the server.
    pub bin_path: Option<String>,
    /// ENH-039: when set, each pane gets its own hook-only socket endpoint
    /// beside the control socket, and `PAR_MUX_SOCKET` names THAT instead
    /// of the full control socket — a pane's child processes can report
    /// their agent state but cannot drive other panes or the server. The
    /// default stays `None` (mode off): the in-pane full-socket fallback is
    /// a core feature; see docs/MUX.md for the trade and the default-flip
    /// gate.
    pub pane_endpoint_tx: Option<crate::mux::server::PaneEndpointTx>,
    /// With `pane_endpoint_tx`: also export `PAR_MUX_CONTROL_SOCKET`
    /// (naming the full control socket) in every pane, so an agent-driven
    /// pane can opt back into full control. Independently granted per
    /// session by `PAR_MUX_CONTROL=1` in the session's environment.
    pub expose_control_socket: bool,
    /// ENH-045: run pane terminals with xterm-style resize reflow — a
    /// resize rewraps grid and scrollback by xterm.js's algorithm instead
    /// of the default visible-screen-only reflow. Off by default: a
    /// streaming consumer that mirrors pane bytes must enable the SAME
    /// mode on its own terminal or its grid diverges on every resize, so
    /// the daemon advertises the mode (pane-info's `reflow=` token) and
    /// consumers gate on it.
    pub xterm_resize_reflow: bool,
    /// The pane command when the client gave none; unset spawns the
    /// user's shell. Tests pin a quiet child (`sleep`) so the spawned
    /// shell's own startup output cannot race synthetic pane writes.
    pub default_command: Option<String>,
    /// Scrollback lines each new pane asks for; [`DEFAULT_SCROLLBACK`] when
    /// `None` (`[daemon] scrollback-lines`).
    pub scrollback_lines: Option<usize>,
    /// The daemon-wide scrollback budget new panes draw from; `None` leaves
    /// every pane at its full request (`[daemon] scrollback-budget-cells`).
    pub scrollback_budget: Option<Arc<ScrollbackBudget>>,
}

impl ShellPaneFactory {
    /// A PTY session carrying the spawn's cwd and env contract — the shared
    /// front half of every spawn path (shell command, structured argv,
    /// default shell), with the scrollback allowance it was built under.
    fn configured_session(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        context: &SpawnContext<'_>,
        pane_socket: Option<&str>,
    ) -> (PtySession, ScrollbackGrant) {
        let want = self.scrollback_lines.unwrap_or(DEFAULT_SCROLLBACK);
        let grant = match &self.scrollback_budget {
            Some(budget) => budget.reserve(cols as usize, want),
            None => ScrollbackGrant {
                lines: want,
                held: None,
            },
        };
        let mut session = PtySession::new(cols as usize, rows as usize, grant.lines());
        // A pane's exit is an event for the daemon, not something its
        // cadence worker finds on a later pass: the callback wakes that
        // worker, which reaps the pane at once (IMP-004).
        session.set_exit_callback(Arc::new(crate::mux::server::note_pane_exit));
        if self.xterm_resize_reflow {
            session.set_xterm_resize(true);
        }
        // Audit SEC-005 flipped the library default to refuse OSC 7; the
        // multiplexer opts back in: pane cwd persistence, respawn targeting,
        // and the streamer's remote-cwd marker are built on it, and every
        // consumer of the report is host-gated downstream
        // (`shell_integration::osc7_host_is_local`, SEC-115 probe
        // separation). A random library embedder keeps the safe default.
        session.terminal().write().set_accept_osc7(true);

        // The per-spawn cwd (a restore re-landing a pane where it left off)
        // outranks the factory-wide default.
        // A directory that is gone is skipped: the PTY layer refuses it, and
        // the spawn (a restore, a respawn) must not be lost to that.
        let cwd = context
            .cwd
            .filter(|dir| dir.is_dir())
            .or_else(|| self.cwd.as_deref().filter(|dir| dir.is_dir()));
        if let Some(cwd) = cwd {
            session.set_cwd(cwd);
        }
        // The pane id is exported so hooks running inside the pane can identify
        // themselves back to the server — the mechanism seam S1's agent layer
        // relies on. The socket path and gate variable complete herdr's env
        // contract (`HERDR_ENV`/`HERDR_SOCKET_PATH`, renamed): a ported hook
        // script checks all three before reporting.
        // Session env first: the command builder applies vars in order, so
        // the PAR_MUX_* identity set after it cannot be overridden by a
        // client's set-environment.
        // PAR_MUX_CONTROL=1 in the session's env grants the pane the full
        // control socket even in endpoint mode (ENH-039); read before the
        // loop below consumes the iterator.
        let session_granted = context
            .env
            .into_iter()
            .flatten()
            .any(|(name, value)| name == "PAR_MUX_CONTROL" && value == "1");
        for (name, value) in context.env.into_iter().flatten() {
            session.set_env(name, value);
        }
        session.set_env("PAR_MUX_PANE_ID", &id.to_string());
        // The contract marker is unconditional: it only names this process a
        // par-mux pane (hooks and host shell profiles key on it) and carries
        // no privilege — every pane a factory spawns is marked, fixture
        // panes included. Only the socket variables below are gated on the
        // factory's socket path.
        session.set_env("PAR_MUX_ENV", "1");
        if let Some(control) = &self.socket_path {
            match pane_socket {
                // Endpoint mode, endpoint bound: PAR_MUX_SOCKET names the
                // pane's OWN hook-only socket (ENH-039). The full socket is
                // exported as PAR_MUX_CONTROL_SOCKET only when opted in —
                // the factory flag, or PAR_MUX_CONTROL=1 in the session env.
                Some(pane_sock) => {
                    session.set_env("PAR_MUX_SOCKET", pane_sock);
                    if self.expose_control_socket || session_granted {
                        session.set_env("PAR_MUX_CONTROL_SOCKET", control);
                    }
                }
                // Endpoint mode but no endpoint bound for this pane (the
                // per-daemon cap, or the path over the platform
                // socket-address limit): NO socket is exported — least
                // privilege does not fall back to the full control socket.
                None if self.pane_endpoint_tx.is_some() => {}
                // Endpoints off: the full-socket contract, byte-identical
                // to the pre-ENH-039 behavior.
                None => {
                    session.set_env("PAR_MUX_SOCKET", control);
                }
            }
        }
        // Fixed at spawn, as tmux's TMUX/TMUX_PANE are: a later
        // rename-session or cross-window swap-pane leaves these stale. The
        // ids stay valid; the name is advisory.
        if let Some((session_id, name)) = context.session {
            session.set_env("PAR_MUX_SESSION_ID", &session_id.to_string());
            session.set_env("PAR_MUX_SESSION", name);
        }
        if let Some(window) = context.window {
            session.set_env("PAR_MUX_WINDOW_ID", &window.to_string());
        }
        if let Some(bin) = &self.bin_path {
            session.set_env("PAR_MUX_BIN", bin);
        }
        // Viewers of a pane with graphics off are not sent image data.
        session.set_strip_undisplayed_images(true);
        // Before the spawn: the reader thread reads this slot from its
        // first read(), so no output can precede the sink.
        if let Some(OutputSink(sink)) = context.output {
            session.set_output_callback_with_damage(Arc::clone(sink));
        }
        if let Some(TerminalSeed(seed)) = context.seed {
            let granted = grant.is_budgeted().then(|| grant.lines());
            session.with_terminal_mut(|terminal| seed(terminal, granted));
        }
        (session, grant)
    }

    /// Bind this pane's hook-only endpoint (ENH-039) when endpoint mode is
    /// on, or share the one a pane of this id holds. `None` = mode off
    /// (silent), or the bind failed — the per-daemon
    /// cap, or the path over the platform socket-address limit — which is
    /// logged once here; either way the pane's env contract exports no
    /// socket rather than falling back to the full control socket.
    fn bind_pane_endpoint(&self, id: PaneId) -> Option<Arc<crate::mux::server::PaneEndpoint>> {
        let control = self.socket_path.as_deref()?;
        let tx = self.pane_endpoint_tx.as_ref()?;
        match tx.endpoint(std::path::Path::new(control), id) {
            Ok(endpoint) => Some(endpoint),
            Err(err) => {
                log::warn!(
                    "par-mux: no hook-only endpoint for {id} ({err}); exporting no PAR_MUX_SOCKET"
                );
                None
            }
        }
    }

    /// The body of both command spawn paths: `command` (else the factory's
    /// default command) through `shell`, or the user's shell without one.
    fn spawn_through(
        &self,
        shell: &str,
        id: PaneId,
        (cols, rows): (u16, u16),
        command: Option<&str>,
        context: &SpawnContext<'_>,
    ) -> Result<MuxPane, MuxError> {
        // PT-020: a pane the table cannot afford is refused with the named
        // contract before any descriptor is spent — the accept loop keeps
        // its reserve, and `--stop` keeps working under a low limit.
        #[cfg(unix)]
        crate::mux::fd_reserve::admit_pane()?;
        let endpoint = self.bind_pane_endpoint(id);
        let pane_socket = endpoint.as_ref().map(|e| e.socket_path_string());
        let (mut session, grant) =
            self.configured_session(id, cols, rows, context, pane_socket.as_deref());

        let spawned = match command.or(self.default_command.as_deref()) {
            Some(cmd) => {
                // POSIX shells take `-c <cmd>`; cmd.exe takes `/C <cmd>` —
                // with `-c` it ignores the flag and drops to an interactive
                // prompt, so the pane's command never runs on Windows.
                #[cfg(windows)]
                let run_flag = "/C";
                #[cfg(not(windows))]
                let run_flag = "-c";
                session.spawn(shell, &[run_flag, cmd])
            }
            None => session.spawn_shell(),
        };
        spawned?;

        let mut created = Self::finish_pane(
            id,
            session,
            grant,
            command
                .or(self.default_command.as_deref())
                .map(str::to_string),
            endpoint,
        );
        // The spawn cwd is the persistence floor: recorded before the
        // child exists, so a capture that can read neither OSC 7 nor the
        // child's live cwd still names a directory (card 01a17f7511).
        created.set_spawn_cwd(context.cwd.filter(|dir| dir.is_dir()));
        Ok(created)
    }

    /// The shared back half: wrap a spawned session as a pane.
    fn finish_pane(
        id: PaneId,
        session: PtySession,
        grant: ScrollbackGrant,
        spawn_command: Option<String>,
        pane_endpoint: Option<Arc<crate::mux::server::PaneEndpoint>>,
    ) -> MuxPane {
        // Client mirrors rebuild their grid from the raw PTY bytes forwarded
        // over %output — this terminal's read of a kitty t=t temp file must
        // not delete it, or the mirrors' later read finds nothing. The
        // client that renders the graphic deletes it. The file-media gate
        // (SEC-101) lives in the *client's* terminal state: the daemon's
        // read only passes for a spec-named file under a temp root, and
        // the rendering client's delete re-checks the same gate.
        session.terminal().write().set_retain_kitty_temp_files(true);
        // Windows: the reader never reports the exit, so a wait on the
        // process does. A pane never spawned has no process to wait on.
        #[cfg(windows)]
        let exit_wait = match session.child_process_handle() {
            None => None,
            Some(handle) => crate::mux::pane::exit_wait::ExitWait::new(
                handle,
                Arc::new(crate::mux::server::note_pane_exit),
            )
            .or_else(|| {
                log::warn!("par-mux: no exit wait for {id}; the reaper's backstop finds its exit");
                None
            }),
        };
        static NEXT_INSTANCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        MuxPane {
            id,
            instance: NEXT_INSTANCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            unrestored: None,
            resumed_agent: false,
            kept_resume: Default::default(),
            #[cfg(windows)]
            exit_wait,
            session,
            spawn_command,
            spawn_cwd: None,
            user_title: None,
            border_color: None,
            restore_start_command: false,
            dead: false,
            exit_code: None,
            spawned_at: std::time::Instant::now(),
            metadata: HashMap::new(),
            telemetry: None,
            host_telemetry: None,
            seq_by_source: HashMap::new(),
            agent_activity: 0,
            last_report_at: 0,
            last_client_input_at: 0,
            last_viewed_at: 0,
            progress: crate::mux::progress::AgentProgress::default(),
            matched_agent: None,
            claimed_process: None,
            snapshot_cache: Arc::new(Mutex::new(None)),
            agent_env: Arc::new(Mutex::new(None)),
            pane_endpoint,
            _scrollback_grant: grant,
        }
    }
}

/// `shell` when it reads POSIX command text, else `/bin/sh`.
#[cfg(not(windows))]
fn posix_shell(shell: String) -> String {
    let name = std::path::Path::new(&shell)
        .file_name()
        .and_then(|name| name.to_str());
    match name {
        Some("sh" | "bash" | "zsh" | "dash" | "ash" | "ksh" | "mksh") => shell,
        _ => "/bin/sh".to_string(),
    }
}

impl PaneFactory for ShellPaneFactory {
    fn create_pane(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        command: Option<&str>,
        context: &SpawnContext<'_>,
    ) -> Result<MuxPane, MuxError> {
        self.spawn_through(
            &PtySession::get_default_shell(),
            id,
            (cols, rows),
            command,
            context,
        )
    }

    /// The resume text is POSIX (`agent_resume::SURVIVING_TAIL`), so a user
    /// shell that is not (fish refuses the whole line) does not run it. A
    /// POSIX one still does, for the PATH it sets up.
    #[cfg(not(windows))]
    fn create_argv_pane(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        argv: &[String],
        context: &SpawnContext<'_>,
    ) -> Result<MuxPane, MuxError> {
        if argv.is_empty() {
            return self.create_pane(id, cols, rows, None, context);
        }
        self.spawn_through(
            &posix_shell(PtySession::get_default_shell()),
            id,
            (cols, rows),
            Some(&render_surviving(argv)),
            context,
        )
    }

    fn create_dead_pane(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        command: Option<&str>,
        exit_code: Option<i32>,
    ) -> Result<MuxPane, MuxError> {
        // Never spawned: no process, no reader, and no hook-only endpoint
        // (a dead pane has no child to hand one to; `respawn-pane` goes
        // through `create_pane`, which binds it).
        let (session, grant) =
            self.configured_session(id, cols, rows, &SpawnContext::default(), None);
        let mut pane = Self::finish_pane(id, session, grant, command.map(str::to_string), None);
        pane.mark_dead_with_code(exit_code);
        Ok(pane)
    }

    /// Windows: the resume argv spawns without a shell when `argv[0]`
    /// resolves to a PE image, and through a self-deleting cmd bridge for
    /// the npm `.cmd` shims — the transport choice lives in
    /// [`crate::mux::win_resume`]. The recorded `spawn_command` stays the POSIX
    /// rendering: it round-trips identity through persistence and is
    /// never read back for execution.
    #[cfg(windows)]
    fn create_argv_pane(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        argv: &[String],
        context: &SpawnContext<'_>,
    ) -> Result<MuxPane, MuxError> {
        if argv.is_empty() {
            return self.create_pane(id, cols, rows, None, context);
        }
        let endpoint = self.bind_pane_endpoint(id);
        let pane_socket = endpoint.as_ref().map(|e| e.socket_path_string());
        let (mut session, grant) =
            self.configured_session(id, cols, rows, context, pane_socket.as_deref());
        crate::mux::win_resume::spawn_resume_argv(&mut session, argv)?;
        Ok(Self::finish_pane(
            id,
            session,
            grant,
            Some(crate::mux::agent_resume::render_argv(argv)),
            endpoint,
        ))
    }
}

/// The Phase 5 agent layer's factory (seam S1): an agent CLI pane.
///
/// Wraps [`ShellPaneFactory`]'s spawn path — same PTY plumbing, same env
/// contract — and adds the one thing that distinguishes an agent pane:
/// `metadata["agent"]` tagged at spawn, so the pane shows up in the roster
/// (and, in Phase 6, in the persisted layout) without waiting for its first
/// hook report. Embedders and the Phase 6 resume path construct trees with
/// this factory; the daemon's default stays [`ShellPaneFactory`], because an
/// agent pane is just a command pane until a hook claims it. Hook
/// INSTALLATION (writing the agent's own hook config) is out of scope by
/// design.
pub struct AgentPaneFactory {
    /// The agent label recorded as `metadata["agent"]` — what `list-agents`
    /// and `%agent-state-changed` report.
    pub agent: String,
    /// Working directory for new panes; the process default when `None`.
    pub cwd: Option<std::path::PathBuf>,
    /// Control-socket path exported with the hook env contract (see
    /// [`ShellPaneFactory::socket_path`]).
    pub socket_path: Option<String>,
    /// Daemon executable exported as `PAR_MUX_BIN` (see
    /// [`ShellPaneFactory::bin_path`]).
    pub bin_path: Option<String>,
}

impl AgentPaneFactory {
    /// Spawn through a [`ShellPaneFactory`] carrying this factory's cwd,
    /// socket and bin path, then tag the pane's agent identity — the body
    /// both spawn paths share (QA-214).
    fn spawn_tagged(
        &self,
        spawn: impl FnOnce(&ShellPaneFactory) -> Result<MuxPane, MuxError>,
    ) -> Result<MuxPane, MuxError> {
        let shell = ShellPaneFactory {
            cwd: self.cwd.clone(),
            socket_path: self.socket_path.clone(),
            bin_path: self.bin_path.clone(),
            ..Default::default()
        };
        let mut pane = spawn(&shell)?;
        pane.set_metadata("agent", &self.agent);
        Ok(pane)
    }
}

impl PaneFactory for AgentPaneFactory {
    fn create_pane(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        command: Option<&str>,
        context: &SpawnContext<'_>,
    ) -> Result<MuxPane, MuxError> {
        self.spawn_tagged(|shell| shell.create_pane(id, cols, rows, command, context))
    }

    fn create_dead_pane(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        command: Option<&str>,
        exit_code: Option<i32>,
    ) -> Result<MuxPane, MuxError> {
        self.spawn_tagged(|shell| shell.create_dead_pane(id, cols, rows, command, exit_code))
    }

    /// Delegates to [`ShellPaneFactory`]'s argv path so a Windows resume
    /// keeps the shell-free transport, then tags the agent identity the
    /// same way [`AgentPaneFactory::create_pane`] does.
    fn create_argv_pane(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        argv: &[String],
        context: &SpawnContext<'_>,
    ) -> Result<MuxPane, MuxError> {
        self.spawn_tagged(|shell| shell.create_argv_pane(id, cols, rows, argv, context))
    }
}

/// A factory recording the [`SpawnContext`] of every spawn, for tests that
/// assert what each tree path hands the factory.
#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    /// One spawn's context, owned.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) struct RecordedSpawn {
        pub pane: PaneId,
        pub session: Option<(SessionId, String)>,
        pub window: Option<WindowId>,
        pub env: BTreeMap<String, String>,
        pub cwd: Option<std::path::PathBuf>,
    }

    /// Records each spawn's context, then spawns a bounded sleeper.
    #[derive(Clone, Default)]
    pub(crate) struct ContextRecordingFactory {
        pub spawns: Arc<Mutex<Vec<RecordedSpawn>>>,
    }

    impl ContextRecordingFactory {
        pub(crate) fn spawn_of(&self, pane: PaneId) -> RecordedSpawn {
            self.spawns
                .lock()
                .iter()
                .find(|s| s.pane == pane)
                .cloned()
                .unwrap_or_else(|| panic!("no spawn recorded for {pane}"))
        }
    }

    impl PaneFactory for ContextRecordingFactory {
        fn create_pane(
            &self,
            id: PaneId,
            cols: u16,
            rows: u16,
            _command: Option<&str>,
            context: &SpawnContext<'_>,
        ) -> Result<MuxPane, MuxError> {
            self.spawns.lock().push(RecordedSpawn {
                pane: id,
                session: context.session.map(|(id, name)| (id, name.to_string())),
                window: context.window,
                env: context.env.cloned().unwrap_or_default(),
                cwd: context.cwd.map(std::path::Path::to_path_buf),
            });
            ShellPaneFactory::default().create_pane(id, cols, rows, Some("sleep 60"), context)
        }

        fn create_dead_pane(
            &self,
            id: PaneId,
            cols: u16,
            rows: u16,
            command: Option<&str>,
            exit_code: Option<i32>,
        ) -> Result<MuxPane, MuxError> {
            ShellPaneFactory::default().create_dead_pane(id, cols, rows, command, exit_code)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_factory_creates_a_running_pane() {
        let factory = ShellPaneFactory::default();
        let pane = factory
            .create_pane(PaneId(0), 80, 24, None, &SpawnContext::default())
            .expect("shell pane should spawn");
        assert_eq!(pane.id(), PaneId(0));
        assert!(
            pane.is_running(),
            "a freshly spawned shell should be running"
        );
        assert!(pane.child_pid().is_some(), "a spawned pane has a child pid");
    }

    /// r4-daemon-12: only a POSIX shell reads the resume text.
    #[cfg(not(windows))]
    #[test]
    fn only_a_posix_shell_runs_the_resume_text() {
        for shell in ["/bin/bash", "/usr/bin/zsh", "/bin/sh", "/bin/dash"] {
            assert_eq!(posix_shell(shell.to_string()), shell);
        }
        for shell in ["/usr/bin/fish", "/usr/local/bin/nu", "/bin/tcsh"] {
            assert_eq!(posix_shell(shell.to_string()), "/bin/sh");
        }
    }

    #[test]
    fn factory_honors_an_explicit_command() {
        let factory = ShellPaneFactory::default();
        let pane = factory
            .create_pane(
                PaneId(1),
                80,
                24,
                Some("echo par-mux"),
                &SpawnContext::default(),
            )
            .expect("command pane should spawn");
        assert!(pane.child_pid().is_some());
    }

    #[test]
    fn agent_factory_tags_the_agent_at_spawn() {
        let factory = AgentPaneFactory {
            agent: "kimi".to_string(),
            cwd: None,
            socket_path: None,
            bin_path: None,
        };
        let pane = factory
            .create_pane(
                PaneId(5),
                80,
                24,
                Some("sleep 30"),
                &SpawnContext::default(),
            )
            .expect("agent pane should spawn");
        assert!(pane.is_running(), "the agent CLI pane runs");
        assert!(pane.child_pid().is_some(), "it has a child pid");
        assert_eq!(
            pane.metadata().get("agent").map(String::as_str),
            Some("kimi"),
            "metadata[agent] is tagged at spawn (seam S1)"
        );
    }

    #[test]
    fn agent_factory_seeds_the_hook_env_contract() {
        // Nothing ever binds or writes to this path — the pane only echoes
        // it back via $PAR_MUX_SOCKET — but a `process::id()`-derived path
        // in the shared temp dir still repeats once the OS recycles a pid,
        // so a `TempDir` keeps this consistent with the sibling fixtures.
        let dir = tempfile::Builder::new()
            .prefix("par-mux-agent-env-")
            .tempdir()
            .expect("create temp dir for socket path");
        let socket = dir.path().join("socket").display().to_string();
        let factory = AgentPaneFactory {
            agent: "kimi".to_string(),
            cwd: None,
            socket_path: Some(socket.clone()),
            bin_path: None,
        };
        // Variable expansion syntax is the shell's: $VAR under POSIX sh,
        // %VAR% under cmd.exe (the pane command runs via the platform's
        // default shell — see ShellPaneFactory::create_pane).
        #[cfg(windows)]
        let echo_env = "echo AGENV=%PAR_MUX_ENV%/%PAR_MUX_PANE_ID%/%PAR_MUX_SOCKET%";
        #[cfg(not(windows))]
        let echo_env = "echo AGENV=$PAR_MUX_ENV/$PAR_MUX_PANE_ID/$PAR_MUX_SOCKET";
        let mut pane = factory
            .create_pane(PaneId(6), 80, 24, Some(echo_env), &SpawnContext::default())
            .expect("agent pane should spawn");

        // Collect the pane's output until the env line lands — the child
        // sees the contract, which is what a ported hook script keys on.
        let seen: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        pane.on_output(move |bytes: &[u8]| sink.lock().extend_from_slice(bytes));

        let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
        loop {
            let text = String::from_utf8_lossy(&seen.lock().clone()).to_string();
            if text.contains(&format!("AGENV=1/%6/{socket}")) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "child never saw the env contract; output so far: {text}"
            );
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }

    #[test]
    fn spawn_context_cwd_reaches_the_child_process() {
        let dir = tempfile::tempdir().unwrap();
        let factory = ShellPaneFactory::default();
        let context = SpawnContext {
            cwd: Some(dir.path()),
            ..SpawnContext::default()
        };
        // `pwd` under the POSIX shell, bare `cd` under cmd.exe (the spawn
        // wraps pane commands in `cmd.exe /C` on Windows) — each prints the
        // child's cwd, proving the context directory reached the process.
        // cmd.exe may print that path through a junction (C:\WINDOWS\TEMP
        // resolving to C:\Windows\SystemTemp) and with its own casing, so
        // the WITNESS is the tempdir's unique random leaf, not the full
        // string: the probe prints only the cwd, and no other directory
        // carries this run's leaf name.
        #[cfg(unix)]
        let probe = "pwd";
        #[cfg(windows)]
        let probe = "cd";
        let leaf = dir
            .path()
            .file_name()
            .expect("tempdir path has a leaf")
            .to_string_lossy()
            .to_string();
        let mut pane = factory
            .create_pane(PaneId(11), 80, 24, Some(probe), &context)
            .expect("pane should spawn");
        let seen: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        pane.on_output(move |bytes: &[u8]| sink.lock().extend_from_slice(bytes));

        let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
        loop {
            let text = String::from_utf8_lossy(&seen.lock().clone()).to_string();
            if text.contains(&leaf) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "child never ran in the context cwd ({leaf}); probe said: {text}"
            );
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }

    /// A spawn cwd that no longer exists falls back to the factory's
    /// directory instead of reaching the PTY layer, which refuses it.
    #[test]
    fn a_deleted_spawn_cwd_falls_back_to_the_factory_directory() {
        let fallback = tempfile::tempdir().unwrap();
        let deleted = tempfile::tempdir().unwrap().path().to_path_buf();
        let factory = ShellPaneFactory {
            cwd: Some(fallback.path().to_path_buf()),
            ..ShellPaneFactory::default()
        };
        let context = SpawnContext {
            cwd: Some(&deleted),
            ..SpawnContext::default()
        };
        #[cfg(unix)]
        let probe = "pwd";
        #[cfg(windows)]
        let probe = "cd";
        let leaf = fallback
            .path()
            .file_name()
            .expect("tempdir path has a leaf")
            .to_string_lossy()
            .to_string();
        let mut pane = factory
            .create_pane(PaneId(12), 80, 24, Some(probe), &context)
            .expect("the pane spawns");
        let seen: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        pane.on_output(move |bytes: &[u8]| sink.lock().extend_from_slice(bytes));
        let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
        while !String::from_utf8_lossy(&seen.lock()).contains(&leaf) {
            assert!(
                std::time::Instant::now() < deadline,
                "child never ran in the fallback ({leaf}): {}",
                String::from_utf8_lossy(&seen.lock())
            );
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }

    /// `respawn-pane -k` in a pane whose directory was deleted gets no cwd,
    /// so the factory default applies.
    #[cfg(unix)]
    #[test]
    fn respawn_cwd_skips_a_deleted_process_directory() {
        let dir = tempfile::tempdir().unwrap();
        let context = SpawnContext {
            cwd: Some(dir.path()),
            ..SpawnContext::default()
        };
        let pane = ShellPaneFactory::default()
            .create_pane(PaneId(13), 80, 24, Some("sleep 20"), &context)
            .expect("the pane spawns");
        let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
        let want = dir.path().canonicalize().unwrap();
        while pane.respawn_cwd().and_then(|d| d.canonicalize().ok()) != Some(want.clone()) {
            assert!(
                std::time::Instant::now() < deadline,
                "child never showed its cwd"
            );
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        std::fs::remove_dir(dir.path()).unwrap();
        assert_eq!(pane.respawn_cwd(), None);
    }

    #[test]
    fn spawn_context_reaches_the_child_environment() {
        let factory = ShellPaneFactory {
            bin_path: Some("/opt/par-mux-bin".to_string()),
            ..ShellPaneFactory::default()
        };
        let context = SpawnContext {
            session: Some((SessionId(4), "work")),
            window: Some(WindowId(7)),
            env: None,
            cwd: None,
            output: None,
            seed: None,
        };
        #[cfg(windows)]
        let echo_env =
            "echo IDENT=%PAR_MUX_SESSION_ID%/%PAR_MUX_SESSION%/%PAR_MUX_WINDOW_ID%/%PAR_MUX_BIN%";
        #[cfg(not(windows))]
        let echo_env =
            "echo IDENT=$PAR_MUX_SESSION_ID/$PAR_MUX_SESSION/$PAR_MUX_WINDOW_ID/$PAR_MUX_BIN";
        let mut pane = factory
            .create_pane(PaneId(10), 80, 24, Some(echo_env), &context)
            .expect("pane should spawn");
        let seen: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        pane.on_output(move |bytes: &[u8]| sink.lock().extend_from_slice(bytes));

        let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
        loop {
            let text = String::from_utf8_lossy(&seen.lock().clone()).to_string();
            if text.contains("IDENT=$4/work/@7//opt/par-mux-bin") {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "child never saw the identity vars; output so far: {text}"
            );
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }

    /// SEC-125: a held (remain-on-exit) pane keeps its frozen screen but
    /// not its reaped child's PID, so `pane-info cmd=`, the host probe,
    /// scrape liveness and respawn's cwd fallback cannot reach a PID the OS
    /// may have handed to another process.
    #[test]
    fn a_held_dead_pane_serves_no_child_pid() {
        let mut pane = ShellPaneFactory::default()
            .create_pane(PaneId(20), 80, 24, Some("exit 3"), &SpawnContext::default())
            .expect("pane should spawn");
        // The reader's EOF can flip `poll_running` before the child is a
        // reapable zombie, so re-run the reaper's step until the code lands.
        let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
        loop {
            if !pane.poll_running() {
                pane.mark_dead();
                if pane.exit_code().is_some() {
                    break;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the pane's child was never reaped"
            );
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(pane.dead());
        assert_eq!(pane.exit_code(), Some(3));
        assert!(pane.child_pid().is_none(), "a reaped PID is not served");
        assert!(pane.persistence_cwd().is_none(), "no OSC 7, no live child");
        assert!(pane.snapshot_capture_parts().probe_cwd().is_none());
        assert!(pane.kill().is_ok(), "killing a held pane signals nothing");
    }

    /// A flood of panes stays inside the budget: the first panes keep their
    /// full request, later ones shrink to what is left (never below the
    /// floor), and the reserved total never exceeds the budget by more than
    /// the floor's worth for the panes that hit it.
    #[test]
    fn the_budget_shrinks_later_panes_and_releases_on_drop() {
        let budget = ScrollbackBudget::new(10_000 * 80 * 2);
        let first = budget.reserve(80, 10_000);
        let second = budget.reserve(80, 10_000);
        assert_eq!(first.lines(), 10_000, "within budget: the full request");
        assert_eq!(second.lines(), 10_000, "the second still fits");
        assert_eq!(budget.used_cells(), 10_000 * 80 * 2);
        let third = budget.reserve(80, 10_000);
        assert_eq!(
            third.lines(),
            MIN_BUDGET_SCROLLBACK,
            "a spent budget leaves the floor, not zero and not the full request"
        );
        drop(first);
        let fourth = budget.reserve(80, 10_000);
        assert_eq!(
            fourth.lines(),
            10_000 - MIN_BUDGET_SCROLLBACK,
            "a dropped pane returns its reservation: what is left is the dropped share minus the floor's"
        );
        drop((second, third, fourth));
        assert_eq!(budget.used_cells(), 0, "every reservation came back");
    }

    /// Control: a zero budget is unlimited, and a request under the floor is
    /// granted as asked.
    #[test]
    fn a_zero_budget_is_unlimited_and_a_small_request_is_kept() {
        let unlimited = ScrollbackBudget::new(0);
        let grants: Vec<_> = (0..50).map(|_| unlimited.reserve(80, 10_000)).collect();
        assert!(grants.iter().all(|g| g.lines() == 10_000));
        let tight = ScrollbackBudget::new(1);
        assert_eq!(
            tight.reserve(80, 50).lines(),
            50,
            "never grant more than asked"
        );
    }

    /// Panes spawned by a factory under a budget report the grant on their
    /// grid and hand it back when they are dropped.
    #[test]
    fn a_factory_pane_draws_its_scrollback_from_the_budget() {
        let budget = Arc::new(ScrollbackBudget::new(80 * 1_500));
        let factory = ShellPaneFactory {
            scrollback_lines: Some(1_000),
            scrollback_budget: Some(Arc::clone(&budget)),
            default_command: Some("sleep 30".to_string()),
            ..Default::default()
        };
        let first = factory
            .create_pane(PaneId(30), 80, 24, None, &SpawnContext::default())
            .expect("first pane");
        let second = factory
            .create_pane(PaneId(31), 80, 24, None, &SpawnContext::default())
            .expect("second pane");
        let depth = |pane: &MuxPane| pane.terminal().read().grid().max_scrollback();
        assert_eq!(depth(&first), 1_000, "the first pane keeps its request");
        assert_eq!(
            depth(&second),
            500,
            "the second pane gets the 500 lines left of a 1 500-line budget"
        );
        assert_eq!(budget.used_cells(), (1_000 + depth(&second)) * 80);
        drop(first);
        drop(second);
        assert_eq!(
            budget.used_cells(),
            0,
            "dropping the panes returns the budget"
        );
    }
}
