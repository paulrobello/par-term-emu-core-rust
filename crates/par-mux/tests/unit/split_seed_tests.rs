//! A client seeded in the middle of an escape sequence ends up with the
//! pane's screen. Every consumer replays the seed and then applies the pane's
//! `%output`; some also write their own bytes between the two.

use super::*;
use crate::mux::dispatch::tests::DeadPaneFactory;
use par_term_emu_core::terminal::Terminal;
use par_term_emu_core::tmux_control::{TmuxControlParser, TmuxNotification};

const SEQUENCES: &[&[u8]] = &[
    b"\x1b[31;1mX",
    b"\x1b]0;title\x07X",
    b"\x1bP$qm\x1b\\X",
    b"\x1b_Ga=q,i=1,s=1,v=1;AAAA\x1b\\X",
    b"\x1b[?2026hsync\x1b[?2026lX",
    "é€X".as_bytes(),
    "\x1b[?2026hé€\x1b[?2026lX".as_bytes(),
];

/// The pane's output sink, taking a chunk and its apply stamp.
type Sink = Box<dyn Fn(&[u8], u64)>;

/// The daemon side: a tree with one processless pane, one subscribed
/// connection, and the pane's output sink.
struct Daemon {
    connection: Connection,
    rx: ClientRx,
    tree: Arc<Mutex<MuxTree>>,
    pane: PaneId,
    sink: Sink,
}

fn daemon() -> Daemon {
    daemon_with(None)
}

fn daemon_with(prelude: Option<&str>) -> Daemon {
    let clients: Clients = Arc::default();
    let tree = Arc::new(Mutex::new(MuxTree::new(Box::new(DeadPaneFactory))));
    let epoch: OutputEpoch = Arc::default();
    let (tx, rx) = client_channel();
    let connection = Connection {
        client_id: 1,
        tree: Arc::clone(&tree),
        clients: Arc::clone(&clients),
        persist: None,
        shutdown: None,
        config: None,
        layouts_dir: None,
        tx,
        queued: Arc::default(),
        evicted: Arc::default(),
        replies: Arc::default(),
        registration: Registration {
            done: false,
            announced: false,
            abort: Some(ConnectionAbort::none()),
            live_pane_output: true,
        },
        command_number: 0,
        stream: None,
        #[cfg(unix)]
        poll_input: None,
        #[cfg(not(windows))]
        stream_ended_at: None,
        #[cfg(not(windows))]
        stream_checked_at: std::time::Instant::now(),
        hook_only: false,
        output_epoch: Arc::clone(&epoch),
        peer: None,
        in_flight: None,
        client_fd: None,
    };
    let mut daemon = Daemon {
        connection,
        rx,
        tree,
        pane: PaneId(0),
        sink: Box::new(|_, _| {}),
    };
    if let Some(prelude) = prelude {
        daemon.connection.on_line(prelude.into());
    }
    daemon.connection.on_line("new-session -s split".into());
    let sink = pane_output_sink(&clients, daemon.pane, &epoch);
    daemon.sink = Box::new(move |bytes, stamp| sink(bytes, stamp, stamp, &[]));
    daemon.drain();
    daemon
}

impl Daemon {
    /// Apply to the pane's grid, then fan out, as the reader thread does.
    fn print(&self, bytes: &[u8]) {
        let terminal = {
            let tree = self.tree.lock();
            tree.pane(self.pane).expect("pane").terminal()
        };
        terminal.write().process(bytes);
        // A dead pane's apply counter stays 0; the chunk is newer than any
        // seed.
        (self.sink)(bytes, 1);
    }

    fn drain(&self) -> Vec<TmuxNotification> {
        let mut parser = TmuxControlParser::new(true);
        let mut wire = String::new();
        while let Ok(item) = self.rx.try_recv() {
            wire.push_str(&item);
        }
        parser.parse(wire.as_bytes())
    }

    /// Save layouts in `dir`, and restore this fixture's dead panes from
    /// them.
    fn keep_dead_panes(&mut self, dir: &std::path::Path) {
        self.connection.layouts_dir = Some(dir.to_path_buf());
        let config = crate::mux::config::EffectiveConfig {
            remain_on_exit: true,
            exit_action: crate::mux::config::ExitAction::Hold,
            ..Default::default()
        };
        self.connection.config = Some(Arc::new(Mutex::new(config)));
    }

    fn breaks(&self) -> u64 {
        self.connection.output_epoch.breaks(self.pane)
    }

    fn owe(&self, breaks: u64, after: u64) {
        self.connection.output_epoch.owe(
            &self.connection.clients.lock(),
            self.connection.client_id,
            self.pane,
            breaks,
            after,
            b"TAIL".to_vec(),
        );
    }

    /// Fan out one chunk and return what this client was sent.
    fn output_at(&self, stamp: u64) -> String {
        (self.sink)(b"x", stamp);
        let data: Vec<u8> = self
            .drain()
            .into_iter()
            .filter_map(|notification| match notification {
                TmuxNotification::Output { data, .. } => Some(data),
                _ => None,
            })
            .flatten()
            .collect();
        String::from_utf8_lossy(&data).into_owned()
    }

    fn size(&self) -> (usize, usize) {
        let tree = self.tree.lock();
        let terminal = tree.pane(self.pane).expect("pane").terminal();
        let size = terminal.read().size();
        size
    }

    /// Seed a client, apply `rest` to the pane, and compare the screens.
    fn seed_then_print(&mut self, rest: &[u8]) {
        self.drain();
        self.connection
            .on_line(format!("refresh-client -t %{}", self.pane.0));
        let mut wire = String::new();
        while let Ok(item) = self.rx.try_recv() {
            wire.push_str(&item);
        }
        let (cols, rows) = self.size();
        let mut client = Terminal::new(cols, rows);
        client.process(&seed_of(&wire, false));
        self.print(rest);
        for notification in self.drain() {
            if let TmuxNotification::Output { data, .. } = notification {
                client.process(&data);
            }
        }
        assert_eq!(client.export_screen_restore_sequence(), self.screen());
    }

    fn screen(&self) -> String {
        let tree = self.tree.lock();
        let terminal = tree.pane(self.pane).expect("pane").terminal();
        let terminal = terminal.read();
        terminal.export_screen_restore_sequence()
    }
}

/// The seed text of the reply block in `wire`, without header or graphics.
fn seed_of(wire: &str, stream: bool) -> Vec<u8> {
    let begin = wire.find("%begin").expect("reply");
    let body = &wire[begin..];
    let body = &body[body.find('\n').expect("begin line") + 1..];
    let body = &body[..body.rfind("\n%end").expect("end line")];
    let body = if stream {
        body.split_once('\n').map_or("", |(_, seed)| seed)
    } else {
        body
    };
    body.as_bytes().to_vec()
}

fn split_everywhere(command: &str, stream: bool) {
    for sequence in SEQUENCES {
        for at in 1..sequence.len() {
            let what = format!("{command}: {:?} at {at}", String::from_utf8_lossy(sequence));
            let mut daemon = daemon();
            daemon.print(b"a");
            // The update buffers only from the read after the one opening it.
            match sequence[..at].strip_prefix(b"\x1b[?2026h") {
                Some(buffered) => {
                    daemon.print(b"\x1b[?2026h");
                    daemon.print(buffered);
                }
                None => daemon.print(&sequence[..at]),
            }
            daemon.drain();
            daemon
                .connection
                .on_line(command.replace("{}", &format!("%{}", daemon.pane.0)));
            let mut wire = String::new();
            while let Ok(item) = daemon.rx.try_recv() {
                wire.push_str(&item);
            }
            let seed = seed_of(&wire, stream);
            // Passthrough draws its status row after the seed: it must not
            // be read as part of an open sequence.
            let (cols, rows) = daemon.size();
            let mut host = Terminal::new(cols, rows);
            host.process(&seed);
            host.process(b"\x1b7\x1b[24;1HSTATUS\x1b8");
            assert!(
                host.content().contains("STATUS"),
                "{what}: status row swallowed"
            );
            let mut client = Terminal::new(cols, rows);
            client.process(&seed);
            daemon.print(&sequence[at..]);
            for notification in daemon.drain() {
                if let TmuxNotification::Output { data, .. } = notification {
                    client.process(&data);
                }
            }
            assert_eq!(
                client.export_screen_restore_sequence(),
                daemon.screen(),
                "{what}"
            );
        }
    }
}

#[test]
fn only_the_first_chunk_after_the_seed_carries_the_tail() {
    let daemon = daemon();
    daemon.owe(daemon.breaks(), 5);
    for (stamp, expected) in [(5, "x"), (6, "TAILx"), (7, "x")] {
        assert_eq!(daemon.output_at(stamp), expected, "stamp {stamp}");
    }
}

#[test]
fn a_respawn_with_kill_drops_what_was_owed() {
    let mut daemon = daemon();
    let before = daemon.breaks();
    daemon.owe(before, 5);
    daemon
        .connection
        .on_line(format!("respawn-pane -t %{} -k", daemon.pane.0));
    let replies = daemon.drain();
    assert!(
        replies
            .iter()
            .any(|n| matches!(n, TmuxNotification::PaneRespawned { .. })),
        "not respawned: {replies:?}"
    );
    assert_eq!(daemon.output_at(6), "x");
    // A seed exported from the old terminal and recorded after the swap.
    daemon.owe(before, 5);
    assert_eq!(daemon.output_at(7), "x");
}

#[test]
fn nothing_is_owed_for_a_pane_whose_output_is_cut() {
    let daemon = daemon();
    let epoch = Arc::clone(&daemon.connection.output_epoch);
    epoch.cut_output(daemon.pane);
    daemon.owe(daemon.breaks(), 5);
    assert_eq!(daemon.output_at(6), "x");
    let during = daemon.breaks();
    epoch.restore_output(daemon.pane);
    daemon.owe(during, 5);
    assert_eq!(daemon.output_at(7), "x");
}

#[test]
fn a_loaded_layout_drops_what_was_owed() {
    let layouts = tempfile::tempdir().expect("layouts dir");
    let mut daemon = daemon();
    daemon.keep_dead_panes(layouts.path());
    daemon.connection.on_line("save-layout split".into());
    let before = daemon.breaks();
    daemon.owe(before, 5);
    daemon.connection.on_line("load-layout split".into());
    let replies = daemon.drain();
    assert!(
        !replies
            .iter()
            .any(|n| matches!(n, TmuxNotification::Error { .. })),
        "not loaded: {replies:?}"
    );
    assert!(
        daemon.tree.lock().pane(daemon.pane).is_some(),
        "id not reused"
    );
    assert_eq!(daemon.output_at(6), "x");
}

#[test]
fn a_layout_reusing_a_killed_panes_id_drops_what_was_owed() {
    let layouts = tempfile::tempdir().expect("layouts dir");
    let mut daemon = daemon();
    daemon.keep_dead_panes(layouts.path());
    let pane = daemon.pane.0;
    daemon
        .connection
        .on_line(format!("split-window -t %{pane}"));
    daemon.connection.on_line("save-layout split".into());
    let before = daemon.breaks();
    daemon.owe(before, 5);
    daemon.connection.on_line(format!("kill-pane -t %{pane}"));
    assert!(daemon.tree.lock().pane(daemon.pane).is_none(), "not killed");
    daemon.connection.on_line("load-layout split".into());
    daemon.drain();
    assert!(
        daemon.tree.lock().pane(daemon.pane).is_some(),
        "id not reused"
    );
    assert_eq!(daemon.output_at(6), "x");
}

#[test]
fn a_command_only_client_is_sent_nothing() {
    let mut daemon = daemon_with(Some(crate::mux::client::COMMAND_ONLY_PRELUDE));
    daemon.owe(daemon.breaks(), 5);
    daemon
        .connection
        .on_line("refresh-client --no-pane-output".into());
    daemon.drain();
    assert_eq!(daemon.output_at(6), "");
}

/// The daemon has no pause, and pane output cannot be switched off once a
/// client has registered, so such a client misses nothing and is owed still.
#[test]
fn a_registered_client_cannot_skip_output() {
    let mut daemon = daemon();
    daemon.owe(daemon.breaks(), 5);
    daemon
        .connection
        .on_line("refresh-client --no-pane-output".into());
    daemon.drain();
    assert_eq!(daemon.output_at(6), "TAILx");
}

#[test]
fn a_character_cut_by_the_read_that_opened_an_update_stays_before_it() {
    let mut daemon = daemon();
    daemon.print(b"\x1b[?2026h\xc3");
    daemon.print(b"\xa9b");
    daemon.seed_then_print(b"\x1b[?2026lX");
}

#[test]
fn a_tail_longer_than_one_line_arrives_whole() {
    let mut daemon = daemon();
    daemon.print(b"\x1b[?2026h");
    daemon.print(&b"line\r\n".repeat(8000));
    daemon.seed_then_print(b"\x1b[?2026lX");
}

#[test]
fn a_refresh_client_seed_taken_mid_sequence_completes() {
    split_everywhere("refresh-client -t {}", false);
}

#[test]
fn a_stream_seed_taken_mid_sequence_completes() {
    split_everywhere("observe-pane -t {}", true);
}
