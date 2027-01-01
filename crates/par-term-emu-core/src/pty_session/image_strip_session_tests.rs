//! [`super::PtySession::set_strip_undisplayed_images`] on the reader's path.

use super::reader::{Applier, Input};
use super::PtySession;
use parking_lot::Mutex;
use std::sync::Arc;

const SIXEL: &[u8] = b"\x1bPq#0;2;100;0;0#0!6~\x1b\\";

type Sent = Arc<Mutex<Vec<(Vec<u8>, u64)>>>;

fn rig() -> (PtySession, Arc<Applier>, Sent) {
    let mut session = PtySession::new(20, 4, 100);
    let sent: Sent = Arc::default();
    let seen = Arc::clone(&sent);
    session.set_output_callback_with_damage(Arc::new(move |bytes, _, stamp, _| {
        seen.lock().push((bytes.to_vec(), stamp));
    }));
    session.set_strip_undisplayed_images(true);
    let applier = Arc::new(session.applier(Arc::clone(&session.reader_gate), None));
    (session, applier, sent)
}

fn bytes(sent: &Sent) -> Vec<u8> {
    sent.lock()
        .iter()
        .flat_map(|(data, _)| data.clone())
        .collect()
}

#[test]
fn forwarded_output_loses_images_only_while_graphics_are_off() {
    let (session, applier, sent) = rig();
    let text = [&b"a"[..], SIXEL, b"b\x1b[c"].concat();
    applier.apply(Input::Chunk(&text));
    assert_eq!(bytes(&sent), text);

    session.terminal.write().set_graphics_enabled(false);
    sent.lock().clear();
    applier.apply(Input::Chunk(&text));
    assert_eq!(bytes(&sent), b"ab\x1b[c");
}

#[test]
fn a_split_image_keeps_its_chunks_in_order_and_out_of_a_seed() {
    let (session, applier, sent) = rig();
    session.terminal.write().set_graphics_enabled(false);
    applier.apply(Input::Chunk(&SIXEL[..8]));
    assert!(session.terminal.read().forward_withholds_sequence());
    // Graphics come back mid-image: its rest still stays out.
    session.terminal.write().set_graphics_enabled(true);
    applier.apply(Input::Chunk(&SIXEL[8..]));
    applier.apply(Input::Chunk(b"after"));
    assert!(!session.terminal.read().forward_withholds_sequence());
    assert_eq!(bytes(&sent), b"after");
    let stamps: Vec<u64> = sent.lock().iter().map(|(_, stamp)| *stamp).collect();
    assert_eq!(stamps.len(), 3, "a chunk emptied is still announced");
    assert!(stamps.is_sorted());
}

#[test]
fn a_header_open_across_a_mode_change_is_withheld_then_sent_whole() {
    let (session, applier, sent) = rig();
    session.terminal.write().set_graphics_enabled(false);
    applier.apply(Input::Chunk(b"\x1b]1337;File=name=YQ==;"));
    assert!(session.terminal.read().forward_withholds_sequence());
    assert!(bytes(&sent).is_empty());
    session.terminal.write().set_graphics_enabled(true);
    applier.apply(Input::Chunk(b"inline=1:AAAA\x07"));
    assert!(!session.terminal.read().forward_withholds_sequence());
    assert_eq!(bytes(&sent), b"\x1b]1337;File=name=YQ==;inline=1:AAAA\x07");
}
