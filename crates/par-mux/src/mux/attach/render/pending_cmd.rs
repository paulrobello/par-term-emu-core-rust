//! Reply continuations: write a daemon command now, run the rest of the
//! chord on the pump tick its reply arrives (ENH-049).
//!
//! The daemon serves one connection's lines strictly in order, so a
//! command written after another is applied after it whether or not the
//! first reply was awaited. What this buys is on the client: the pump keeps
//! reading stdin and painting while replies are owed.
//!
//! Input typed behind a navigation (a chord, a picker, prompt or menu
//! commit, a layout load, a click outside the panes) belongs to where that navigation lands, so it waits here until
//! the last reply of the navigation has run. A reply is *owed* when its
//! command was written from such a navigation or from the continuation of
//! an owed reply. Nothing else holds input.

use super::{Modal, WindowSession};
use crate::mux::attach::conn::{AttachConn, INTERACTIVE_TIMEOUT};
use crate::mux::attach::input::Token;
use crate::mux::client::Reply;
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Instant;

/// What runs when a command's reply arrives.
pub(super) type Continuation = Box<dyn FnOnce(&mut WindowSession, &mut AttachConn, Reply)>;

/// Continuations parked by token, awaiting their replies.
#[derive(Default)]
pub(super) struct PendingCommands {
    by_token: HashMap<u64, Continuation>,
    /// The tokens input waits for.
    owed: HashSet<u64>,
    /// Whether a command written now is owed.
    owing: bool,
    /// The input waiting, in the order it was typed.
    pub(super) input: VecDeque<Token>,
    /// When the present wait began.
    since: Option<Instant>,
    /// The wait ran out: the waiting input routes without a new one.
    expired: bool,
    /// Tests have everything the daemon sent arrive between the pump's
    /// first drain and its replies.
    #[cfg(test)]
    pub(super) arrive_before_replies: bool,
    /// Tests raise the wait limit, which a slow machine would otherwise
    /// reach under them.
    #[cfg(test)]
    pub(super) limit: Option<std::time::Duration>,
}

impl PendingCommands {
    /// How long input waits at most.
    fn limit(&self) -> std::time::Duration {
        #[cfg(test)]
        if let Some(limit) = self.limit {
            return limit;
        }
        INTERACTIVE_TIMEOUT
    }
}

impl PendingCommands {
    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.by_token.is_empty()
    }

    /// Whether the reply for `token` is still owed.
    pub(super) fn contains(&self, token: u64) -> bool {
        self.by_token.contains_key(&token)
    }
}

impl WindowSession {
    /// Write `command` now; run `then` on the pump tick its reply arrives.
    /// A `%error` reply reaches `then` as `Reply { ok: false, .. }`. A write
    /// failure drops `then` and flashes the "daemon busy" cue when it was a
    /// timeout (a closed daemon ends the pump through the notification
    /// channel).
    pub(super) fn send_then(
        &mut self,
        conn: &mut AttachConn,
        command: &str,
        then: impl FnOnce(&mut Self, &mut AttachConn, Reply) + 'static,
    ) {
        self.send_then_tracking(conn, command, then);
    }

    /// [`send_then`] that also reports the reply token, so the caller can
    /// suppress work that must not jump ahead of this reply (the roster
    /// click's landing versus its own broadcasts — the follow race the
    /// old nav_landing field covered). `None` on a write failure, where
    /// no reply will ever come.
    pub(super) fn send_then_tracking(
        &mut self,
        conn: &mut AttachConn,
        command: &str,
        then: impl FnOnce(&mut Self, &mut AttachConn, Reply) + 'static,
    ) -> Option<u64> {
        match conn.send_nowait(command) {
            Ok(token) => {
                // A status snapshot only feeds the bar.
                if self.pending_cmds.owing && !command.starts_with("client-snapshot") {
                    self.start_hold();
                    self.pending_cmds.owed.insert(token);
                }
                self.pending_cmds.by_token.insert(token, Box::new(then));
                Some(token)
            }
            Err(err) => {
                self.flash_if_busy(&err);
                None
            }
        }
    }

    /// [`send_then`](Self::send_then) for a command whose `%layout-change`
    /// the input behind it needs. The daemon writes a reply ahead of the
    /// pushes its command causes, so an accepted command is followed by a
    /// second query: its reply has the layout in front of it, and the pump
    /// applies that before it releases the input. `None` on a write failure.
    pub(super) fn send_then_settled(
        &mut self,
        conn: &mut AttachConn,
        command: &str,
        then: impl FnOnce(&mut Self, Reply) + 'static,
    ) -> Option<u64> {
        self.send_then_tracking(conn, command, move |s, c, reply| {
            if reply.ok {
                s.send_then(c, "switch-client", |_, _, _| {});
            }
            then(s, reply);
        })
    }

    /// Pump step 1b: run the continuation of every reply that has arrived,
    /// in arrival order. A continuation may park further ones; those run on
    /// a later call. Returns whether a reply had arrived.
    pub(super) fn dispatch_replies(&mut self, conn: &mut AttachConn) -> bool {
        let replies = conn.poll_replies();
        let arrived = !replies.is_empty();
        for (token, reply) in replies {
            if let Some(then) = self.pending_cmds.by_token.remove(&token) {
                let owed = self.pending_cmds.owed.contains(&token);
                self.with_owing(owed, |s| then(s, conn, reply));
                // Last, so what the continuation wrote is owed before this
                // one is paid. A refusal and a failed write release here.
                self.pending_cmds.owed.remove(&token);
            }
        }
        arrived
    }

    fn with_owing(&mut self, owing: bool, run: impl FnOnce(&mut Self)) {
        let before = self.pending_cmds.owing;
        self.pending_cmds.owing = owing && !self.pending_cmds.expired;
        run(self);
        self.pending_cmds.owing = before;
    }

    /// Run a navigation: input behind it waits for its replies.
    pub(super) fn navigation(&mut self, run: impl FnOnce(&mut Self)) {
        self.with_owing(true, run);
    }

    /// Run a query input need not wait for, from inside a navigation.
    pub(super) fn unowed(&mut self, run: impl FnOnce(&mut Self)) {
        self.with_owing(false, run);
    }

    /// Note when a wait begins, before what causes it is recorded.
    pub(super) fn start_hold(&mut self) {
        if !self.input_held() {
            self.pending_cmds.since = Some(Instant::now());
        }
    }

    /// Whether input must wait: a navigation is unresolved, or a picker
    /// was told to take a row it does not have yet.
    pub(super) fn input_held(&self) -> bool {
        !self.pending_cmds.expired
            && (!self.pending_cmds.owed.is_empty()
                || matches!(&self.modals.current, Modal::Picker(picker) if picker.activate))
    }

    /// Put the unrouted tail of the run being routed ahead of the input
    /// already waiting.
    pub(super) fn hold_rest(&mut self, rest: &[u8]) {
        if !rest.is_empty() {
            self.pending_cmds
                .input
                .push_front(Token::Bytes(rest.to_vec()));
        }
    }

    /// Route the waiting input once nothing holds it, or after
    /// [`INTERACTIVE_TIMEOUT`] in any case: a stopped daemon must not keep
    /// Ctrl-C or detach waiting longer. Returns true on detach.
    pub(super) fn release_held_input(&mut self, conn: &mut AttachConn) -> bool {
        let expired = self.input_held()
            && self
                .pending_cmds
                .since
                .is_some_and(|since| since.elapsed() >= self.pending_cmds.limit());
        if expired {
            self.pending_cmds.expired = true;
            self.pending_cmds.owed.clear();
            if let Modal::Picker(picker) = &mut self.modals.current {
                picker.activate = false;
            }
        }
        let mut detach = false;
        while !detach && !self.input_held() {
            let Some(token) = self.pending_cmds.input.pop_front() else {
                break;
            };
            detach = self.route_token(conn, token) || std::mem::take(&mut self.detach_requested);
        }
        self.pending_cmds.expired = false;
        detach
    }
}
