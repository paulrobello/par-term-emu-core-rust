//! Prefix chords in the encodings a host uses while the pane has the kitty
//! keyboard protocol or modifyOtherKeys on.

use super::*;

/// A passthrough session over a scripted daemon.
fn session(tag: &str) -> (std::sync::mpsc::Receiver<String>, Session) {
    scripted_passthrough(tag, &[])
}

/// What the pane was sent, in order, from the `send-keys -H` lines.
fn pane_bytes(rx: &std::sync::mpsc::Receiver<String>) -> Vec<u8> {
    let mut out = Vec::new();
    for line in rx.try_iter() {
        if let Some(rest) = line.strip_prefix("send-keys -t %0 -H ") {
            out.extend(
                rest.split(' ')
                    .map(|hex| u8::from_str_radix(hex, 16).expect("hex byte")),
            );
        }
    }
    out
}

/// Feed `stream` in two reads split at every byte; returns each split's
/// `(detached, pane bytes)`.
fn at_every_split(tag: &str, stream: &[u8]) -> Vec<(usize, bool, Vec<u8>)> {
    let (rx, mut session) = session(tag);
    (0..=stream.len())
        .map(|split| {
            let mut detached = session.route_bytes(&stream[..split]);
            detached |= session.route_bytes(&stream[split..]);
            // A marker byte, after anything the chord sent: every send
            // waits for its reply, so the lines are all in by now.
            session.route_bytes(b".");
            let mut sent = pane_bytes(&rx);
            assert_eq!(sent.pop(), Some(b'.'), "{stream:?} split at {split}");
            session.prefix_pending = false;
            (split, detached, sent)
        })
        .collect()
}

fn parse_keys(line: &str) -> Vec<u8> {
    line.strip_prefix("send-keys -t %0 -H ")
        .map(|rest| {
            rest.split(' ')
                .map(|hex| u8::from_str_radix(hex, 16).expect("hex byte"))
                .collect()
        })
        .unwrap_or_default()
}

/// Ctrl+B then d, as legacy bytes, CSI u and CSI 27, detaches whatever way
/// the reads split, and sends the pane nothing.
#[test]
fn an_encoded_prefix_chord_detaches_at_every_split() {
    let chords: [&[u8]; 8] = [
        b"\x02d",
        b"\x1b[98;5ud",
        b"\x1b[98;5u\x1b[100u",
        b"\x1b[27;5;98~d",
        b"\x1b[98;5:1u\x1b[100;1:1u",
        // Num lock and caps lock are held.
        b"\x1b[98;197u\x1b[100;193u",
        // The prefix and Ctrl are released before the chord key is typed.
        b"\x1b[98;5u\x1b[98;5:3u\x1b[57442;1:3ud",
        // Ctrl pressed again between the two is not a chord key.
        b"\x1b[98;5u\x1b[57442;5ud",
    ];
    for (index, chord) in chords.iter().enumerate() {
        for (split, detached, sent) in at_every_split(&format!("enc-{index}"), chord) {
            assert!(detached, "{chord:?} split at {split} must detach");
            let kept: &[u8] = match index {
                6 => b"\x1b[57442;1:3u",
                7 => b"\x1b[57442;5u",
                _ => b"",
            };
            assert_eq!(sent, kept, "{chord:?} split at {split}");
        }
    }
}

/// Sequences that resemble the chord reach the pane byte for byte.
#[test]
fn lookalike_sequences_reach_the_pane_unchanged() {
    let lookalikes: [&[u8]; 14] = [
        b"\x1b[98;6ud",
        b"\x1b[98;7ud",
        b"\x1b[98ud",
        b"\x1b[99;5ud",
        b"\x1b[98;5:3ud",
        b"\x1b[27;5;99~d",
        b"\x1b[98;5~d",
        b"\x1b[?98;5ud",
        b"\x1b[<0;5;98Md",
        b"\x1b[A\x1b[1;5Cd",
        b"\x1bOAd",
        b"\x1bbd",
        b"\x1b]11;rgb:0000/0000/0000\x1b\\d",
        b"\x1b[200~\x1b[98;5ud\x02d\x1b[201~",
    ];
    for (index, stream) in lookalikes.iter().enumerate() {
        for (split, detached, sent) in at_every_split(&format!("like-{index}"), stream) {
            assert!(!detached, "{stream:?} split at {split} must not detach");
            assert_eq!(sent, *stream, "split at {split}");
        }
    }
}

/// Prefix prefix sends the pane the key in the encoding it was typed in, and
/// input typed before a chord is sent before the chord runs.
#[test]
fn an_encoded_literal_prefix_keeps_its_encoding() {
    let (rx, mut session) = session("enc-literal");
    assert!(!session.route_bytes(b"ab\x1b[98;5u\x1b[98;5u"));
    assert!(!session.route_bytes(b"\x1b[98;5:3uz"));
    assert!(session.route_bytes(b"\x02d"));
    let mut sent = Vec::new();
    while !sent.ends_with(b"z") {
        sent.extend(parse_keys(
            &rx.recv_timeout(Duration::from_secs(5)).expect("sent"),
        ));
    }
    // The release of a forwarded press is forwarded too.
    assert_eq!(sent, b"ab\x1b[98;5u\x1b[98;5:3uz");
}

/// A pending prefix lets mouse and focus reports through whole and stays
/// pending; the release of a consumed chord key is swallowed.
#[test]
fn reports_pass_a_pending_prefix_whole() {
    let (rx, mut session) = session("enc-reports");
    assert!(!session.route_bytes(b"\x1b[98;5u\x1b[<0;3;4M\x1b[I\x1b[M !!"));
    assert!(session.prefix_pending, "a report is not a chord key");
    assert!(session.route_bytes(b"\x1b[100u"));
    assert!(!session.route_bytes(b"\x1b[100;1:3uz"));
    let mut sent = Vec::new();
    while !sent.ends_with(b"z") {
        sent.extend(parse_keys(
            &rx.recv_timeout(Duration::from_secs(5)).expect("sent"),
        ));
    }
    assert_eq!(sent, b"\x1b[<0;3;4M\x1b[I\x1b[M !!z");
}

/// A held partial sequence goes to the pane once its bound passes: a lone
/// ESC soon, a sequence that has started a little later.
#[test]
fn a_held_partial_sequence_is_released_by_the_bound() {
    for (tag, partial, limit) in [
        ("held-esc", &b"\x1b"[..], Duration::from_millis(60)),
        ("held-csi", &b"\x1b[98;5"[..], Duration::from_millis(300)),
    ] {
        let (rx, mut session) = session(tag);
        let started = std::time::Instant::now();
        session.route_bytes(partial);
        assert!(session.keys.holding(), "{partial:?} is held");
        while session.keys.holding() {
            assert!(started.elapsed() < Duration::from_secs(5), "never flushed");
            session.flush_expired_keys(std::time::Instant::now());
        }
        assert!(
            started.elapsed() < limit + Duration::from_millis(200),
            "{partial:?} was held {:?}",
            started.elapsed()
        );
        let line = rx.recv_timeout(Duration::from_secs(5)).expect("sent");
        assert_eq!(parse_keys(&line), partial);
    }
}

/// Shift+Tab is a key, not a report: unbound after the prefix, it is consumed.
#[test]
fn an_unbound_key_after_the_prefix_is_consumed() {
    let (rx, mut session) = session("enc-backtab");
    assert!(!session.route_bytes(b"\x02\x1b[Zz"));
    assert!(!session.prefix_pending);
    assert_eq!(pane_bytes(&rx), b"z");
}
