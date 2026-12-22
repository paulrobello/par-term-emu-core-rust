//! Observer delivery around a synchronized update flush (RC-094).

use std::sync::{Arc, Mutex};

use crate::observer::TerminalObserver;
use crate::terminal::{Terminal, TerminalEvent};

#[derive(Default)]
struct Seen(Mutex<Vec<String>>);

impl TerminalObserver for Seen {
    fn on_event(&self, event: &TerminalEvent) {
        match event {
            TerminalEvent::BellRang(_) => self.0.lock().unwrap().push("bell".into()),
            TerminalEvent::TitleChanged(title) => self.0.lock().unwrap().push(title.clone()),
            _ => {}
        }
    }
}

fn observed() -> (Terminal, Arc<Seen>) {
    let mut term = Terminal::new(20, 5);
    let seen = Arc::new(Seen::default());
    term.add_observer(seen.clone());
    (term, seen)
}

const UPDATE: &[u8] = b"\x1b]0;one\x07\x07\x1b]0;two\x07";
const EVENTS: [&str; 3] = ["one", "bell", "two"];

#[test]
fn an_update_closed_by_a_later_read_is_delivered_by_the_batch() {
    let (mut term, seen) = observed();
    term.process_deferred(b"\x1b[?2026h").deliver();
    let mut data = UPDATE.to_vec();
    data.extend_from_slice(b"\x1b[?2026l");
    let batch = term.process_deferred(&data);
    assert!(seen.0.lock().unwrap().is_empty());
    batch.deliver();
    assert_eq!(*seen.0.lock().unwrap(), EVENTS);
    term.process(b"x");
    assert_eq!(*seen.0.lock().unwrap(), EVENTS);
}

#[test]
fn a_whole_update_in_one_read_is_delivered_by_the_batch() {
    let (mut term, seen) = observed();
    let data = [b"\x1b[?2026h".as_slice(), UPDATE, b"\x1b[?2026l"].concat();
    let batch = term.process_deferred(&data);
    assert!(seen.0.lock().unwrap().is_empty());
    batch.deliver();
    assert_eq!(*seen.0.lock().unwrap(), EVENTS);
}

#[test]
fn an_explicit_deferred_flush_delivers_only_on_deliver() {
    let (mut term, seen) = observed();
    term.process(b"\x1b[?2026h");
    term.process(UPDATE);
    let batch = term.flush_synchronized_updates_deferred();
    assert!(seen.0.lock().unwrap().is_empty());
    batch.deliver();
    assert_eq!(*seen.0.lock().unwrap(), EVENTS);
    assert!(term.flush_synchronized_updates_deferred().is_empty());
}

#[test]
fn inline_delivery_is_unchanged() {
    for explicit in [false, true] {
        let (mut term, seen) = observed();
        term.process(b"\x1b[?2026h");
        term.process(UPDATE);
        assert!(seen.0.lock().unwrap().is_empty());
        if explicit {
            term.flush_synchronized_updates();
        } else {
            term.process(b"\x1b[?2026l");
        }
        assert_eq!(*seen.0.lock().unwrap(), EVENTS, "explicit={explicit}");
    }
}
