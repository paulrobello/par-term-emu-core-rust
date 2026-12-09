//! A client must survive any terminal size: every chrome painter clips to
//! the frame instead of indexing past it.

use super::*;

/// The states a frame is painted in, each after the step that enters it.
const STEPS: [&str; 7] = [
    "fresh", "labels", "borders", "zoom", "sidebar", "toast", "flash",
];

fn paint(session: &mut WindowSession) {
    let mut sink = CellSink { cells: Vec::new() };
    session.draw_status_row();
    session.frame(&mut sink);
}

/// One state of the small-terminal run, entered through the real chord
/// or toast path, then painted.
fn enter_and_paint(
    step: usize,
    session: &mut WindowSession,
    conn: &mut crate::mux::attach::conn::AttachConn,
) {
    match step {
        0 => {}
        1..=4 => {
            let key = b"lBzs"[step - 1];
            session.route_plain(&[crate::mux::attach::C_B, key], conn);
            settle(session, conn);
        }
        5 => session.notify_adhoc("a long toast title", "a long toast body"),
        _ => session.chrome.flash("borders cycled".to_string()),
    }
    paint(session);
}

/// Every terminal from 1 column by 1 row up to 40 columns by 24 rows
/// paints and flushes in every chrome state without panicking. A status
/// flash in a terminal narrower than the help chip used to abort the
/// client: the chip's width underflowed the status row's content limit
/// and the row indexed past its own buffer. A side panel wider than the
/// terminal did the same from its fill.
#[test]
fn a_frame_paints_at_every_small_terminal_size() {
    // One row short of the status bar, one with it, and a full screen:
    // the panics depended on the column count, not the row count.
    let rows_to_try = [2u16, 3, 24];
    let mut panics = Vec::new();
    for cols in 1..=40u16 {
        for rows in rows_to_try {
            // One session carries every state in order, as a real client
            // would.
            let (rx, mut conn) = fake_daemon("tiny", FakeScript::default());
            let mut session = WindowSession::new(cols, rows);
            // A daemon-sized window, larger than most of these frames.
            session.renderer.apply_layout(vec![rect(1, 0, 0, 80, 24)]);
            session.window = "@0".to_string();
            session.status.session_id = Some("$0".to_string());
            drained(&rx);
            for (step, state) in STEPS.iter().enumerate() {
                let enter = std::panic::AssertUnwindSafe(|| {
                    enter_and_paint(step, &mut session, &mut conn);
                });
                if std::panic::catch_unwind(enter).is_err() {
                    panics.push((cols, rows, *state));
                }
            }
        }
    }
    assert!(
        panics.is_empty(),
        "frames panicked at (cols, rows, state): {panics:?}"
    );
}
