//! [`MuxError`]: every failed pane, window, session, and workspace lookup or
//! PTY step, and the message each renders.

use crate::mux::ids::{PaneId, SessionId, WindowId, WorkspaceId};
use par_term_emu_core::pty_error::PtyError;

/// Errors raised while creating or driving a pane, window, or session.
#[derive(Debug)]
pub enum MuxError {
    /// The underlying PTY layer failed.
    Pty(PtyError),
    /// The requested pane does not exist.
    NoSuchPane(PaneId),
    /// The requested window does not exist.
    NoSuchWindow(WindowId),
    /// The requested session does not exist.
    NoSuchSession(SessionId),
    /// A pane name (user title) matched no pane.
    NoSuchPaneNamed(String),
    /// A window name matched no window.
    NoSuchWindowNamed(String),
    /// A session name matched no session.
    NoSuchSessionNamed(String),
    /// A pane name (user title) matched more than one pane; the candidates
    /// are listed so the caller can disambiguate with an id.
    AmbiguousPaneTarget(String, Vec<PaneId>),
    /// A window name matched more than one window.
    AmbiguousWindowTarget(String, Vec<WindowId>),
    /// A session name matched more than one session.
    AmbiguousSessionTarget(String, Vec<SessionId>),
    /// A create or rename asked for a session name another live session
    /// already holds — session names are unique so name targeting stays
    /// unambiguous.
    DuplicateSessionName(String),
    /// The requested workspace does not exist.
    NoSuchWorkspace(WorkspaceId),
    /// A workspace name matched no workspace.
    NoSuchWorkspaceNamed(String),
    /// A workspace name matched more than one workspace.
    AmbiguousWorkspaceTarget(String, Vec<WorkspaceId>),
    /// The two panes are not in the same window, so their positions cannot
    /// be exchanged.
    PanesInDifferentWindows(PaneId, PaneId),
    /// A pane move named the same pane as source and target.
    SamePane(PaneId),
    /// The pane's process is still running — `respawn-pane` without
    /// `-k` refuses to kill it.
    PaneAlive(PaneId),
    /// The two windows are not in the same session, so their positions
    /// cannot be exchanged.
    WindowsInDifferentSessions(WindowId, WindowId),
    /// The pane has no bordering split of the requested orientation to
    /// adjust.
    PaneNotResizable(PaneId),
    /// `kill-workspace` without `-g` on a repo workspace that still has
    /// open linked worktree workspaces (listed).
    GroupCloseRequired(WorkspaceId, Vec<WorkspaceId>),
    /// PT-020: the daemon's file-descriptor reserve is spent — a new pane
    /// would starve the accept loop, so the spawn is refused with the
    /// named contract instead of eating the last descriptors.
    FdReserveSpent,
    /// Splitting at this pane would nest the window's layout deeper than
    /// [`crate::mux::layout::MAX_LAYOUT_DEPTH`].
    LayoutTooDeep(PaneId),
}

impl std::fmt::Display for MuxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MuxError::Pty(err) => write!(f, "pty error: {err}"),
            MuxError::NoSuchPane(id) => write!(f, "no such pane: {id}"),
            MuxError::NoSuchWindow(id) => write!(f, "no such window: {id}"),
            MuxError::NoSuchSession(id) => write!(f, "no such session: {id}"),
            MuxError::NoSuchPaneNamed(name) => write!(f, "no such pane: {name}"),
            MuxError::NoSuchWindowNamed(name) => write!(f, "no such window: {name}"),
            MuxError::NoSuchSessionNamed(name) => write!(f, "no such session: {name}"),
            MuxError::AmbiguousPaneTarget(name, ids) => {
                write!(
                    f,
                    "ambiguous pane target: {name} (matching: {})",
                    join_ids(ids)
                )
            }
            MuxError::AmbiguousWindowTarget(name, ids) => {
                write!(
                    f,
                    "ambiguous window target: {name} (matching: {})",
                    join_ids(ids)
                )
            }
            MuxError::AmbiguousSessionTarget(name, ids) => {
                write!(
                    f,
                    "ambiguous session target: {name} (matching: {})",
                    join_ids(ids)
                )
            }
            MuxError::DuplicateSessionName(name) => write!(f, "duplicate session: {name}"),
            MuxError::NoSuchWorkspace(id) => write!(f, "no such workspace: {id}"),
            MuxError::NoSuchWorkspaceNamed(name) => write!(f, "no such workspace: {name}"),
            MuxError::AmbiguousWorkspaceTarget(name, ids) => {
                write!(
                    f,
                    "ambiguous workspace target: {name} (matching: {})",
                    join_ids(ids)
                )
            }
            MuxError::PanesInDifferentWindows(a, b) => {
                write!(f, "panes {a} and {b} are in different windows")
            }
            MuxError::SamePane(id) => {
                write!(f, "pane {id} cannot be moved onto itself")
            }
            MuxError::PaneAlive(id) => {
                write!(
                    f,
                    "pane {id} is still running; respawn-pane -k kills it first"
                )
            }
            MuxError::WindowsInDifferentSessions(a, b) => {
                write!(f, "windows {a} and {b} are in different sessions")
            }
            MuxError::PaneNotResizable(id) => {
                write!(f, "pane {id} cannot be resized in that direction")
            }
            MuxError::GroupCloseRequired(id, linked) => {
                let linked: Vec<String> = linked.iter().map(ToString::to_string).collect();
                write!(
                    f,
                    "workspace {id} has linked worktree workspaces ({}); use -g to close the group",
                    linked.join(", ")
                )
            }
            MuxError::LayoutTooDeep(id) => {
                write!(
                    f,
                    "pane {id} is already {} splits deep; split another pane, or \
                     rearrange the window with select-layout",
                    crate::mux::layout::MAX_LAYOUT_DEPTH
                )
            }
            MuxError::FdReserveSpent => {
                write!(
                    f,
                    "file descriptor limit reached: close panes to free capacity (the \
                     daemon keeps a small reserve so its accept loop survives)"
                )
            }
        }
    }
}

impl std::error::Error for MuxError {}

/// Comma-separate ids for an ambiguity error's candidate list — each id's
/// own Display carries its sigil, so the message reads `(matching: %0, %2)`.
fn join_ids(ids: &[impl std::fmt::Display]) -> String {
    ids.iter()
        .map(|id| id.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

impl From<PtyError> for MuxError {
    fn from(err: PtyError) -> Self {
        match &err {
            // Admission only probes: a save or a new client can take the
            // descriptors before the spawn does.
            PtyError::ProcessSpawnError(why) if why.contains("Too many open files") => {
                MuxError::FdReserveSpent
            }
            _ => MuxError::Pty(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spawn_that_finds_no_descriptor_names_the_limit() {
        let spawn = |why: &str| MuxError::from(PtyError::ProcessSpawnError(why.into()));
        assert!(matches!(
            spawn("Too many open files (os error 24)"),
            MuxError::FdReserveSpent
        ));
        assert!(matches!(
            spawn("No such file or directory (os error 2)"),
            MuxError::Pty(PtyError::ProcessSpawnError(_))
        ));
    }
}
