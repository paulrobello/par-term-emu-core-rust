//! The result of a byte stream may not depend on where it is split, and the
//! guards that read ahead of the parser must stay in step with it.

use crate::terminal::Terminal;

/// Open an OSC title with `opener`, stream 3 MiB of payload, then lift the
/// cap before closing: a title can only appear if the parser kept the bytes.
fn assert_osc_payload_is_capped(opener: &[u8]) {
    let mut term = Terminal::new(20, 5);
    let max = term.security_state.max_osc_data_length;
    term.process(opener);
    let chunk = vec![b'A'; 64 * 1024];
    for _ in 0..48 {
        term.process(&chunk);
    }
    let what = String::from_utf8_lossy(opener);
    assert!(
        term.security_state.osc_in_osc,
        "{what:?}: guard lost the OSC"
    );
    assert!(term.security_state.osc_in_flight <= max, "{what:?}");
    term.set_max_osc_data_length(16 * 1024 * 1024);
    term.process(b"\x07");
    assert!(term.title().len() <= 1, "{what:?}: payload was buffered");
}

#[test]
fn ris_before_an_osc_in_the_same_chunk_keeps_the_cap() {
    assert_osc_payload_is_capped(b"\x1bc\x1b]0;");
}

/// vte runs a C0 control, DEL or a high byte inside an escape and stays in it.
#[test]
fn a_control_between_esc_and_the_osc_opener_keeps_the_cap() {
    for opener in [
        &b"\x1b\x00]0;"[..],
        b"\x1b\n]0;",
        b"\x1b\x7f]0;",
        b"\x1b\x80]0;",
    ] {
        assert_osc_payload_is_capped(opener);
    }
}

#[test]
fn an_osc_ended_by_the_esc_of_the_next_one_keeps_the_cap() {
    assert_osc_payload_is_capped(b"\x1b]0;a\x1b]0;");
}

#[test]
fn a_stream_with_ris_gives_the_same_screen_at_every_split() {
    for stream in [
        "\x1bc\x1b[31mX",
        "\x1bc\x1b_Ga=q,i=1;AABB\x1b\\X",
        "old\x1bc\x1b]0;t\x07X",
    ] {
        let bytes = stream.as_bytes();
        let mut whole = Terminal::new(20, 5);
        whole.process(bytes);
        for at in 0..=bytes.len() {
            let mut split = Terminal::new(20, 5);
            split.process(&bytes[..at]);
            split.process(&bytes[at..]);
            assert_eq!(split.content(), whole.content(), "{stream:?} at {at}");
            assert_eq!(split.cursor(), whole.cursor(), "{stream:?} at {at}");
            assert_eq!(split.title(), whole.title(), "{stream:?} at {at}");
        }
    }
}

/// A reset the host calls replaces the parser, so nothing stays in flight.
#[test]
fn a_host_reset_inside_an_osc_returns_to_ground() {
    let mut term = Terminal::new(20, 5);
    term.process(b"\x1b]0;half");
    term.reset();
    assert!(!term.security_state.osc_in_osc);
    term.process(b"X");
    assert!(term.content().starts_with('X'));
}

/// A lowered cap keeps the streams small.
fn title_after(chunks: &[&[u8]]) -> String {
    let mut term = Terminal::new(20, 5);
    term.set_max_osc_data_length(64);
    for chunk in chunks {
        term.process(chunk);
    }
    term.title().to_string()
}

#[test]
fn an_over_cap_osc_drops_only_itself_at_every_split() {
    let long = "B".repeat(200);
    for end in ["\x07", "\x18", "\x1a", "\x1b\\"] {
        for stream in [
            format!("\x1b]0;good\x07\x1b]0;{long}{end}"),
            format!("\x1b]0;{long}{end}\x1b]0;good\x07"),
            format!("\x1b]0;{long}{end}\x1b]0;good\x07\x1b]0;{long}{end}"),
            format!("\x1b]0;{long}{end}\x1b]0;{long}{end}\x1b]0;good\x07"),
        ] {
            let bytes = stream.as_bytes();
            for at in 0..=bytes.len() {
                let title = title_after(&[&bytes[..at], &bytes[at..]]);
                assert_eq!(title, "good", "{stream:?} at {at}");
            }
        }
    }
}
