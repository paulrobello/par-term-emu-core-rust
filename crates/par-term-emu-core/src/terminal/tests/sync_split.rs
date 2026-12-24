//! A synchronized update (DEC 2026) may start or end anywhere in a chunk.

use std::time::{Duration, Instant};

use crate::terminal::Terminal;

/// Everything a host can observe, after `chunks`.
fn observe(chunks: &[&[u8]]) -> String {
    let mut term = Terminal::new(20, 5);
    for chunk in chunks {
        term.process(chunk);
    }
    let replies = term.drain_responses();
    let events = term.poll_events();
    format!(
        "{:?} {:?} {:?} {replies:?} {} {:?} {events:?}",
        term.content(),
        term.cursor(),
        term.title(),
        term.synchronized_updates(),
        term.synchronized_update_buffer(),
    )
}

#[test]
fn text_after_a_mid_chunk_begin_is_held_until_the_end() {
    for begin in [
        "\x1b[?2026h",
        "\x1b[?25;2026h",
        "\x1b[?20\n26h",
        "\x1b\x00[?2026h",
        "why?\x1b[?2026h",
    ] {
        let mut term = Terminal::new(20, 5);
        term.process(format!("{begin}ABC").as_bytes());
        assert!(!term.content().contains("ABC"), "{begin:?}");
        term.process(b"\x1b[?2026l");
        assert!(term.content().contains("ABC"), "{begin:?}");
    }
}

#[test]
fn a_new_update_after_an_end_in_the_same_chunk_is_held() {
    let mut term = Terminal::new(20, 5);
    term.process(b"\x1b[?2026h");
    term.process(b"one\x1b[?2026l\x1b[?2026htwo");
    assert!(term.content().contains("one"));
    assert!(!term.content().contains("two"));
    assert!(term.synchronized_updates());
}

#[test]
fn every_split_observes_the_same() {
    for stream in [
        "a\x1b[?2026hbc\x1b[?2026ld",
        "\x1b[?2026ha\x1b[?2026l\x1b[?2026hb",
        "\x1b[?2026h\x1b[?2026$p\x1b[?2026l\x1b[?2026$p",
        "\x1b[?2026h\x1b]0;title\x07é\x1b[?2026lé",
        "x\x1b[?2026h\x1bcé\x1b[31mX",
        "\x1bc\x1b[?2026hZ\x1b[?2026l",
        "\x1b[?2026h\x1b[?2026hq\x1b[?2026lr",
        "\x1b]0;a\x1b[?2026hb\x07c\x1b[?2026l",
        "why?\x1b[?2026h?\x1b[?2026l?",
    ] {
        let bytes = stream.as_bytes();
        let whole = observe(&[bytes]);
        for at in 0..=bytes.len() {
            assert_eq!(
                observe(&[&bytes[..at], &bytes[at..]]),
                whole,
                "{stream:?} at {at}"
            );
        }
        let single: Vec<&[u8]> = bytes.chunks(1).collect();
        assert_eq!(observe(&single), whole, "{stream:?} byte by byte");
    }
}

#[test]
fn random_streams_observe_the_same_at_any_split() {
    const PIECES: &[&str] = &[
        "\x1b",
        "[",
        "?",
        "2026",
        ";",
        ":",
        "h",
        "l",
        "$p",
        "c",
        " ",
        "\n",
        "\x18",
        "é",
        "x",
        "\x1b[?2026h",
        "\x1b[?2026l",
        "\x1b]0;",
        "\x07",
        "\x1b_G",
        "\x1b\\",
        "\x1bP",
    ];
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    for _ in 0..20_000 {
        let stream: String = (0..next(16)).map(|_| PIECES[next(PIECES.len())]).collect();
        let bytes = stream.as_bytes();
        let (first, second) = (next(bytes.len() + 1), next(bytes.len() + 1));
        let (a, b) = (first.min(second), first.max(second));
        assert_eq!(
            observe(&[&bytes[..a], &bytes[a..b], &bytes[b..]]),
            observe(&[bytes]),
            "{stream:?} at {a},{b}"
        );
    }
}

/// A query inside an update is answered when the update is shown, with the
/// mode reading reset; after the end it reads reset too.
#[test]
fn decrqm_for_2026_replies_reset_inside_and_after_an_update() {
    for stream in [
        "\x1b[?2026h\x1b[?2026$p\x1b[?2026l",
        "\x1b[?2026h\x1b[?2026l\x1b[?2026$p",
    ] {
        let mut term = Terminal::new(20, 5);
        term.process(stream.as_bytes());
        assert_eq!(term.drain_responses(), b"\x1b[?2026;2$y", "{stream:?}");
    }
}

/// The tmux auto-detect parser sits in front of the screen and now sees the
/// chunk in the same pieces a split read would give it.
#[test]
fn every_split_observes_the_same_with_tmux_auto_detect() {
    let observe = |chunks: &[&[u8]]| {
        let mut term = Terminal::new(20, 5);
        term.set_tmux_auto_detect(true);
        for chunk in chunks {
            term.process(chunk);
        }
        (term.content(), term.synchronized_updates())
    };
    for stream in [
        "a\x1b[?2026hbc\x1b[?2026ld",
        "a\n\x1b[?2026hb\n\x1b[?2026lc\n",
    ] {
        let bytes = stream.as_bytes();
        let whole = observe(&[bytes]);
        for at in 0..=bytes.len() {
            let split = observe(&[&bytes[..at], &bytes[at..]]);
            assert_eq!(split, whole, "{stream:?} at {at}");
        }
    }
}

/// CPU time this thread has used: on a loaded host the wall clock also counts
/// the time it waited for a core, which only the longer sample does.
#[cfg(unix)]
fn thread_time() -> Duration {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is a valid timespec for the call to fill.
    let read = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut now) };
    assert_eq!(read, 0);
    Duration::new(now.tv_sec as u64, now.tv_nsec as u32)
}

#[cfg(not(unix))]
fn thread_time() -> Duration {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed()
}

/// Time to parse `size` bytes of back-to-back updates in one call.
fn time_of_pairs(size: usize) -> Duration {
    let unit = b"\x1b[?2026hx\x1b[?2026l";
    let data = unit.repeat(size / unit.len());
    (0..3)
        .map(|_| {
            let mut term = Terminal::new(20, 5);
            let start = thread_time();
            term.process(&data);
            let elapsed = thread_time() - start;
            assert!(!term.synchronized_updates());
            elapsed
        })
        .min()
        .unwrap()
}

#[test]
fn many_updates_in_one_chunk_are_linear_and_use_no_stack_per_update() {
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            let small = time_of_pairs(128 * 1024);
            let large = time_of_pairs(1024 * 1024);
            // Eight times the input; quadratic work would be 64 times.
            assert!(large < small * 24, "{small:?} then {large:?}");
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn the_size_cap_releases_an_update_begun_mid_chunk() {
    let mut term = Terminal::new(20, 5);
    let mut data = b"\x1b[?2026hHELD".to_vec();
    data.resize(
        data.len() + crate::terminal::state::MAX_SYNC_UPDATE_BYTES,
        0,
    );
    term.process(&data);
    assert!(term.content().contains("HELD"));
    assert!(!term.synchronized_updates());
}

#[test]
fn the_age_cap_releases_an_update_begun_mid_chunk() {
    let mut term = Terminal::new(20, 5);
    term.process(b"\x1b[?2026hHELD");
    assert!(!term.content().contains("HELD"));
    term.sync_state.buffering_since = Instant::now().checked_sub(Duration::from_secs(2));
    term.process(b"!");
    assert!(term.content().contains("HELD!"));
    assert!(!term.synchronized_updates());
}
