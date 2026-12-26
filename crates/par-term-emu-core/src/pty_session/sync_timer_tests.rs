//! A synchronized update that nothing closes is shown by a timer.

use super::PtySession;
use std::io::Read;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Yields what the test sends, and ends when the test drops the sender.
struct Feed(mpsc::Receiver<&'static [u8]>);

impl Read for Feed {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let Ok(chunk) = self.0.recv() else {
            return Ok(0);
        };
        buf[..chunk.len()].copy_from_slice(chunk);
        Ok(chunk.len())
    }
}

fn fed_session() -> (
    PtySession,
    mpsc::Sender<&'static [u8]>,
    mpsc::Receiver<Vec<u8>>,
) {
    let mut session = PtySession::new(80, 24, 100);
    let (report, chunks) = mpsc::channel();
    session.set_output_callback(Arc::new(move |bytes| {
        let _ = report.send(bytes.to_vec());
    }));
    let (feed, source) = mpsc::channel();
    session
        .start_reader_thread(Box::new(Feed(source)), None)
        .expect("the reader starts");
    (session, feed, chunks)
}

fn next(chunks: &mpsc::Receiver<Vec<u8>>) -> Vec<u8> {
    chunks
        .recv_timeout(Duration::from_secs(5))
        .expect("an output chunk")
}

#[test]
fn an_update_left_open_by_a_silent_program_is_shown() {
    let (session, feed, chunks) = fed_session();
    let started = Instant::now();
    feed.send(b"\x1b[?2026hHELD").unwrap();
    next(&chunks);
    assert!(!session.content().contains("HELD"), "not held");

    // Consumers hold the same bytes: they are told to close the update.
    assert_eq!(next(&chunks), b"\x1b[?2026l");
    let took = started.elapsed();
    println!("released after {took:?}");
    assert!(took >= Duration::from_millis(950), "early: {took:?}");
    assert!(session.content().contains("HELD"));
    assert!(!session.terminal().read().synchronized_updates());
}

#[test]
fn an_update_left_open_by_a_program_that_ended_is_shown() {
    let (session, feed, chunks) = fed_session();
    feed.send(b"\x1b[?2026hHELD").unwrap();
    next(&chunks);
    // Only the end of output can release it now.
    session.reader_gate.sync_timer.close();
    drop(feed);
    assert_eq!(next(&chunks), b"\x1b[?2026l");
    assert!(session.content().contains("HELD"));
}

/// The end marker aborts a consumer's half-received sequence, so it follows.
#[test]
fn a_release_repeats_the_sequence_the_marker_interrupts() {
    let (_session, feed, chunks) = fed_session();
    feed.send(b"\x1b[?2026hHELD\x1b[3").unwrap();
    next(&chunks);
    assert_eq!(next(&chunks), b"\x1b[?2026l\x1b[3");
}

/// A consumer that started holding later than this terminal must not keep a
/// chunk that found the update over age.
#[test]
fn output_after_the_deadline_is_followed_by_the_marker() {
    let (session, feed, chunks) = fed_session();
    feed.send(b"\x1b[?2026hHELD").unwrap();
    next(&chunks);
    // Keep the timer out of it, so that the output finds the update overdue.
    session.reader_gate.sync_timer.close();
    std::thread::sleep(Duration::from_millis(1100));
    feed.send(b"MORE").unwrap();
    assert_eq!(next(&chunks), b"MORE\x1b[?2026l");
    assert!(session.content().contains("HELDMORE"));
}

#[test]
fn the_timer_wakes_only_while_an_update_is_open() {
    let (session, feed, chunks) = fed_session();
    let timer = &session.reader_gate.sync_timer;
    feed.send(b"plain").unwrap();
    next(&chunks);
    assert_eq!(timer.activity(), (false, 0));
    for _ in 0..50 {
        feed.send(b"\x1b[?2026hframe\x1b[?2026l").unwrap();
        next(&chunks);
    }
    assert_eq!(
        timer.activity(),
        (false, 0),
        "a closed update needs no timer"
    );
    feed.send(b"\x1b[?2026hHELD").unwrap();
    next(&chunks);
    next(&chunks);
    std::thread::sleep(Duration::from_millis(200));
    let settled = timer.activity();
    std::thread::sleep(Duration::from_millis(2200));
    assert_eq!(timer.activity(), settled, "a periodic wake-up");
}

#[test]
fn a_later_update_is_not_released_at_an_earlier_deadline() {
    let (session, feed, chunks) = fed_session();
    feed.send(b"\x1b[?2026hONE").unwrap();
    next(&chunks);
    feed.send(b"\x1b[?2026l").unwrap();
    next(&chunks);
    std::thread::sleep(Duration::from_millis(600));
    let opened = Instant::now();
    feed.send(b"\x1b[?2026hTWO").unwrap();
    next(&chunks);
    assert_eq!(next(&chunks), b"\x1b[?2026l");
    assert!(opened.elapsed() >= Duration::from_millis(950));
    assert!(session.content().contains("ONETWO"));
}

/// A marker inside a half-sent image or title would become part of it in a
/// copy of the terminal. The screen is released; nothing is forwarded.
#[test]
fn a_release_does_not_cut_into_a_half_sent_string_sequence() {
    let (session, feed, chunks) = fed_session();
    feed.send(b"\x1b[?2026hHELD\x1b_Ga=T,f=32;AAAA").unwrap();
    next(&chunks);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !session.content().contains("HELD") {
        assert!(Instant::now() < deadline, "not released");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(chunks.recv_timeout(Duration::from_millis(300)).is_err());
    feed.send(b"\x1b\\").unwrap();
    assert_eq!(next(&chunks), b"\x1b\\\x1b[?2026l");
}

#[test]
fn closing_the_timer_ends_its_thread() {
    let timer = Arc::new(super::sync_timer::SyncTimer::default());
    let held = Arc::new(());
    let in_thread = Arc::clone(&held);
    timer.arm(Instant::now() + Duration::from_secs(600), move || {
        let _ = &in_thread;
    });
    timer.close();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Arc::strong_count(&held) > 1 {
        assert!(Instant::now() < deadline, "the thread did not end");
        std::thread::yield_now();
    }
}

/// A release that could not forward the marker sends it with the first chunk
/// that ends between sequences: a copy may have started holding later.
#[test]
fn a_marker_held_back_mid_sequence_follows_later() {
    let (session, feed, chunks) = fed_session();
    feed.send(b"\x1b[?2026hHELD").unwrap();
    next(&chunks);
    session.reader_gate.sync_timer.close();
    std::thread::sleep(Duration::from_millis(1100));
    feed.send(b"MORE\x1b[3").unwrap();
    assert_eq!(next(&chunks), b"MORE\x1b[3");
    feed.send(b"1mX").unwrap();
    assert_eq!(next(&chunks), b"1mX\x1b[?2026l");
}

/// The marker would cut a half-sent character in a copy of the terminal.
#[test]
fn a_release_does_not_cut_a_character_in_a_copy() {
    let (session, feed, chunks) = fed_session();
    let mut copy = crate::terminal::Terminal::new(80, 24);
    feed.send(b"\x1b[?2026hHELD\xc3").unwrap();
    copy.process(&next(&chunks));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !session.content().contains("HELD") {
        assert!(Instant::now() < deadline, "not released");
        std::thread::sleep(Duration::from_millis(20));
    }
    while let Ok(chunk) = chunks.recv_timeout(Duration::from_millis(300)) {
        copy.process(&chunk);
    }
    feed.send(b"\xa9X").unwrap();
    copy.process(&next(&chunks));
    let text = copy.content();
    assert!(text.contains("HELD\u{e9}X"), "{:?}", text.trim_end());
}

#[test]
fn drop_waits_for_a_release_in_progress() {
    let (mut session, feed, _chunks) = fed_session();
    let (entered, inside) = mpsc::channel();
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let finished = Arc::clone(&done);
    session.set_output_callback(Arc::new(move |bytes| {
        if bytes == b"\x1b[?2026l" {
            let _ = entered.send(());
            std::thread::sleep(Duration::from_millis(500));
            finished.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }));
    feed.send(b"\x1b[?2026hHELD").unwrap();
    inside
        .recv_timeout(Duration::from_secs(10))
        .expect("the release");
    // A reader that ends at once, so that its join cannot cover the release.
    drop(session.reader_thread.take());
    drop(session);
    assert!(
        done.load(std::sync::atomic::Ordering::SeqCst),
        "a callback was still running after drop returned"
    );
}

/// The reader, at the end of output, waits for the release that is dropping
/// the session; the drop must not wait for that reader.
#[test]
fn a_drop_inside_a_release_does_not_wait_out_a_bound() {
    let (mut session, feed, _chunks) = fed_session();
    let slot = Arc::new(parking_lot::Mutex::new(None::<(PtySession, _)>));
    let taken = Arc::clone(&slot);
    let (report, took) = mpsc::channel();
    session.set_output_callback(Arc::new(move |bytes| {
        if bytes != b"\x1b[?2026l" {
            return;
        }
        let Some((session, feed)) = taken.lock().take() else {
            return;
        };
        drop(feed);
        std::thread::sleep(Duration::from_millis(100));
        let started = Instant::now();
        drop(session);
        let _ = report.send(started.elapsed());
    }));
    let again = feed.clone();
    *slot.lock() = Some((session, feed));
    again.send(b"\x1b[?2026hHELD").unwrap();
    drop(again);
    let took = took
        .recv_timeout(Duration::from_secs(20))
        .expect("the drop");
    assert!(took < Duration::from_secs(1), "drop took {took:?}");
}

/// An owed marker must not go out while a new update is open: what the
/// parser holds then says nothing about where the held bytes end.
#[test]
fn an_owed_marker_does_not_cut_into_a_new_update() {
    let (session, feed, chunks) = fed_session();
    let mut copy = crate::terminal::Terminal::new(80, 24);
    feed.send(b"\x1b[?2026hHELD\xc3").unwrap();
    copy.process(&next(&chunks));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !session.content().contains("HELD") {
        assert!(Instant::now() < deadline, "not released");
        std::thread::sleep(Duration::from_millis(20));
    }
    feed.send(b"\xa9\x1b[?2026hB\x1b[3").unwrap();
    copy.process(&next(&chunks));
    feed.send(b"1mX\x1b[?2026l").unwrap();
    copy.process(&next(&chunks));
    while let Ok(chunk) = chunks.recv_timeout(Duration::from_millis(300)) {
        copy.process(&chunk);
    }
    assert_eq!(copy.content(), session.content());
}

/// R3-086: a recording holds the release, so a replay ends on the same screen.
#[test]
fn a_recording_holds_the_release_of_an_abandoned_update() {
    let (session, feed, chunks) = fed_session();
    session.terminal().write().start_recording(None);
    feed.send(b"GO\x1b[?2026hHELD").unwrap();
    next(&chunks);
    assert_eq!(next(&chunks), b"\x1b[?2026l");

    let recording = session.terminal().write().stop_recording().unwrap();
    let mut replay = crate::terminal::Terminal::new(80, 24);
    for event in &recording.events {
        replay.process(&event.data);
    }
    assert_eq!(replay.content(), session.content());
    assert!(!replay.synchronized_updates());
}
