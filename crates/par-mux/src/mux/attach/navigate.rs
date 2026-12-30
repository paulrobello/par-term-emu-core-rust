//! The passthrough `Session`'s focus moves: pane cycling and the
//! window / session / workspace switches, all through the
//! select-then-refresh contract.

use super::*;

impl Session {
    /// prefix o / arrows: select the next pane in the window's layout-leaf
    /// order, then resync — select-then-refresh, so the redraw is the
    /// daemon's authoritative screen.
    pub(super) fn cycle_pane(&mut self) {
        let Ok(reply) = self
            .conn
            .send_checked(&format!("list-panes -t {}", self.window))
        else {
            return;
        };
        if !reply.ok {
            return;
        }
        let panes: Vec<String> = reply
            .body
            .iter()
            .filter_map(|l| l.split_whitespace().next())
            .filter(|p| p.starts_with('%'))
            .map(str::to_string)
            .collect();
        // A shown pane the window no longer lists was killed: any listed
        // one is a move.
        let next = match panes.iter().position(|p| *p == self.pane) {
            Some(current) => (current + 1) % panes.len(),
            None => 0,
        };
        if let Some(pane) = panes.get(next).filter(|pane| **pane != self.pane) {
            self.switch_to_pane(pane);
        }
    }

    /// prefix n/p: move to the next/previous window of the session and
    /// attach to its active pane, select-then-refresh.
    pub(super) fn switch_window(&mut self, direction: i32) {
        let Some(session) = self.session_id.clone() else {
            return;
        };
        // A timed-out resolve (ARC-137's interactive bound) moves nowhere,
        // like a refused one.
        let landing =
            match window_switch_target(&mut self.conn, &session, &self.window, direction > 0) {
                // The window shown here closed: back to the session's own.
                Ok(None) if self.exited.is_some() => session_landing(&mut self.conn, &session),
                other => other,
            };
        if let Ok(Some(landing)) = landing {
            self.land_on(landing);
        }
    }

    /// prefix ( / ): the previous/next session in list-sessions order;
    /// attach to its active window's active pane, select-then-refresh.
    /// The current session counts only while it still owns the shown
    /// window ([`session_switch_target`]).
    pub(super) fn switch_session(&mut self, direction: i32) {
        let current = self.session_id.clone();
        if let Ok(Some(landing)) = session_switch_target(
            &mut self.conn,
            current.as_deref(),
            &self.window,
            direction > 0,
        ) {
            self.land_on(landing);
        }
    }

    /// prefix W / C-w: the next/previous workspace in id order —
    /// `select-workspace -t +N`, then land the view on the workspace's
    /// session (its active window's active pane) through the same
    /// select-then-refresh contract every switch follows. A workspace
    /// with no sessions cannot be landed on: the selection still moves
    /// and the status refresh carries the new active marker.
    pub(super) fn switch_workspace(&mut self, direction: i32) {
        if let Ok(Some(ws_id)) = workspace_switch_target(&mut self.conn, direction > 0) {
            self.land_in_workspace(&ws_id);
        }
    }

    /// After a workspace select, land the pump on the workspace's
    /// session ([`workspace_session`]: the resumed one, else the first
    /// listed) — its active window's active pane. A workspace with no
    /// sessions cannot be landed on — the status refresh carries the
    /// moved active marker instead.
    pub(super) fn land_in_workspace(&mut self, ws_id: &str) {
        match workspace_session(&mut self.conn, ws_id) {
            Ok(WorkspaceLanding::Session(session)) => {
                if let Ok(Some(landing)) = session_landing(&mut self.conn, &session) {
                    self.land_on(landing);
                }
            }
            Ok(WorkspaceLanding::Empty) => {
                self.refresh_status();
                self.draw_status();
            }
            Ok(WorkspaceLanding::Failed) | Err(_) => {}
        }
    }

    /// Land the pump on a resolved [`Landing`]. Local state moves only
    /// once the daemon accepted the landing.
    fn land_on(&mut self, landing: Landing) {
        if !self.land(&landing.window) {
            return;
        }
        self.window = landing.window.clone();
        if let Some(session) = landing.session {
            self.session_id = Some(session);
        }
        self.attach_window_active_pane(&landing.window);
    }

    /// A user-initiated landing on `window`: `switch-client -t <window>`
    /// selects it AND makes its session the daemon's displayed one (the
    /// persisted pointer the next no-target attach and a restore read —
    /// card 01a11bd1), falling back to `select-window` for a daemon
    /// without `switch-client`. Returns whether either landed; callers
    /// mutate local state only on `true`, so a refused landing never
    /// desyncs the view. The render mode's `land_window` follows the same
    /// rule.
    pub(super) fn land(&mut self, window: &str) -> bool {
        let landed =
            |reply: std::io::Result<crate::mux::client::Reply>| reply.is_ok_and(|reply| reply.ok);
        landed(
            self.conn
                .send_checked(&format!("switch-client -t {window}")),
        ) || landed(
            self.conn
                .send_checked(&format!("select-window -t {window}")),
        )
    }

    /// Make `window`'s active pane (its `*` marker in `list-panes -t`) the
    /// pumped pane, select-then-refresh.
    pub(super) fn attach_window_active_pane(&mut self, window: &str) {
        let Ok(reply) = self.conn.send_checked(&format!("list-panes -t {window}")) else {
            return;
        };
        if !reply.ok {
            return;
        }
        if let Ok(pane) = marked_pane(&reply.body, window) {
            self.switch_to_pane(&pane);
        }
    }

    /// Point the pump at `pane`, select it daemon-side, and resync the
    /// redraw (the select-then-refresh contract every switch follows).
    pub(super) fn switch_to_pane(&mut self, pane: &str) {
        if pane != self.pane {
            self.leave_pane(pane);
        }
        self.pane = pane.to_string();
        self.exited = None;
        self.dead_reset = false;
        self.resync();
        // The snapshot refresh carries no exit fact, and this pane's exit
        // may have been announced while another was shown.
        self.read_pane_info();
        self.refresh_status();
        self.draw_status();
    }
}
