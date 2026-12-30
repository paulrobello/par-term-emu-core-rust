//! [`super::OutputInjector`]: bytes put into a session's output.

use super::reader::{Applier, Input};
use super::PtySession;
use crate::terminal::Terminal;
use parking_lot::Mutex;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

const CLEAR: &[u8] = b"\x1b[3J";

/// A session with no child, its output callback feeding a second terminal as
/// a client of the daemon does.
struct Rig {
    session: PtySession,
    applier: Arc<Applier>,
    copy: Arc<Mutex<Terminal>>,
    stamps: Arc<Mutex<Vec<u64>>>,
}

fn rig() -> Rig {
    let mut session = PtySession::new(20, 4, 1000);
    let copy = Arc::new(Mutex::new(Terminal::with_scrollback(20, 4, 1000)));
    let stamps = Arc::new(Mutex::new(Vec::new()));
    let (fed, seen) = (Arc::clone(&copy), Arc::clone(&stamps));
    session.set_output_callback_with_damage(Arc::new(move |bytes, _, stamp, _| {
        fed.lock().process(bytes);
        seen.lock().push(stamp);
    }));
    let applier = Arc::new(session.applier(Arc::clone(&session.reader_gate), None));
    Rig {
        session,
        applier,
        copy,
        stamps,
    }
}

impl Rig {
    fn print(&self, bytes: &[u8]) {
        self.applier.apply(Input::Chunk(bytes));
    }

    fn clear(&self) {
        self.applier.apply(Input::Inject(CLEAR));
    }

    fn history(&self) -> (usize, usize) {
        let own = self.session.terminal.read().grid().scrollback_len();
        (own, self.copy.lock().grid().scrollback_len())
    }

    fn assert_same(&self) {
        let own = self.session.terminal.read();
        let copy = self.copy.lock();
        assert_eq!(own.content(), copy.content());
        assert_eq!(own.grid().scrollback_len(), copy.grid().scrollback_len());
    }

    fn fill(&self) {
        for i in 0..10 {
            self.print(format!("line-{i}\r\n").as_bytes());
        }
        assert!(self.history().0 > 0);
    }
}

#[test]
fn an_injection_reaches_both_terminals_without_output_activity() {
    let rig = rig();
    rig.fill();
    let before = *rig.stamps.lock().last().expect("stamped");

    rig.session.output_injector().inject(CLEAR);

    assert_eq!(rig.history(), (0, 0));
    assert!(*rig.stamps.lock().last().expect("stamped") > before);
    assert_eq!(rig.session.last_output_at.load(Ordering::Relaxed), 0);
    rig.assert_same();
}

#[test]
fn an_injection_waits_for_the_end_of_a_split_sequence() {
    for (head, tail) in [
        (&b"a\x1b"[..], &b"[31mb"[..]),
        (b"a\x1b[3", b"1mb"),
        (b"a\x1b]2;ti", b"tle\x07b"),
        (b"a\xe6\xbc", b"\xa2b"),
        (b"a\x1b_Ga=q,i=1;AA", b"AA\x1b\\b"),
    ] {
        let rig = rig();
        rig.fill();
        let lines = rig.history().0;
        rig.print(head);
        rig.clear();
        assert_eq!(rig.history(), (lines, lines), "{head:?} was interrupted");
        rig.print(tail);
        assert_eq!(rig.history(), (0, 0), "{head:?} left the clear waiting");
        rig.assert_same();
        assert!(rig.copy.lock().content().contains('b'));
        assert!(!rig.copy.lock().content().contains('\u{fffd}'));
    }
}

#[test]
fn an_injection_waits_for_a_held_synchronized_update() {
    let rig = rig();
    rig.fill();
    rig.print(b"\x1b[?2026hheld");
    rig.clear();
    assert!(rig.history().0 > 0);
    rig.print(b"\x1b[?2026l");
    assert_eq!(rig.history(), (0, 0));
    rig.assert_same();
    assert!(rig.copy.lock().content().contains("held"));
}

#[test]
fn an_injection_passes_an_update_that_holds_nothing() {
    let rig = rig();
    rig.fill();
    rig.print(b"\x1b[?2026h");
    rig.clear();
    assert_eq!(rig.history(), (0, 0));
    assert!(rig.session.terminal.read().synchronized_updates());
    assert!(rig.copy.lock().synchronized_updates());
}

/// A child that ended inside a sequence never completes it.
#[test]
fn an_injection_ends_what_a_finished_child_left_open() {
    for open in [
        &b"\x1b[3"[..],
        b"\x1b]2;ti",
        b"\x1bP1$",
        b"\x1b_Ga=q,i=1;AA",
        b"\xe6\xbc",
    ] {
        for end_first in [true, false] {
            let rig = rig();
            rig.fill();
            rig.print(open);
            if end_first {
                rig.applier.apply(Input::End);
                rig.clear();
            } else {
                rig.clear();
                rig.applier.apply(Input::End);
            }
            assert_eq!(rig.history(), (0, 0), "{open:?}, end first: {end_first}");
            rig.assert_same();
        }
    }
}

#[test]
fn an_injection_keeps_its_place_in_flooding_output() {
    let rig = rig();
    let applier = Arc::clone(&rig.applier);
    let flood = std::thread::spawn(move || {
        for i in 0..3000 {
            applier.apply(Input::Chunk(format!("f{i}\r\n\x1b[3").as_bytes()));
            applier.apply(Input::Chunk(b"2m"));
        }
    });
    for _ in 0..200 {
        rig.clear();
    }
    flood.join().expect("flood");
    rig.assert_same();
}

/// The reader starting up must not hold the terminal while it waits for the
/// delivery an injection holds.
#[test]
fn a_starting_reader_waits_for_an_injection_without_the_terminal() {
    let rig = rig();
    let delivery = rig.applier.gate.delivery.lock();
    let applier = Arc::clone(&rig.applier);
    let starting = std::thread::spawn(move || applier.anchor_damage());
    std::thread::sleep(Duration::from_millis(100));
    assert!(rig
        .session
        .terminal
        .try_write_for(crate::test_time::TEST_DEADLINE)
        .is_some());
    drop(delivery);
    starting.join().expect("anchor");
}
