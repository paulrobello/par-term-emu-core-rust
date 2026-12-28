//! The filter between a pane's output and a user's terminal, where the bytes
//! go there as they are: passthrough attach and the raw pane stream.
//!
//! It drops the queries the daemon's pane terminal answers (a host that
//! answered too would type a second reply into the program), keeps the
//! pane's title pushes and pops off the host's title stack, and, for a host
//! with a status row below the pane, keeps regions and cursor moves inside
//! the pane's rows. Everything else passes byte for byte. A sequence split
//! across chunks is held until it can be told apart.

use std::borrow::Cow;

/// The cell border capability query, `DCS 1 + b cell-border;q ST`.
pub(crate) const CELL_BORDER_QUERY: &[u8] = b"\x1bP1+bcell-border;q\x1b\\";

/// ED 3 as the daemon's `clear-history` puts it into a pane's output. The
/// extra parameter changes nothing in a terminal that follows the pane, and
/// marks what must not erase the history of a user's own terminal.
pub(crate) const CLEAR_HISTORY: &[u8] = b"\x1b[3;7773J";

/// cap: Bytes of one undecided sequence the pane output filter holds back.
/// Bytes of an undecided sequence held back. A longer one is no sequence
/// this filter looks for, and passes.
const MAX_HELD: usize = 128;

/// What the pane's output goes to.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Target {
    /// The pane's rows when the host has rows below them that are not the
    /// pane's.
    pub rows: Option<usize>,
    /// The daemon answers the cell border query.
    pub cell_borders: bool,
}

/// A sequence whose host form depends on the pane's state at that point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// `CSI ! p`, passed on: the host's region is to be set again without
    /// moving the cursor.
    SoftReset,
    /// `CSI 23 t`, dropped: the title it brought back is to be written.
    TitlePop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Edit {
    /// Bytes of the input up to the end of the sequence.
    pub input: usize,
    /// Bytes of the output the caller's addition follows.
    pub output: usize,
    pub step: Step,
}

pub(crate) struct Filtered<'a> {
    pub bytes: Cow<'a, [u8]>,
    pub edits: Vec<Edit>,
}

/// A control string, by what ends it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Text {
    bel_ends: bool,
    dropped: bool,
}

#[derive(Debug, Clone, Copy, Default)]
enum State {
    #[default]
    Ground,
    /// An ESC is held.
    Escape,
    /// `ESC #` is held.
    Hash,
    Csi,
    /// A CSI too long to hold: passing to its final byte.
    LongCsi,
    /// An OSC's command, held while it can still be a color query.
    Osc,
    /// A DCS's parameters, held to its final byte.
    Dcs,
    /// Held while it matches [`CELL_BORDER_QUERY`].
    Border,
    Text(Text),
    /// An ESC inside a string: its terminator, or a new sequence.
    TextEscape(Text),
}

#[derive(Debug, Default)]
pub(crate) struct HostFilter {
    state: State,
    held: Vec<u8>,
    /// The held escape also ends a passed string: what the host still needs
    /// to close it, should the escape be dropped.
    closes: Option<&'static [u8]>,
}

/// What an OSC's opening bytes say about it.
enum Opener {
    Undecided,
    Query,
    Other,
}

/// `OSC 10;?`, `11;?` and `12;?`, with the spaces the daemon ignores.
/// `held` starts at the ESC.
fn color_query(held: &[u8]) -> Opener {
    let body = &held[2..];
    let named = body
        .iter()
        .zip([&b"1"[..], b"012", b";"])
        .all(|(byte, fits)| fits.contains(byte));
    if !named {
        return Opener::Other;
    }
    let mut value = body.iter().skip(3).skip_while(|&&b| b == b' ');
    match value.next() {
        None => Opener::Undecided,
        Some(b'?') => match value.find(|&&b| b != b' ') {
            None => Opener::Undecided,
            Some(0x07 | 0x1b | b';') => Opener::Query,
            Some(_) => Opener::Other,
        },
        Some(_) => Opener::Other,
    }
}

/// A complete CSI without its `ESC [` and final byte.
struct Csi<'a> {
    /// The private marker and the intermediates.
    marks: Vec<u8>,
    params: &'a [u8],
}

impl<'a> Csi<'a> {
    fn parse(body: &'a [u8]) -> Self {
        let start = usize::from(matches!(body.first(), Some(b'<'..=b'?')));
        let end = body[start..]
            .iter()
            .position(|b| !matches!(b, b'0'..=b';' | 0x7f))
            .map_or(body.len(), |at| start + at);
        let mut marks = body[..start].to_vec();
        marks.extend(body[end..].iter().filter(|&&b| b != 0x7f));
        Self {
            marks,
            params: &body[start..end],
        }
    }

    /// Parameter `index` as the daemon reads it: 0 when missing.
    fn param(&self, index: usize) -> usize {
        let field = self.params.split(|&b| b == b';').nth(index);
        field
            .and_then(|field| field.split(|&b| b == b':').next())
            .unwrap_or_default()
            .iter()
            .filter(|b| b.is_ascii_digit())
            .fold(0usize, |n, &b| {
                (n * 10 + usize::from(b - b'0')).min(usize::from(u16::MAX))
            })
    }

    /// Whether the daemon's pane terminal replies to this.
    fn answered(&self, action: u8) -> bool {
        let first = self.param(0);
        match (self.marks.as_slice(), action) {
            (b"" | b"?" | b">", b'c') => true,
            (b"" | b"?", b'n') => matches!(first, 5 | 6),
            (b">", b'q') => true,
            (b"", b'x') => true,
            (b"*", b'y') => true,
            (b"$" | b"?$", b'p') => true,
            (b"?", b'u') => true,
            (b"?", b'm') => first == 4,
            (b"#", b'R') => true,
            (b"", b't') => matches!(first, 11 | 13 | 14 | 16 | 18 | 19),
            _ => false,
        }
    }
}

impl HostFilter {
    pub(crate) fn feed<'a>(&mut self, data: &'a [u8], target: Target) -> Filtered<'a> {
        if matches!(self.state, State::Ground) && !data.contains(&0x1b) {
            return Filtered {
                bytes: Cow::Borrowed(data),
                edits: Vec::new(),
            };
        }
        let mut out = Vec::with_capacity(data.len() + 16);
        let mut edits = Vec::new();
        for (at, &byte) in data.iter().enumerate() {
            if let Some(step) = self.byte(byte, target, &mut out) {
                edits.push(Edit {
                    input: at + 1,
                    output: out.len(),
                    step,
                });
            }
        }
        Filtered {
            bytes: Cow::Owned(out),
            edits,
        }
    }

    /// Pass what is held, then `byte`.
    fn release(&mut self, byte: u8, out: &mut Vec<u8>) {
        out.append(&mut self.held);
        out.push(byte);
    }

    /// The held sequence goes no further.
    fn discard(&mut self, out: &mut Vec<u8>) {
        self.held.clear();
        if let Some(end) = self.closes.take() {
            out.extend_from_slice(end);
        }
    }

    fn escape(&mut self) {
        self.closes = None;
        self.held.clear();
        self.held.push(0x1b);
        self.state = State::Escape;
    }

    fn byte(&mut self, byte: u8, target: Target, out: &mut Vec<u8>) -> Option<Step> {
        // CAN and SUB end any sequence, and ESC starts the next one.
        match (self.state, byte) {
            (State::Text(text), 0x18 | 0x1a) | (State::TextEscape(text), 0x18 | 0x1a) => {
                if !text.dropped {
                    self.release(byte, out);
                }
                self.held.clear();
                self.state = State::Ground;
                return None;
            }
            (State::Text(text), 0x1b) => {
                self.held.clear();
                self.held.push(0x1b);
                self.state = State::TextEscape(text);
                return None;
            }
            (State::TextEscape(text), _) => {
                if byte == b'\\' {
                    if !text.dropped {
                        self.release(byte, out);
                    }
                    self.held.clear();
                    self.state = State::Ground;
                    return None;
                }
                // A second ESC: the first goes to the host if the string did.
                if byte == 0x1b {
                    if !text.dropped {
                        out.push(0x1b);
                    }
                    self.escape();
                    self.closes = (!text.dropped).then_some(b"\\".as_slice());
                    return None;
                }
                self.closes = (!text.dropped).then_some(b"\x1b\\".as_slice());
                self.state = State::Escape;
            }
            (_, 0x18 | 0x1a) => {
                self.release(byte, out);
                self.state = State::Ground;
                return None;
            }
            (State::Text(_), _) => {}
            (State::Border, _) => {}
            // The terminator of a color query is the string's to read.
            (State::Osc, 0x1b) => {}
            (_, 0x1b) => {
                out.append(&mut self.held);
                self.escape();
                return None;
            }
            _ => {}
        }
        match self.state {
            State::Ground => out.push(byte),
            State::Escape => return self.after_escape(byte, target, out),
            State::Hash => {
                self.release(byte, out);
                self.state = State::Ground;
                if byte == b'8' {
                    set_region(target, out);
                }
            }
            State::Csi => return self.csi(byte, target, out),
            State::LongCsi => {
                out.push(byte);
                if (0x40..=0x7e).contains(&byte) {
                    self.state = State::Ground;
                }
            }
            State::Osc => self.osc(byte, out),
            State::Dcs => self.dcs(byte, target, out),
            State::Border => {
                if CELL_BORDER_QUERY.get(self.held.len()) == Some(&byte) {
                    self.held.push(byte);
                    if self.held == CELL_BORDER_QUERY {
                        self.discard(out);
                        self.state = State::Ground;
                    }
                } else {
                    let text = Text {
                        bel_ends: false,
                        dropped: false,
                    };
                    // The ST's ESC may have been held.
                    let escaped = self.held.last() == Some(&0x1b);
                    if escaped {
                        self.held.pop();
                    }
                    out.append(&mut self.held);
                    self.state = State::Text(text);
                    if escaped {
                        self.held.push(0x1b);
                        self.state = State::TextEscape(text);
                    }
                    return self.byte(byte, target, out);
                }
            }
            State::Text(text) => {
                if !text.dropped {
                    out.push(byte);
                }
                if byte == 0x07 && text.bel_ends {
                    self.state = State::Ground;
                }
            }
            State::TextEscape(_) => unreachable!("left above"),
        }
        None
    }

    /// Hold `ESC` and `byte` alone: what stood between them runs first.
    fn opener(&mut self, byte: u8, out: &mut Vec<u8>) {
        out.extend(self.held.drain(1..));
        self.held.push(byte);
    }

    fn after_escape(&mut self, byte: u8, target: Target, out: &mut Vec<u8>) -> Option<Step> {
        let text = |bel_ends| {
            State::Text(Text {
                bel_ends,
                dropped: false,
            })
        };
        match byte {
            b'[' => {
                self.held.push(byte);
                self.state = State::Csi;
            }
            b']' => {
                self.opener(byte, out);
                self.state = State::Osc;
            }
            b'P' => {
                self.opener(byte, out);
                self.state = State::Dcs;
            }
            b'#' => {
                self.opener(byte, out);
                self.state = State::Hash;
            }
            b'_' | b'^' | b'X' => {
                self.release(byte, out);
                self.state = text(false);
            }
            b'c' => {
                self.release(byte, out);
                self.state = State::Ground;
                set_region(target, out);
            }
            // A control runs and the escape goes on.
            0x00..=0x1f => {
                self.held.push(byte);
                if self.held.len() >= MAX_HELD {
                    out.append(&mut self.held);
                    self.state = State::Ground;
                }
            }
            _ => {
                self.release(byte, out);
                self.state = State::Ground;
            }
        }
        None
    }

    fn csi(&mut self, byte: u8, target: Target, out: &mut Vec<u8>) -> Option<Step> {
        match byte {
            0x40..=0x7e => {
                self.state = State::Ground;
                let held = std::mem::take(&mut self.held);
                // A control inside runs even when the sequence is dropped.
                let (controls, body): (Vec<u8>, Vec<u8>) =
                    held[1..].iter().partition(|&&b| b < 0x20);
                let csi = Csi::parse(&body[1..]);
                let own_clear =
                    byte == b'J' && body[..] == CLEAR_HISTORY[1..CLEAR_HISTORY.len() - 1];
                if csi.answered(byte) || own_clear {
                    self.discard(out);
                    out.extend_from_slice(&controls);
                    return None;
                }
                // The host's title stack holds the client's entry alone.
                match (byte, csi.param(0)) {
                    (b't', 22) if csi.marks.is_empty() => {
                        self.discard(out);
                        out.extend_from_slice(&controls);
                        return None;
                    }
                    (b't', 23) if csi.marks.is_empty() => {
                        self.discard(out);
                        out.extend_from_slice(&controls);
                        return Some(Step::TitlePop);
                    }
                    _ => {}
                }
                match target.rows {
                    Some(rows) if csi.marks.is_empty() && byte == b'r' => {
                        let bottom = csi.param(1);
                        if bottom == 0 || bottom > rows {
                            let top = csi.param(0).max(1);
                            out.extend_from_slice(&controls);
                            out.extend_from_slice(format!("\x1b[{top};{rows}r").as_bytes());
                            return None;
                        }
                    }
                    Some(rows)
                        if csi.marks.is_empty()
                            && matches!(byte, b'H' | b'f' | b'd')
                            && csi.param(0) > rows =>
                    {
                        let rest = csi
                            .params
                            .iter()
                            .position(|&b| b == b';')
                            .map_or(&[][..], |at| &csi.params[at..]);
                        out.extend_from_slice(&controls);
                        out.extend_from_slice(format!("\x1b[{rows}").as_bytes());
                        out.extend_from_slice(rest);
                        out.push(byte);
                        return None;
                    }
                    _ => {}
                }
                let soft_reset = csi.marks == b"!" && byte == b'p';
                out.extend_from_slice(&held);
                out.push(byte);
                return soft_reset.then_some(Step::SoftReset);
            }
            _ => {
                self.held.push(byte);
                if self.held.len() >= MAX_HELD {
                    out.append(&mut self.held);
                    self.state = State::LongCsi;
                }
            }
        }
        None
    }

    fn osc(&mut self, byte: u8, out: &mut Vec<u8>) {
        self.held.push(byte);
        match color_query(&self.held) {
            Opener::Undecided if self.held.len() < MAX_HELD => {}
            Opener::Query => {
                let dropped = Text {
                    bel_ends: true,
                    dropped: true,
                };
                self.discard(out);
                self.state = match byte {
                    0x07 => State::Ground,
                    0x1b => {
                        self.held.push(0x1b);
                        State::TextEscape(dropped)
                    }
                    _ => State::Text(dropped),
                };
            }
            _ => {
                // The last byte may end the string or start a new sequence.
                self.held.pop();
                out.append(&mut self.held);
                let text = Text {
                    bel_ends: true,
                    dropped: false,
                };
                self.state = State::Text(text);
                match byte {
                    0x07 => {
                        out.push(byte);
                        self.state = State::Ground;
                    }
                    0x1b => {
                        self.held.push(0x1b);
                        self.state = State::TextEscape(text);
                    }
                    _ => out.push(byte),
                }
            }
        }
    }

    fn dcs(&mut self, byte: u8, target: Target, out: &mut Vec<u8>) {
        self.held.push(byte);
        if !(0x40..=0x7e).contains(&byte) {
            if self.held.len() >= MAX_HELD {
                out.append(&mut self.held);
                self.state = State::Text(Text {
                    bel_ends: false,
                    dropped: false,
                });
            }
            return;
        }
        // XTGETTCAP (`+q`) and DECRQSS (`$q`).
        let dropped =
            byte == b'q' && matches!(self.held[..self.held.len() - 1].last(), Some(b'+' | b'$'));
        if target.cell_borders && CELL_BORDER_QUERY.starts_with(&self.held) {
            self.state = State::Border;
            return;
        }
        if dropped {
            self.discard(out);
        }
        out.append(&mut self.held);
        self.state = State::Text(Text {
            bel_ends: false,
            dropped,
        });
    }
}

/// Keep the host's scroll region on the pane's rows.
fn set_region(target: Target, out: &mut Vec<u8>) {
    if let Some(rows) = target.rows {
        out.extend_from_slice(format!("\x1b[1;{rows}r").as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_border_query_of_its_namespace_is_dropped_at_every_split() {
        let before = b"before\x1bP1+bcell-border;pen;3;16;fg;0;1\x1b\\";
        let after = b"\x1b[=cafter\x1bP1+bcell-border;qx\x1b\\\x1bP1+bce\x1b[31m";
        let stream = [before.as_slice(), CELL_BORDER_QUERY, after.as_slice()].concat();
        let target = Target {
            rows: None,
            cell_borders: true,
        };
        for split in 0..=stream.len() {
            let mut filter = HostFilter::default();
            let mut output = filter.feed(&stream[..split], target).bytes.into_owned();
            output.extend_from_slice(&filter.feed(&stream[split..], target).bytes);
            assert_eq!(
                output.escape_ascii().to_string(),
                [before.as_slice(), after.as_slice()]
                    .concat()
                    .escape_ascii()
                    .to_string(),
                "split at {split}"
            );
        }
        // A daemon without the feature answers nothing, so the host may.
        let mut filter = HostFilter::default();
        let output = filter.feed(CELL_BORDER_QUERY, Target::default());
        assert_eq!(&*output.bytes, CELL_BORDER_QUERY);
    }

    #[test]
    fn the_daemons_history_clear_stays_off_a_host_and_the_programs_passes() {
        let program: &[u8] = b"a\x1b[3Jb\x1b[?3;7773Jc";
        let stream = [b"x", CLEAR_HISTORY, b"y\x1b[3;\r7773J", program].concat();
        for split in 0..=stream.len() {
            let mut filter = HostFilter::default();
            let mut output = filter
                .feed(&stream[..split], Target::default())
                .bytes
                .into_owned();
            output.extend_from_slice(&filter.feed(&stream[split..], Target::default()).bytes);
            assert_eq!(
                output.escape_ascii().to_string(),
                [b"xy\r", program].concat().escape_ascii().to_string(),
                "split at {split}"
            );
        }
    }

    /// Without a row below the pane, only queries and title operations are
    /// touched.
    #[test]
    fn a_host_of_the_panes_size_keeps_its_regions_and_moves() {
        let stream: &[u8] = b"\x1b[r\x1b[999;1H\x1b[999d\x1bc\x1b#8\x1b[!p";
        let mut filter = HostFilter::default();
        let output = filter.feed(stream, Target::default());
        assert_eq!(&*output.bytes, stream);
    }

    #[test]
    fn an_endless_sequence_is_not_held() {
        let mut filter = HostFilter::default();
        let mut stream = b"\x1b[".to_vec();
        stream.extend_from_slice(&[b'0'; 4 * MAX_HELD]);
        let output = filter.feed(&stream, Target::default());
        assert_eq!(&*output.bytes, stream.as_slice());
        assert!(filter.held.is_empty());

        // Controls inside an escape are held with it, up to the same bound.
        let mut stream = vec![0x1b];
        stream.extend_from_slice(&[b'\n'; 1000]);
        let output = filter.feed(&stream, Target::default());
        assert_eq!(&*output.bytes, stream.as_slice());
        assert!(filter.held.is_empty());
    }

    /// The escape that ends a passed string is often the next sequence's own.
    #[test]
    fn a_drop_leaves_no_string_open_on_the_host() {
        let cases: [(&[u8], &[u8]); 4] = [
            (b"\x1b]0;t\x1b[cb", b"\x1b]0;t\x1b\\b"),
            (b"\x1b]0;t\x1b\x1b[cb", b"\x1b]0;t\x1b\\b"),
            (b"\x1b]11;?\x1b\x1b[cb", b"b"),
            (
                b"\x1bPtmux;\x1b\x1b]0;x\x07\x1b\\",
                b"\x1bPtmux;\x1b\x1b]0;x\x07\x1b\\",
            ),
        ];
        for (stream, expected) in cases {
            for split in 0..=stream.len() {
                let mut filter = HostFilter::default();
                let target = Target::default();
                let mut output = filter.feed(&stream[..split], target).bytes.into_owned();
                output.extend_from_slice(&filter.feed(&stream[split..], target).bytes);
                assert_eq!(
                    output.escape_ascii().to_string(),
                    expected.escape_ascii().to_string(),
                    "split {split} of {}",
                    stream.escape_ascii()
                );
            }
        }
    }
}
