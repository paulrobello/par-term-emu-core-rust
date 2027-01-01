//! The bytes of the escape sequence the parser is in the middle of.
//!
//! A screen snapshot does not show them, and the rest of the sequence prints
//! as text on a terminal that never saw its start. `vte::Parser` exposes no
//! state, so this follows vte 0.15's transitions over the bytes fed to it.

use super::apc_filter::ApcFilterState;
use super::Terminal;

/// cap: Bytes of one unfinished escape sequence kept for a snapshot.
/// A longer string sequence is kept as an opener that swallows the rest unshown.
pub(crate) const MAX_UNFINISHED_SEQUENCE_BYTES: usize = 64 * 1024;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum State {
    #[default]
    Ground,
    Escape,
    EscapeIntermediate,
    Csi,
    DcsEntry,
    DcsParam,
    DcsIntermediate,
    DcsIgnore,
    DcsPassthrough,
    Osc,
    SosPmApc,
}

#[derive(Default)]
pub(crate) struct Unfinished {
    state: State,
    bytes: Vec<u8>,
    /// The string sequence outgrew the cap: `bytes` is only its opener.
    cut_short: bool,
}

/// Follows raw output as the pre-filter and the parser read it, to find the
/// 8-bit ST bytes that end a string.
#[derive(Default)]
struct EightBitSt {
    filter: ApcFilterState,
    /// The pre-filter's buffers; what is in them is not used.
    payload: Vec<u8>,
    passthrough: Vec<u8>,
    parser: Unfinished,
}

impl EightBitSt {
    fn follow(&mut self, data: &[u8]) {
        if self.filter == ApcFilterState::Outside && memchr::memchr(0x1b, data).is_none() {
            self.parser.follow_plain(data);
            return;
        }
        self.passthrough.clear();
        super::apc_filter::feed(
            &mut self.filter,
            &mut self.payload,
            data,
            &mut self.passthrough,
            |_, _| {},
        );
        self.payload.clear();
        self.parser.follow_escaped(&self.passthrough);
    }

    /// Whether a 0x9C read now ends a DCS or a Kitty APC.
    fn in_string(&self) -> bool {
        use ApcFilterState::*;
        match self.filter {
            InKittyApc | KittyApcOverflow | KittyApcOverflowSawEsc => true,
            Outside => self.parser.state == State::DcsPassthrough,
            _ => false,
        }
    }

    /// `data` with each such byte as `ESC \\`, `None` when it has none.
    fn rewrite(&mut self, data: &[u8]) -> Option<Vec<u8>> {
        let mut out: Option<Vec<u8>> = None;
        let (mut followed, mut copied) = (0, 0);
        for at in memchr::memchr_iter(0x9c, data) {
            self.follow(&data[followed..at]);
            followed = at;
            if self.in_string() {
                let out = out.get_or_insert_with(Vec::new);
                out.extend_from_slice(&data[copied..at]);
                out.extend_from_slice(b"\x1b\\");
                self.follow(b"\x1b\\");
                (followed, copied) = (at + 1, at + 1);
            }
        }
        self.follow(&data[followed..]);
        if let Some(out) = &mut out {
            out.extend_from_slice(&data[copied..]);
        }
        out
    }
}

impl Unfinished {
    /// Whether the parser is between sequences.
    pub(crate) fn is_ground(&self) -> bool {
        self.state == State::Ground
    }

    /// Follow bytes holding no ESC. Costs one branch between sequences.
    #[inline]
    pub(crate) fn follow_plain(&mut self, bytes: &[u8]) {
        if self.state != State::Ground {
            self.follow(bytes);
        }
    }

    /// Follow bytes that may hold ESC: a sequence open afterwards began at
    /// or after the last one.
    pub(crate) fn follow_escaped(&mut self, bytes: &[u8]) {
        match memchr::memrchr(0x1b, bytes) {
            Some(at) => {
                self.restart();
                self.follow(&bytes[at + 1..]);
            }
            None => self.follow_plain(bytes),
        }
    }

    fn restart(&mut self) {
        self.state = State::Escape;
        self.cut_short = false;
        self.bytes.clear();
        self.bytes.push(0x1b);
    }

    fn end(&mut self) {
        self.state = State::Ground;
        self.cut_short = false;
        // Kept for the next sequence, unless a long one grew it.
        self.bytes.clear();
        self.bytes.shrink_to(256);
    }

    /// `bytes` holds no ESC.
    fn follow(&mut self, mut bytes: &[u8]) {
        while let Some((&byte, rest)) = bytes.split_first() {
            // String payload moves in runs.
            let run = match self.state {
                State::Osc => bytes
                    .iter()
                    .position(|&b| matches!(b, 0x07 | 0x18 | 0x1a))
                    .unwrap_or(bytes.len()),
                State::DcsPassthrough => bytes
                    .iter()
                    .position(|&b| matches!(b, 0x18 | 0x1a | 0x9c))
                    .unwrap_or(bytes.len()),
                _ => 0,
            };
            if run > 0 {
                self.keep(&bytes[..run]);
                bytes = &bytes[run..];
                continue;
            }
            bytes = rest;
            self.step(byte);
            if self.state == State::Ground {
                return;
            }
        }
    }

    fn step(&mut self, byte: u8) {
        use State::*;
        // CAN and SUB end every sequence.
        if matches!(byte, 0x18 | 0x1a) {
            return self.end();
        }
        let next = match (self.state, byte) {
            (Osc, 0x07) | (DcsPassthrough, 0x9c) => Ground,
            (Osc | DcsPassthrough | DcsIgnore | SosPmApc, _) => self.state,
            // Controls inside ESC and CSI run at once, so the screen already
            // shows them; DCS headers ignore them. DEL and high bytes are
            // ignored in all of these. None is replayed.
            (_, 0x00..=0x1f | 0x7f..=0xff) => return,
            (Escape | EscapeIntermediate, 0x20..=0x2f) => EscapeIntermediate,
            (Escape, b'P') => DcsEntry,
            (Escape, b'[') => Csi,
            (Escape, b']') => Osc,
            (Escape, b'X' | b'^' | b'_') => SosPmApc,
            (Escape | EscapeIntermediate, 0x30..=0x7e) => Ground,
            (Csi, 0x40..=0x7e) => Ground,
            (DcsEntry | DcsParam | DcsIntermediate, 0x40..=0x7e) => DcsPassthrough,
            (DcsEntry | DcsParam | DcsIntermediate, 0x20..=0x2f) => DcsIntermediate,
            (DcsEntry, 0x30..=0x3f) | (DcsParam, 0x30..=0x3b) => DcsParam,
            (DcsParam, 0x3c..=0x3f) | (DcsIntermediate, 0x30..=0x3f) => DcsIgnore,
            _ => self.state,
        };
        if next == Ground {
            return self.end();
        }
        self.state = next;
        // Nothing in an SOS, PM or APC string matters but its end.
        if next != SosPmApc || self.bytes.len() < 2 {
            self.keep(&[byte]);
        }
    }

    fn keep(&mut self, run: &[u8]) {
        if self.cut_short {
            return;
        }
        if self.bytes.len() + run.len() <= MAX_UNFINISHED_SEQUENCE_BYTES {
            self.bytes.extend_from_slice(run);
            return;
        }
        // An opener the same terminator ends, naming nothing anyone runs.
        let opener: &[u8] = match self.state {
            State::Osc => b"\x1b]x;",
            State::DcsEntry | State::DcsParam | State::DcsIntermediate | State::DcsPassthrough => {
                b"\x1bP~"
            }
            // A CSI or ESC sequence ends at its next final byte either way.
            _ => return,
        };
        self.bytes = opener.to_vec();
        self.cut_short = true;
    }
}

/// Whether `bytes` is what [`Terminal::unfinished_sequence`] can report, so
/// that feeding it to a parser runs nothing: the parser's open sequence, if
/// any, then what the Kitty pre-filter holds back behind it, if anything.
fn is_open_sequence(bytes: &[u8]) -> bool {
    if let Some(at) = bytes.windows(3).position(|w| w == b"\x1b_G") {
        return is_parser_open(&bytes[..at]) && holds_open_kitty(&bytes[at..]);
    }
    // `_X` is a Kitty command past its cap, restored only on its own: behind
    // an open sequence its bytes would end that sequence.
    matches!(bytes, b"\x1b_X" | b"\x1b_X\x1b")
        || [&b"\x1b_"[..], b"\x1b"]
            .iter()
            .any(|held| bytes.strip_suffix(*held).is_some_and(is_parser_open))
        || is_parser_open(bytes)
}

/// Whether `bytes` is empty or one sequence the parser has not finished.
fn is_parser_open(bytes: &[u8]) -> bool {
    let mut follower = Unfinished::default();
    follower.follow_escaped(bytes);
    follower.bytes == bytes
}

/// Whether the pre-filter still holds the whole of `bytes` as one Kitty command.
fn holds_open_kitty(bytes: &[u8]) -> bool {
    let mut filter = ApcFilterState::Outside;
    let (mut payload, mut passthrough, mut complete) = (Vec::new(), Vec::new(), false);
    super::apc_filter::feed(
        &mut filter,
        &mut payload,
        bytes,
        &mut passthrough,
        |_, _| complete = true,
    );
    !complete
        && passthrough.is_empty()
        && matches!(
            filter,
            ApcFilterState::InKittyApc | ApcFilterState::InKittyApcSawEsc
        )
}

impl Terminal {
    /// For output passed on to another terminal as text: a function, fed all
    /// of it in order, that writes each 8-bit ST (0x9C) ending a DCS or a
    /// Kitty APC as `ESC \\`, also inside a UTF-8 character. It returns `None`
    /// for data it leaves as it is. A text decoder would drop the byte and
    /// leave the other terminal inside the string.
    #[allow(clippy::type_complexity)]
    pub fn eight_bit_st_rewriter() -> Box<dyn FnMut(&[u8]) -> Option<Vec<u8>> + Send + Sync> {
        let mut st = EightBitSt::default();
        Box::new(move |data| st.rewrite(data))
    }

    /// Drop the input this terminal has in progress and take up `input`, a
    /// snapshot's [`Self::unfinished_sequence`] and
    /// [`Self::unfinished_character`]. The bytes come from a file, so
    /// anything but one open sequence is ignored.
    pub(super) fn resume_unfinished_input(&mut self, input: &[u8]) {
        self.parser = vte::Parser::new();
        self.parse_buffers = Default::default();
        self.apc = Default::default();
        self.dcs_state = Default::default();
        self.sync_state = Default::default();
        self.security_state.osc_seen_esc = false;
        self.security_state.osc_in_osc = false;
        self.security_state.osc_in_flight = Default::default();
        self.security_state.osc_discard_dispatch = false;

        if input.len() > MAX_UNFINISHED_SEQUENCE_BYTES + 8 {
            return;
        }
        let cut = super::incomplete_utf8_len(input);
        if is_open_sequence(&input[..input.len() - cut]) {
            self.filter_apc_and_advance(input);
        }
    }

    /// The bytes of the escape sequence received in part, empty between
    /// sequences. Writing them after a replay of
    /// [`export_screen_restore_sequence`](Self::export_screen_restore_sequence)
    /// lets the rest of the sequence complete on the replay target. An
    /// over-long sequence is shortened to one that shows nothing. An
    /// unfinished UTF-8 character is not included.
    pub fn unfinished_sequence(&self) -> Vec<u8> {
        let mut bytes = self.parse_buffers.unfinished.bytes.clone();
        // What the Kitty pre-filter holds back from the parser.
        let buffer = &self.apc.buffer;
        let kitty = |bytes: &mut Vec<u8>| {
            if buffer.len() < MAX_UNFINISHED_SEQUENCE_BYTES {
                bytes.extend_from_slice(b"\x1b_G");
                bytes.extend_from_slice(buffer);
            } else {
                bytes.extend_from_slice(b"\x1b_X");
            }
        };
        match self.apc.filter {
            ApcFilterState::Outside => {}
            ApcFilterState::SawEsc => bytes.push(0x1b),
            ApcFilterState::SawEscUnderscore => bytes.extend_from_slice(b"\x1b_"),
            ApcFilterState::InKittyApc => kitty(&mut bytes),
            ApcFilterState::InKittyApcSawEsc => {
                kitty(&mut bytes);
                bytes.push(0x1b);
            }
            ApcFilterState::KittyApcOverflow => bytes.extend_from_slice(b"\x1b_X"),
            ApcFilterState::KittyApcOverflowSawEsc => bytes.extend_from_slice(b"\x1b_X\x1b"),
        }
        bytes
    }

    /// Whether the output callbacks have not been given the start of
    /// [`unfinished_sequence`](Self::unfinished_sequence): it is an image
    /// they are not sent, or they get it with the rest. A copy of this
    /// terminal fed from them must not be given it.
    pub fn forward_withholds_sequence(&self) -> bool {
        self.parse_buffers.forward_withheld
    }

    #[cfg(feature = "pty_session")]
    pub(crate) fn set_forward_withheld(&mut self, withheld: bool) {
        self.parse_buffers.forward_withheld = withheld;
    }

    /// The start of a UTF-8 character the last read cut off, empty otherwise.
    /// It follows [`unfinished_sequence`](Self::unfinished_sequence).
    pub fn unfinished_character(&self) -> &[u8] {
        &self.parse_buffers.utf8_tail[..self.parse_buffers.utf8_tail_len as usize]
    }

    /// Output received inside a synchronized update (DEC 2026) and not on
    /// the screen yet; empty outside one. It follows
    /// [`unfinished_sequence`](Self::unfinished_sequence) in the stream.
    pub fn synchronized_update_buffer(&self) -> &[u8] {
        &self.sync_state.update_buffer
    }

    /// When the synchronized update now holding output back started to,
    /// `None` when nothing is held.
    #[cfg(feature = "pty_session")]
    pub(crate) fn held_update_since(&self) -> Option<std::time::Instant> {
        let state = &self.sync_state;
        if !state.synchronized_updates || state.update_buffer.is_empty() {
            return None;
        }
        state.buffering_since
    }

    /// Show the held output and end the update, as the age cap does on the
    /// next output. The caller delivers the batch.
    #[cfg(feature = "pty_session")]
    pub(crate) fn release_update_deferred(&mut self) -> super::ObserverDispatchBatch {
        self.sync_state.synchronized_updates = false;
        self.flush_synchronized_updates_deferred()
    }

    /// What a copy of this terminal, fed the same bytes, needs to follow a
    /// release it cannot see: the end marker, then the sequence the marker
    /// interrupts. A character cut in two is not repeated: the marker would
    /// already have broken it, so the caller sends this only between
    /// characters, or at the end of output, where the rest never comes.
    #[cfg(feature = "pty_session")]
    pub(crate) fn update_release_bytes(&self) -> Vec<u8> {
        let mut bytes = b"\x1b[?2026l".to_vec();
        if self.sync_state.synchronized_updates {
            bytes.extend_from_slice(b"\x1b[?2026h");
        }
        bytes.extend_from_slice(&self.unfinished_sequence());
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEQUENCES: &[&str] = &[
        "\x1b[31;1mX",
        "\x1b[3\n1mX",
        "\x1b[?25lX",
        "\x1b(0q",
        "\x1b]0;title\x07X",
        "\x1b]0;title\x1b\\X",
        "\x1bP$qm\x1b\\X",
        "\x1b_Ga=q,i=1,s=1,v=1;AAAA\x1b\\X",
        "\x1b_Yjunk\x1b\\X",
        "\x1b]0;tit\x18X",
        "\x1b[3\x1b[31mX",
        "old\x1bc\x1b[31mX",
        "\x1b]0;a\x1b_Ga=q,i=1;AAAA\x1b\\b\x07X",
    ];

    /// DEL and high bytes behind ESC, CSI and DCS openers.
    const BYTE_SEQUENCES: &[&[u8]] = &[
        b"\x1b\xc3\xa9Xhidden\x1b\\X",
        b"\x1b\xe9^hidden\x1b\\X",
        b"\x1b\x7f_hidden\x1b\\X",
        b"\x1b[\xc3\xa931mX",
        b"\x1b[\xe931mX",
        b"\x1b[\x7f31mX",
        b"\x1bP\xc3\xa9$qm\x1b\\X",
        b"\x1bP\xe9$qm\x1b\\X",
        b"\x1bP\x7f$qm\x1b\\X",
    ];

    fn replayed(source: &Terminal) -> Terminal {
        let (cols, rows) = source.size();
        let mut replica = Terminal::new(cols, rows);
        replica.process(source.export_screen_restore_sequence().as_bytes());
        replica.process(&source.unfinished_sequence());
        replica
    }

    fn assert_same(replica: &Terminal, source: &Terminal, what: &str) {
        assert_eq!(
            replica.export_screen_restore_sequence(),
            source.export_screen_restore_sequence(),
            "{what}"
        );
    }

    #[test]
    fn a_replay_completes_a_sequence_split_anywhere() {
        let text = SEQUENCES.iter().map(|sequence| sequence.as_bytes());
        for bytes in text.chain(BYTE_SEQUENCES.iter().copied()) {
            let sequence = String::from_utf8_lossy(bytes);
            for at in 0..=bytes.len() {
                let mut source = Terminal::new(20, 5);
                source.process(b"a");
                source.process(&bytes[..at]);
                let mut replica = replayed(&source);
                let title_pending = source.title().is_empty();
                source.process(&bytes[at..]);
                replica.process(&bytes[at..]);
                // A replay does not carry a title already set.
                if title_pending {
                    assert_eq!(replica.title(), source.title(), "{sequence:?} at {at}");
                }
                assert_same(&replica, &source, &format!("{sequence:?} at {at}"));
            }
        }
    }

    /// A `ü`, which `BYTES` cannot form, prints only with the parser in its
    /// ground state.
    #[test]
    fn the_sequence_is_empty_exactly_in_the_ground_state() {
        const BYTES: &[u8] =
            b"\x1b\x1b\x1b\x1b[]PX^_Gc\\;:?013mhlq $!<=a\x07\x18\x1a\n\x7f\x80\xa9\xc3\xe9";
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        for _ in 0..30_000 {
            let stream: Vec<u8> = (0..next(14)).map(|_| BYTES[next(BYTES.len())]).collect();
            let mut terminal = Terminal::new(80, 24);
            // In two reads, so state is carried between them.
            let at = next(stream.len() + 1);
            terminal.process(&stream[..at]);
            terminal.process(&stream[at..]);
            let empty = terminal.unfinished_sequence().is_empty();
            terminal.process("ü".as_bytes());
            let grid = terminal.active_grid();
            let printed = (0..grid.rows())
                .filter_map(|row| grid.row(row))
                .any(|cells| cells.iter().any(|cell| cell.c() == 'ü'));
            assert_eq!(empty, printed, "{:?}", String::from_utf8_lossy(&stream));
        }
    }

    #[test]
    fn an_over_long_sequence_is_bounded_and_prints_nothing() {
        let long = "A".repeat(3 * MAX_UNFINISHED_SEQUENCE_BYTES);
        for opener in ["\x1b]0;", "\x1bP$q", "\x1b_G", "\x1b_Y", "\x1b["] {
            let mut source = Terminal::new(20, 5);
            source.process(b"a");
            source.process(opener.as_bytes());
            // A CSI's parameters are digits.
            let payload = if opener == "\x1b[" {
                long.replace('A', "1")
            } else {
                long.clone()
            };
            source.process(payload.as_bytes());
            let kept = source.unfinished_sequence().len();
            assert!(
                kept > 0 && kept <= MAX_UNFINISHED_SEQUENCE_BYTES + 4,
                "{opener:?}: {kept}"
            );
            let mut replica = replayed(&source);
            let tail: &[u8] = if opener == "\x1b[" {
                b"mZ"
            } else if opener == "\x1b]0;" {
                b"AAA\x07Z"
            } else {
                b"AAA\x1b\\Z"
            };
            source.process(tail);
            replica.process(tail);
            assert_same(&replica, &source, opener);
        }
    }

    /// An image over the cap is swallowed, not printed. The target never
    /// gets it, so its cursor does not move past it as the source's does.
    #[test]
    fn an_over_long_image_prints_no_payload() {
        let sixel = format!(
            "\x1bPq#0;2;0;0;0{}",
            "~".repeat(2 * MAX_UNFINISHED_SEQUENCE_BYTES)
        );
        let kitty = format!("\x1b_Ga=T,f=24,s=200,v=200;{}", "A".repeat(160_000));
        for image in [sixel, kitty] {
            let mut source = Terminal::new(20, 5);
            source.process(b"a");
            source.process(image.as_bytes());
            let mut replica = replayed(&source);
            source.process(b"\x1b\\Z");
            replica.process(b"\x1b\\Z");
            let row = |terminal: &Terminal| {
                let row = terminal.active_grid().row(0).expect("row");
                row.iter().map(|cell| cell.c()).collect::<String>()
            };
            assert_eq!(row(&replica).trim_end(), "aZ", "{:?}", &image[..6]);
            println!(
                "IMAGE {:?} source cursor {:?} target {:?}",
                &image[..6],
                source.cursor().col,
                replica.cursor().col
            );
        }
    }

    /// r7-mirror-02: a viewer fed the rewritten output as text ends each
    /// string where the source does.
    #[test]
    fn a_rewritten_8_bit_st_keeps_a_viewer_in_step_at_every_split() {
        const STREAMS: &[&[u8]] = &[
            b"\x1bPq#0;2;0;0;0~~\x9cafter",
            b"\x1bP$qm\x9cafter",
            b"\x1b_Ga=q,i=1,s=1,v=1;AAAA\x9cafter",
            b"\x1bP$qm\xc3\x9cafter",
            b"\x1b]0;a\xc3\x9cb\x07after",
            b"\xc3\x9c plain \x9cafter",
            b"\x1b_Y\xc3\x9chidden\x1b\\after",
        ];
        for stream in STREAMS {
            for at in 0..=stream.len() {
                let mut source = Terminal::new(20, 5);
                source.process(stream);
                let mut rewrite = Terminal::eight_bit_st_rewriter();
                let mut sent = Vec::new();
                for part in [&stream[..at], &stream[at..]] {
                    sent.extend(rewrite(part).unwrap_or_else(|| part.to_vec()));
                }
                // The text a viewer gets drops a stray C1 byte.
                let text: String = sent.utf8_chunks().map(|chunk| chunk.valid()).collect();
                let mut viewer = Terminal::new(20, 5);
                viewer.process(text.as_bytes());
                let what = format!("{:?} at {at}", String::from_utf8_lossy(stream));
                assert_eq!(viewer.title(), source.title(), "{what}");
                assert_eq!(viewer.content(), source.content(), "{what}");
            }
        }
    }

    /// r5-core-01: a snapshot taken at any byte, also between the ESC and the
    /// backslash of a terminator, loses nothing.
    #[test]
    fn a_snapshot_completes_a_sequence_split_anywhere() {
        const MORE: &[&str] = &[
            "\x1b]8;;http://e/2\x1b\\link\x1b]8;;\x1b\\ end",
            "\x1b_x\x1b\\text",
            "\x1b]0;a\x1b_Ga=q,i=1;AAAA\x1b\\b\x07text",
            "\x1b[3\x1b_Ga=q,i=1;AAAA\x1b\\1mred",
        ];
        let text = SEQUENCES
            .iter()
            .chain(MORE)
            .map(|sequence| sequence.as_bytes());
        for bytes in text.chain(BYTE_SEQUENCES.iter().copied()) {
            let sequence = String::from_utf8_lossy(bytes);
            for at in 0..=bytes.len() {
                let mut source = Terminal::new(20, 5);
                source.process(b"a");
                source.process(&bytes[..at]);
                let mut replica = Terminal::new(20, 5);
                replica.restore_from_snapshot(source.capture_snapshot());
                source.process(&bytes[at..]);
                replica.process(&bytes[at..]);
                let what = format!("{sequence:?} at {at}");
                assert_eq!(replica.title(), source.title(), "{what}");
                assert_eq!(
                    replica.get_all_hyperlinks().len(),
                    source.get_all_hyperlinks().len(),
                    "{what}"
                );
                assert_same(&replica, &source, &what);
            }
        }
    }

    /// The bytes come from a state file: only an open sequence is taken up.
    #[test]
    fn input_that_is_no_open_sequence_runs_nothing() {
        for input in [
            "\x1b]0;T\x07",
            "\x1b]0;T\x1b\\",
            "\x1b]0;T\x07\x1b",
            "\x1b[2J\x1b",
            "text\x1b",
            "text\x1b_",
            "text\x1b_Ga=q",
            "\x1b]0;T\x07\x1b_Ga=q",
            "\x1b]0;T\x1b_Ga=q,i=1;AAAA\x1b\\",
            "\x1b]0;T\x1b_Ga=q,i=1;AAAA\x1b\\\x1b",
            "\x1b_Ga=q,i=1;AAAA\x1b\\\x1b_Ga=q",
            "\x1b]0;T\x1b\x1b",
            "\x1b]0;T\x1b_X",
        ] {
            let mut term = Terminal::new(20, 5);
            term.process(b"a");
            term.resume_unfinished_input(input.as_bytes());
            assert_eq!(term.unfinished_sequence(), b"", "{input:?}");
            term.process(b"z");
            assert_eq!(term.content().trim_end(), "az", "{input:?}");
            assert_eq!(term.title(), "", "{input:?}");
            assert!(term.drain_responses().is_empty(), "{input:?}");
        }
    }
}
