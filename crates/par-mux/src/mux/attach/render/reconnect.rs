//! One reconnect-and-requery after the daemon drops the connection (an
//! eviction for falling behind a flood, say): the render client's half of
//! the passthrough pump's `reconnect`.

use super::{EndReason, FlushSink, Modal, PendingWork, StatusInflight, WindowSession};
use crate::mux::attach::conn::AttachConn;
use crate::mux::attach::targets::{cascade_landing, WINDOW_NAMES_QUERY};

/// How long a failed step waits for the reader to report the daemon's end.
const CLOSE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Whether `recv` reports its end within `wait`, queueing what arrives first.
fn closes<T>(
    mut recv: impl FnMut(std::time::Duration) -> Result<T, crossbeam_channel::RecvTimeoutError>,
    queued: &mut std::collections::VecDeque<T>,
    wait: std::time::Duration,
) -> bool {
    let deadline = std::time::Instant::now() + wait;
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match recv(left) {
            Ok(event) => queued.push_back(event),
            Err(err) => return err == crossbeam_channel::RecvTimeoutError::Disconnected,
        }
        // A live daemon that keeps pushing.
        if left.is_zero() {
            return false;
        }
    }
}

/// The name `popup.rs` gives a popup's window.
const POPUP_WINDOW_NAME: &str = "popup";

fn is_popup_window(conn: &mut AttachConn, pane: u32, window: &str) -> bool {
    let mut body = |command: &str| {
        conn.send_checked(command)
            .ok()
            .filter(|reply| reply.ok)
            .map(|reply| reply.body)
    };
    body(&format!("pane-info -t %{pane}")).is_some_and(|rows| {
        rows.first()
            .and_then(|row| crate::mux::ipc::PaneInfoRow::parse(row))
            .is_some_and(|row| row.window == window)
    }) && body(WINDOW_NAMES_QUERY).is_some_and(|rows| {
        rows.iter()
            .any(|row| row.split_once(' ') == Some((window, POPUP_WINDOW_NAME)))
    })
}

impl WindowSession {
    /// Whether the daemon closed `conn`: a synchronous step can fail on a
    /// dead socket before the push drain sees it, and before the reader
    /// thread has seen its end.
    pub(super) fn connection_lost(&mut self, conn: &mut AttachConn) -> bool {
        closes(
            |wait| conn.recv_timeout(wait),
            &mut self.deferred,
            CLOSE_WAIT,
        )
    }

    /// The view's pane and window went while the connection was down: seed
    /// where the exit cascade lands. The end reason when that shows nothing.
    fn seed_survivor(
        &mut self,
        conn: &mut AttachConn,
        sink: &mut dyn FlushSink,
    ) -> Option<EndReason> {
        let session = self.status.session_id.clone();
        let workspace = self.status.session_workspace.clone();
        match cascade_landing(conn, session.as_deref(), workspace.as_deref()) {
            Ok(Some(window)) => match self.seed(conn, Some(&window), sink) {
                Ok(true) => None,
                Ok(false) => Some(EndReason::SessionEnded),
                Err(_) => Some(EndReason::ServerLost),
            },
            // A lost connection answers nothing too.
            Ok(None) if conn.send_checked("list-sessions").is_ok() => {
                Some(EndReason::SessionEnded)
            }
            Ok(None) | Err(_) => Some(EndReason::ServerLost),
        }
    }

    /// Replace `conn` and seed the view again on the focused pane (the
    /// window when the pane is gone, else where the exit cascade lands).
    /// False when the daemon is really gone or too busy to take the connection, `interrupted` ended the wait (a
    /// detach), or there is nothing left to show; the lost connection then
    /// stands.
    pub(super) fn reconnect(
        &mut self,
        conn: &mut AttachConn,
        sink: &mut dyn FlushSink,
        interrupted: &mut dyn FnMut() -> bool,
    ) -> bool {
        let Some(path) = self.modals.socket.clone() else {
            return false;
        };
        let mut fresh = match AttachConn::reconnect(&path, interrupted) {
            Ok(fresh) => fresh,
            Err(err) => {
                if err.kind() == std::io::ErrorKind::Interrupted {
                    self.end_reason = None;
                } else if crate::mux::client::is_not_taken(&err) {
                    self.end_reason = Some(EndReason::DaemonBusy);
                }
                return false;
            }
        };
        self.report_colors(&mut fresh, false);
        *conn = fresh;
        // The new daemon says its own, or nothing.
        self.renderer.set_daemon_cell_px(None);
        let (cols, rows) = crate::mux::attach::conn::terminal_grid();
        let (cw, ch) = self.renderer.cell_px();
        let _ = conn.send_checked(&format!("refresh-client -C {cols}x{rows} -p {cw}x{ch}"));

        // Everything owed, parked or half done belongs to the old
        // connection.
        self.pending_cmds = Default::default();
        self.pending = PendingWork::default();
        self.status_inflight = StatusInflight::new();
        self.deferred.clear();
        self.click_landing = None;
        self.held.clear();
        self.output_fences.clear();
        self.drag = None;
        self.text_drag = None;
        self.tab_drag_from = None;
        self.sidebar_drag = None;
        if matches!(self.modals.current, Modal::Copy(_)) {
            self.leave_copy_mode();
        }
        self.modals.close();
        self.apply_theme();
        // A reconnect closes the popup. A restarted daemon may have given its
        // ids away, so its window is killed only while its pane still names
        // that window and the window is still called as a popup's is.
        if let Some(open) = self.modals.popup.take() {
            if let (Some(window), Some(pane)) = (open.window, open.pane) {
                if is_popup_window(conn, pane, &window) {
                    let _ = conn.send_forget(&format!("kill-window -t {window}"));
                }
            }
        }
        self.renderer.set_popup(None);

        let pane = self.focused_pane();
        let window = self.window.clone();
        self.renderer.invalidate_frame();
        let seeded = [pane, window]
            .iter()
            .filter(|target| !target.is_empty())
            .any(|target| matches!(self.seed(conn, Some(target), sink), Ok(true)));
        let ended = if seeded {
            None
        } else {
            self.seed_survivor(conn, sink)
        };
        self.end_reason = ended;
        if ended.is_none() {
            self.chrome.flash("reconnected to the daemon".to_string());
            self.draw_status_row();
        }
        ended.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::closes;
    use std::time::Duration;

    #[test]
    fn an_end_the_reader_reports_late_is_still_seen() {
        let (tx, rx) = crossbeam_channel::unbounded();
        tx.send(1).expect("send");
        let reader = std::thread::spawn(move || {
            // Past the call below; an earlier end passes too.
            std::thread::sleep(Duration::from_millis(100));
            drop(tx);
        });
        let mut queued = Default::default();
        let wait = Duration::from_secs(60);
        assert!(closes(|left| rx.recv_timeout(left), &mut queued, wait));
        assert_eq!(Vec::from(queued), [1]);
        reader.join().expect("reader");
    }
}
