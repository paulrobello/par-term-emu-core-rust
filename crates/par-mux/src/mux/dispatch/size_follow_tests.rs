//! A switch moves an attach TUI's view before the TUI re-reports its size:
//! the target window resizes once, on that report.

use super::{dispatch_command, Ctx};
use crate::mux::command::parse_command;
use crate::mux::ids::WindowId;
use crate::mux::pane::ShellPaneFactory;
use crate::mux::tree::MuxTree;
use parking_lot::Mutex;
use std::sync::Arc;

const TUI: u64 = 1;

struct Daemon {
    tree: Arc<Mutex<MuxTree>>,
    clients: crate::mux::server::Clients,
}

impl Daemon {
    fn new() -> Self {
        Self {
            tree: Arc::new(Mutex::new(MuxTree::new(Box::new(
                ShellPaneFactory::default(),
            )))),
            clients: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn run(&self, line: &str) {
        let output_epoch: crate::mux::server::OutputEpoch = Arc::default();
        let ctx = Ctx {
            layouts_dir: None,
            output_epoch: &output_epoch,
            tree: &self.tree,
            clients: &self.clients,
            command_number: 1,
            shutdown: None,
            config: None,
            client_id: Some(TUI),
            in_flight: None,
            client_fd: None,
        };
        let reply = dispatch_command(parse_command(line).unwrap(), &ctx, None, None);
        assert!(reply.contains("%end"), "{line}: {reply}");
    }

    fn extent(&self, window: u32) -> (u16, u16) {
        let guard = self.tree.lock();
        let window = guard.window(WindowId(window)).expect("window");
        (window.cols, window.rows)
    }

    /// `switch` must leave `window` alone; the TUI's report for `pane`
    /// then sizes it.
    fn switch_then_report(&self, switch: &str, window: u32, pane: &str) {
        let before = self.extent(window);
        self.run(switch);
        assert_eq!(
            self.extent(window),
            before,
            "{switch}: stale report applied"
        );
        self.run(&format!("refresh-client -t {pane} -C 70x21 -T"));
        assert_eq!(self.extent(window), (70, 21), "{switch}: report");
    }
}

#[test]
fn every_switch_resizes_the_target_only_on_the_next_report() {
    let daemon = Daemon::new();
    // %0 in @0, then %1 in @1, both in session $0.
    daemon.run("new-session -s a -- sleep 300");
    daemon.run("new-window -t $0 -- sleep 300");
    daemon.run("select-window -t @0");
    daemon.run("refresh-client -t %0 -C 70x22 -T");

    // Inside a session.
    daemon.switch_then_report("select-window -t @1", 1, "%1");

    // To a session made after the attach: creating it moves no view.
    daemon.run("new-session -s b -- sleep 300");
    assert_eq!(daemon.extent(1), (70, 21), "new-session moves nothing");
    daemon.run("switch-client -t $0");
    daemon.run("refresh-client -t %1 -C 70x22 -T");
    daemon.switch_then_report("switch-client -t $1", 2, "%2");

    // Between workspaces.
    daemon.run("new-workspace -n far");
    daemon.run("refresh-client -t %2 -C 70x22 -T");
    let far = {
        let guard = daemon.tree.lock();
        let session = guard.active_session().expect("displayed");
        let window = guard.session(session).expect("session").windows[0];
        (window.0, guard.window(window).expect("window").active.0)
    };
    daemon.run("select-workspace -t +0");
    daemon.run("refresh-client -t %2 -C 70x22 -T");
    daemon.switch_then_report("select-workspace -t +1", far.0, &format!("%{}", far.1));
}
