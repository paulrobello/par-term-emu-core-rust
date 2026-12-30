//! The reconnect policy shared by the streaming daemon watchers.
//!
//! [`super::RosterWatcher`] and [`super::TreeWatcher`] redial the daemon
//! control socket through one backoff policy: a failed or short-lived
//! connect/fetch/serve cycle doubles the delay toward [`BACKOFF_MAX`], and
//! only a connection that held [`BACKOFF_STABLE`] or longer resets it to
//! [`BACKOFF_INITIAL`].

use crate::mux::client::COMMAND_ONLY_PRELUDE;
use crate::mux::MuxClient;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

/// A watcher's daemon connection, which asks to be sent no pane output:
/// without that the daemon queues every pane's `%output` for it, and evicts
/// it under load. The daemon takes the request only as the connection's
/// first command. One too old to know it refuses, and serves as before.
pub(super) fn connect_watcher(socket: &Path, deadline: Instant) -> io::Result<MuxClient> {
    let mut client = MuxClient::connect_bounded(socket, deadline)?;
    client.send_checked(COMMAND_ONLY_PRELUDE)?;
    Ok(client)
}

/// The first redial delay, and what a stable connection resets it to.
pub(super) const BACKOFF_INITIAL: Duration = Duration::from_millis(100);
/// The cap the cumulative redial delay grows toward.
pub(super) const BACKOFF_MAX: Duration = Duration::from_secs(5);
/// A connection must hold at least this long for its end to reset the
/// redial backoff to [`BACKOFF_INITIAL`]. Anything shorter is a flap: the
/// flap keeps the cumulative (capped) delay instead of redialing at 100ms
/// forever.
pub(super) const BACKOFF_STABLE: Duration = Duration::from_secs(30);

/// The redial delay after one connect/fetch/serve cycle ends: a failed or
/// short-lived cycle grows the cumulative backoff toward [`BACKOFF_MAX`],
/// and only a connection that held [`BACKOFF_STABLE`] or longer resets it
/// to [`BACKOFF_INITIAL`]. Passing the grown value forward is what keeps a
/// connect-then-drop flap from redialing at the initial 100ms forever.
pub(super) fn next_backoff(current: Duration, held: Option<Duration>) -> Duration {
    match held {
        Some(held) if held >= BACKOFF_STABLE => BACKOFF_INITIAL,
        _ => (current * 2).min(BACKOFF_MAX),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A short-lived connection is a flap: the delay grows past the
    /// initial 100ms instead of resetting to it, capping at BACKOFF_MAX.
    #[test]
    fn flap_grows_the_backoff_and_stability_resets_it() {
        assert_eq!(
            next_backoff(BACKOFF_INITIAL, None),
            Duration::from_millis(200)
        );
        assert_eq!(
            next_backoff(Duration::from_secs(4), None),
            BACKOFF_MAX,
            "growth caps at BACKOFF_MAX"
        );
        assert_eq!(next_backoff(BACKOFF_MAX, None), BACKOFF_MAX);
        // A connection that held past BACKOFF_STABLE proves the daemon
        // healthy, and the next redial starts over at the initial delay.
        assert_eq!(
            next_backoff(BACKOFF_MAX, Some(BACKOFF_STABLE)),
            BACKOFF_INITIAL
        );
        // One millisecond under the stability mark still counts as a flap.
        assert_eq!(
            next_backoff(
                BACKOFF_INITIAL,
                Some(BACKOFF_STABLE - Duration::from_millis(1))
            ),
            Duration::from_millis(200)
        );
    }

    /// A watcher's connection is sent no pane output, and still hears of the
    /// changes it watches.
    #[cfg(unix)]
    #[test]
    fn a_watcher_is_sent_notifications_and_no_pane_output() {
        use crate::mux::MuxServer;
        use crate::streaming::mux_factory::test_wait::CEILING;
        use crate::tmux_control::TmuxNotification;

        let dir = tempfile::Builder::new()
            .prefix("par-mux-wat-")
            .tempdir()
            .expect("temp dir");
        let socket = dir.path().join("s");
        let server = MuxServer::bind(&socket).expect("bind");
        let shutdown = server.shutdown_handle();
        std::thread::spawn(move || server.run());
        let mut control = MuxClient::connect(&socket).expect("control client");
        let mut watcher = connect_watcher(&socket, Instant::now() + CEILING).expect("watcher");
        // Its first command registers it for the broadcasts.
        watcher.send_checked("list-workspaces").expect("registered");

        let run = |control: &mut MuxClient, command: &str| {
            let reply = control.send_checked(command).expect(command);
            assert!(reply.ok, "{command}: {:?}", reply.body);
        };
        // Registered too, before anything is there to miss.
        run(&mut control, "list-workspaces");
        // The pane's own command prints: keys typed into a shell that does
        // not read yet can be lost.
        run(
            &mut control,
            "new-session -s w -- sh -c 'echo printed-42; sleep 300'",
        );
        // One marker can be split over two %output lines.
        let mut printed = Vec::new();
        while !printed.windows(10).any(|w| w == b"printed-42") {
            let seen = control
                .notifications()
                .recv_timeout(CEILING)
                .expect("output");
            if let TmuxNotification::Output { data, .. } = seen {
                printed.extend(data);
            }
        }
        // Broadcast after the output, so it arrives behind any copy of it.
        run(&mut control, "new-window -t w -n marker");
        let mut added = 0;
        while added < 2 {
            match watcher.notifications().recv_timeout(CEILING).expect("push") {
                TmuxNotification::WindowAdd { .. } => added += 1,
                TmuxNotification::Output { .. } => panic!("a watcher was sent pane output"),
                _ => {}
            }
        }
        shutdown.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}
