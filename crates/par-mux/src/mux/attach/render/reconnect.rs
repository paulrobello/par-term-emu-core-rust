//! One reconnect-and-requery after the daemon drops the connection (an
//! eviction for falling behind a flood, say): the render client's half of
//! the passthrough pump's `reconnect`.

use super::{EndReason, FlushSink, Modal, PendingWork, StatusInflight, WindowSession};
use crate::mux::attach::conn::AttachConn;

impl WindowSession {
    /// Whether the daemon closed `conn`: a synchronous step can fail on a
    /// dead socket before the push drain sees it.
    pub(super) fn connection_lost(&mut self, conn: &mut AttachConn) -> bool {
        loop {
            match conn.try_recv() {
                Ok(event) => self.deferred.push_back(event),
                Err(err) => return err == crossbeam_channel::TryRecvError::Disconnected,
            }
        }
    }

    /// Replace `conn` and seed the view again on the focused pane (the
    /// window when the pane is gone). False when the daemon is really gone
    /// or too busy to take the connection, `interrupted` ended the wait (a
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
        // The popup's window is not killed: a restarted daemon may have
        // given its id to another window.
        self.modals.popup = None;
        self.renderer.set_popup(None);

        let pane = self.focused_pane();
        let window = self.window.clone();
        self.renderer.invalidate_frame();
        let seeded = [pane, window]
            .iter()
            .filter(|target| !target.is_empty())
            .any(|target| matches!(self.seed(conn, Some(target), sink), Ok(true)));
        if seeded {
            self.end_reason = None;
            self.chrome.flash("reconnected to the daemon".to_string());
            self.draw_status_row();
        } else {
            self.end_reason = Some(EndReason::ServerLost);
        }
        seeded
    }
}
