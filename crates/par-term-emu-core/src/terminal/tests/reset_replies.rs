//! A reset met in the stream does not take back a reply already owed (f-27).

use crate::terminal::Terminal;

const DSR: &[u8] = b"\x1b[6n";
const RIS: &[u8] = b"\x1bc";
const HOME_REPLY: &[u8] = b"\x1b[1;1R";

#[test]
fn a_reset_in_the_stream_keeps_the_replies_owed() {
    let mut term = Terminal::new(10, 3);
    term.process(&[DSR, RIS].concat());
    assert_eq!(term.drain_responses(), HOME_REPLY);
    term.process(DSR);
    term.process(RIS);
    assert_eq!(term.drain_responses(), HOME_REPLY);
    term.process(&[RIS, DSR].concat());
    assert_eq!(term.drain_responses(), HOME_REPLY);
    term.process(&[b"ab".as_slice(), DSR, RIS, DSR].concat());
    assert_eq!(
        term.drain_responses(),
        [&b"\x1b[1;3R"[..], HOME_REPLY].concat()
    );
    term.push_response(b"queued");
    term.process(RIS);
    assert_eq!(term.drain_responses(), b"queued");
}

#[test]
fn a_reset_the_host_calls_drops_the_replies() {
    let mut term = Terminal::new(10, 3);
    term.process(DSR);
    term.reset();
    assert!(term.drain_responses().is_empty());
}
