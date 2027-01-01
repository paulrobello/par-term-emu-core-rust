//! Removes inline image data from the output handed to the output callbacks,
//! for the chunks of a terminal with graphics off: Sixel, Kitty graphics and
//! OSC 1337 inline images. Everything else passes byte for byte.
//!
//! A sequence is kept or dropped whole, by the mode in force when its header
//! named it. No payload is stored, only a header until then: an OSC 1337 one
//! up to the terminal's OSC limit, past which the terminal accepts nothing of
//! it, and a DCS one up to a fixed size, past which it is forwarded as it
//! arrives and a Sixel is then cancelled.

use crate::graphics::iterm::ITermParser;
use std::borrow::Cow;

/// cap: Bytes of a DCS introducer held back until its final byte. A longer
/// one is forwarded as it arrives. An OSC 1337 header is held up to the
/// terminal's `max_osc_data_length` instead.
const MAX_HELD_HEADER_BYTES: usize = 8 * 1024;

const ESC: u8 = 0x1b;

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    /// Forwarding.
    #[default]
    Pass,
    Escape,
    DcsHeader,
    /// A DCS header too long to hold: forwarded so far.
    DcsSent,
    Apc,
    OscHeader,
    DropSixel,
    DropOsc,
    /// An ESC ended a dropped string: a `\` after it belongs to that string.
    DropEnded,
    DropKitty,
    DropKittyEscape,
}

#[derive(Default)]
pub(crate) struct ImageStrip {
    state: State,
    held: Vec<u8>,
    /// The held OSC began like an inline image: its header ends at a `:`.
    file: bool,
    /// A dropped `MultipartFile` is open: its parts are dropped too.
    multipart: bool,
}

impl ImageStrip {
    /// `multipart`: the parts of an image not to forward are arriving.
    pub(crate) fn new(multipart: bool) -> Self {
        Self {
            multipart,
            ..Self::default()
        }
    }

    /// Whether the last sequence fed is, so far, not forwarded.
    pub(crate) fn withholds(&self) -> bool {
        !matches!(self.state, State::Pass | State::DcsSent)
    }

    /// What of `data` to forward. `strip` is whether graphics are off,
    /// `max_osc` the terminal's `max_osc_data_length`.
    pub(crate) fn feed<'a>(
        &mut self,
        data: &'a [u8],
        strip: bool,
        max_osc: usize,
    ) -> Cow<'a, [u8]> {
        if self.state == State::Pass
            && ((!strip && !self.multipart) || memchr::memchr(ESC, data).is_none())
        {
            return Cow::Borrowed(data);
        }
        let mut out = Vec::with_capacity(self.held.len() + data.len());
        let mut at = 0;
        while at < data.len() {
            // Text and image payload move in runs.
            let rest = &data[at..];
            let run = match self.state {
                State::Pass => memchr::memchr(ESC, rest).unwrap_or(rest.len()),
                State::DropKitty => memchr::memchr2(ESC, 0x9c, rest).unwrap_or(rest.len()),
                _ => 0,
            };
            if run > 0 {
                if self.state == State::Pass {
                    out.extend_from_slice(&rest[..run]);
                }
                at += run;
                continue;
            }
            self.step(data[at], strip, &mut out);
            // `ESC ]` is not part of what the terminal counts.
            if self.state == State::OscHeader && self.held.len() - self.introducer() > max_osc {
                self.flush(&mut out);
            }
            at += 1;
        }
        Cow::Owned(out)
    }

    fn step(&mut self, byte: u8, strip: bool, out: &mut Vec<u8>) {
        use State::*;
        match self.state {
            Pass if byte == ESC && (strip || self.multipart) => self.open(),
            Pass => out.push(byte),
            Escape => match byte {
                b'P' if strip => self.hold(byte, DcsHeader, out),
                // The Kitty pre-filter reads only an adjacent `ESC _`.
                b'_' if strip && self.held.len() == 1 => self.hold(byte, Apc, out),
                b']' => {
                    self.file = false;
                    self.hold(byte, OscHeader, out);
                }
                // The parser runs or ignores these and stays in the escape.
                0x00..=0x17 | 0x19 | 0x1c..=0x1f | 0x7f..=0xff => self.hold(byte, Escape, out),
                _ => self.release(byte, strip, out),
            },
            DcsHeader => match byte {
                b'q' if strip => self.discard(DropSixel, out),
                // Parameters, and the bytes a DCS header ignores.
                b'0'..=b';' | 0x00..=0x17 | 0x19 | 0x1c..=0x1f | 0x7f..=0xff => {
                    self.hold(byte, DcsHeader, out)
                }
                _ => self.release(byte, strip, out),
            },
            DcsSent => match byte {
                // CAN ends the sequence the viewer has half of.
                b'q' if strip => {
                    out.push(0x18);
                    self.state = DropSixel;
                }
                b'0'..=b';' | 0x00..=0x17 | 0x19 | 0x1c..=0x1f | 0x7f..=0xff => out.push(byte),
                _ => {
                    self.state = Pass;
                    self.step(byte, strip, out);
                }
            },
            Apc => match byte {
                b'G' if strip => self.discard(DropKitty, out),
                _ => self.release(byte, strip, out),
            },
            OscHeader => match byte {
                0x07 | 0x18 | 0x1a => {
                    if self.drops_osc(strip) {
                        self.discard(Pass, out);
                    } else {
                        self.release(byte, strip, out);
                    }
                }
                ESC => {
                    if self.drops_osc(strip) {
                        self.discard(DropEnded, out);
                    } else {
                        self.release(byte, strip, out);
                    }
                }
                _ => {
                    self.hold(byte, OscHeader, out);
                    self.classify_osc(byte, strip, out);
                }
            },
            DropSixel => match byte {
                ESC => self.state = DropEnded,
                0x18 | 0x1a | 0x9c => self.state = Pass,
                _ => {}
            },
            DropOsc => match byte {
                ESC => self.state = DropEnded,
                0x07 | 0x18 | 0x1a => self.state = Pass,
                _ => {}
            },
            DropEnded => {
                if byte == b'\\' {
                    self.state = Pass;
                } else {
                    self.open();
                    self.step(byte, strip, out);
                }
            }
            // The Kitty pre-filter ends a command at ST only.
            DropKitty => match byte {
                ESC => self.state = DropKittyEscape,
                0x9c => self.state = Pass,
                _ => {}
            },
            DropKittyEscape => match byte {
                b'\\' => self.state = Pass,
                ESC => {}
                _ => self.state = DropKitty,
            },
        }
    }

    /// An ESC: hold it until the next bytes name the sequence.
    fn open(&mut self) {
        self.held.clear();
        self.held.push(ESC);
        self.state = State::Escape;
    }

    fn hold(&mut self, byte: u8, next: State, out: &mut Vec<u8>) {
        self.held.push(byte);
        self.state = next;
        if next != State::OscHeader && self.held.len() > MAX_HELD_HEADER_BYTES {
            let sent = if next == State::DcsHeader {
                State::DcsSent
            } else {
                State::Pass
            };
            self.flush(out);
            self.state = sent;
        }
    }

    /// Forward what is held.
    fn flush(&mut self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.held);
        self.clear_held();
        self.state = State::Pass;
    }

    fn clear_held(&mut self) {
        self.held.clear();
        // A long header must not stay allocated for the pane's life.
        self.held.shrink_to(MAX_HELD_HEADER_BYTES);
    }

    /// No image: forward what is held, then `byte`.
    fn release(&mut self, byte: u8, strip: bool, out: &mut Vec<u8>) {
        self.flush(out);
        self.step(byte, strip, out);
    }

    /// The length of the held `ESC`, the bytes behind it and the introducer.
    fn introducer(&self) -> usize {
        let at = self.held[1..]
            .iter()
            .position(|byte| matches!(byte, b']' | b'P' | b'_'));
        at.map_or(self.held.len(), |at| at + 2)
    }

    fn discard(&mut self, next: State, out: &mut Vec<u8>) {
        // Controls between ESC and the introducer have run on the terminal.
        let end = self.introducer();
        out.extend(self.held[1..end].iter().filter(|&&byte| byte < 0x20));
        self.clear_held();
        self.state = next;
    }

    /// The held OSC's payload without the controls the parser ignores.
    fn osc_body(&self) -> Vec<u8> {
        self.held[self.introducer()..]
            .iter()
            .copied()
            .filter(|&byte| byte >= 0x20)
            .collect()
    }

    /// Release an OSC that can be no image as early as its name says so. Any
    /// header not decided here is decided by the terminator.
    fn classify_osc(&mut self, byte: u8, strip: bool, out: &mut Vec<u8>) {
        const COMMAND: &[u8] = b"1337;";
        // Longer than any name below, so later bytes need no new look.
        if self.held.len() <= 64 {
            let body = self.osc_body();
            let may_be_image = if body.len() <= COMMAND.len() {
                COMMAND.starts_with(&body)
            } else {
                let name = &body[COMMAND.len()..];
                body.starts_with(COMMAND)
                    && [&b"File="[..], b"MultipartFile=", b"FilePart=", b"FileEnd"]
                        .iter()
                        .any(|known| known.starts_with(name) || name.starts_with(known))
            };
            if !may_be_image {
                return self.flush(out);
            }
            self.file |= body.starts_with(b"1337;File=");
            if body == b"1337;FilePart=" {
                return self.decide_osc(strip, out);
            }
        }
        if byte == b':' && std::mem::take(&mut self.file) {
            self.decide_osc(strip, out);
        }
    }

    /// The held header is enough: drop or forward the rest of its sequence.
    fn decide_osc(&mut self, strip: bool, out: &mut Vec<u8>) {
        if self.drops_osc(strip) {
            self.discard(State::DropOsc, out);
        } else {
            self.flush(out);
        }
    }

    /// Whether the held OSC carries inline image data not to forward, read as
    /// `Terminal::handle_osc_iterm` reads it.
    fn drops_osc(&mut self, strip: bool) -> bool {
        let body = self.osc_body();
        let Some(data) = body.strip_prefix(b"1337;") else {
            return false;
        };
        // The parser keeps 16 parameters, `1337` being one, and drops the
        // rest; one that is not UTF-8 is skipped after that.
        let data: Vec<&str> = data
            .split(|&byte| byte == b';')
            .take(15)
            .filter_map(|part| std::str::from_utf8(part).ok())
            .collect();
        let data = data.join(";");
        let inline = |params: &str| {
            let mut parser = ITermParser::new();
            strip && parser.parse_params(params).is_ok() && parser.is_inline()
        };
        if let Some(rest) = data.strip_prefix("File=") {
            inline(rest.split(':').next().unwrap_or_default())
        } else if let Some(params) = data.strip_prefix("MultipartFile=") {
            self.multipart = inline(params);
            self.multipart
        } else if data.starts_with("FilePart=") {
            self.multipart
        } else if data == "FileEnd" {
            std::mem::take(&mut self.multipart)
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMAGES: &[&[u8]] = &[
        b"\x1bPq#0;2;100;0;0#0!6~\x1b\\",
        b"\x1bP0;1;0q#0;2;100;0;0#0!6~\x9c",
        b"\x1b_Ga=T,f=24,s=1,v=1;/wAA\x1b\\",
        b"\x1b]1337;File=inline=1:iVBORw0KGgo=\x07",
        b"\x1b]1337;File=name=YS5wbmc=;inline=1:iVBORw0KGgo=\x1b\\",
        b"\x1b]1337;MultipartFile=inline=1;size=8\x07\x1b]1337;FilePart=iVBORw0K\x07\x1b]1337;FileEnd\x07",
    ];

    const OTHERS: &[&[u8]] = &[
        b"plain \xc3\x9c text\r\n",
        b"\x1b[31mred\x1b[0m\x1b[c\x1b7\x1b8",
        b"\x1b]0;title\x07\x1b]8;;http://e/\x1b\\link\x1b]8;;\x1b\\",
        b"\x1bP$qm\x1b\\\x1bP+q544e\x1b\\\x1b_Xother\x1b\\",
        b"\x1b]1337;File=name=YS50eHQ=;size=2:aGk=\x07",
        b"\x1b]1337;File=inline=0:aGk=\x1b\\",
        b"\x1b]1337;MultipartFile=name=YS50eHQ=\x07\x1b]1337;FilePart=aGk=\x07\x1b]1337;FileEnd\x07",
        b"\x1b\n_Gi=1\x1b\\",
        b"\x1b]1337;SetUserVar=a=aGk=\x07\x1b]1337;CurrentDir=/\x07\x1b]133;A\x07",
    ];

    const MAX_OSC: usize = 1024 * 1024;

    fn fed(strip: bool, parts: &[&[u8]]) -> Vec<u8> {
        let mut filter = ImageStrip::default();
        let mut out = Vec::new();
        for part in parts {
            out.extend_from_slice(&filter.feed(part, strip, MAX_OSC));
        }
        assert!(!filter.withholds());
        out
    }

    #[test]
    fn images_are_removed_at_every_split() {
        for image in IMAGES {
            let stream = [&b"before"[..], image, b"\x1b[1mafter"].concat();
            for at in 0..=stream.len() {
                let (head, tail) = stream.split_at(at);
                assert_eq!(
                    fed(true, &[head, tail]),
                    b"before\x1b[1mafter",
                    "{image:?} at {at}"
                );
                assert_eq!(fed(false, &[head, tail]), stream);
            }
            let bytes: Vec<&[u8]> = stream.chunks(1).collect();
            assert_eq!(fed(true, &bytes), b"before\x1b[1mafter", "{image:?}");
        }
    }

    #[test]
    fn everything_else_passes_at_every_split() {
        for stream in OTHERS {
            for at in 0..=stream.len() {
                let (head, tail) = stream.split_at(at);
                assert_eq!(fed(true, &[head, tail]), *stream, "{stream:?} at {at}");
            }
        }
    }

    #[test]
    fn an_image_keeps_the_mode_its_start_met() {
        let multipart: &[&[u8]] = &[
            b"\x1b]1337;MultipartFile=inline=1\x07",
            b"\x1b]1337;FilePart=iVBORw0K\x07",
            b"\x1b]1337;FileEnd\x07",
        ];
        let splits = IMAGES[..5]
            .iter()
            .map(|image| image.split_at(image.len() - 4));
        for (head, tail) in splits {
            for first in [true, false] {
                let mut filter = ImageStrip::default();
                let mut out = filter.feed(head, first, MAX_OSC).into_owned();
                out.extend_from_slice(&filter.feed(tail, !first, MAX_OSC));
                let expected = if first {
                    Vec::new()
                } else {
                    [head, tail].concat()
                };
                assert_eq!(out, expected, "{head:?} {first}");
            }
        }
        for first in [true, false] {
            let mut filter = ImageStrip::default();
            let mut out = filter.feed(multipart[0], first, MAX_OSC).into_owned();
            for part in &multipart[1..] {
                out.extend_from_slice(&filter.feed(part, !first, MAX_OSC));
            }
            let expected = if first {
                Vec::new()
            } else {
                multipart.concat()
            };
            assert_eq!(out, expected, "{first}");
        }
    }

    /// `File=` with `metadata` bytes of name ahead of `inline`.
    fn long_header(metadata: usize, inline: u8) -> Vec<u8> {
        let mut stream = b"\x1b]1337;File=name=".to_vec();
        stream.resize(stream.len() + metadata, b'A');
        stream.extend_from_slice(b";inline=");
        stream.push(inline);
        stream.extend_from_slice(
            b":iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR4nGP4z8AARAwQCgAf7gP9i18U1AAAAABJRU5ErkJggg==\x07",
        );
        stream
    }

    fn assert_split(stream: &[u8], expected: &[u8]) {
        let len = stream.len();
        for at in [1, 3, 20, len / 2, len - 120, len - 1, len] {
            let (head, tail) = stream.split_at(at);
            assert!(fed(true, &[head, tail]) == expected, "split at {at}");
        }
        let reads: Vec<&[u8]> = stream.chunks(16 * 1024).collect();
        assert!(fed(true, &reads) == expected, "in reads");
    }

    #[test]
    fn long_metadata_the_terminal_accepts_is_filtered_by_its_inline_value() {
        let image = long_header(100_000, b'1');
        let mut term = crate::terminal::Terminal::new(20, 5);
        term.process(&image);
        assert_eq!(term.graphics_count() + term.scrollback_graphics_count(), 1);
        assert_split(&image, b"");
        let download = long_header(100_000, b'0');
        assert_split(&download, &download);
    }

    #[test]
    fn inline_past_the_parsers_last_parameter_leaves_a_download() {
        let stream = [
            &b"\x1b]1337;MultipartFile=name=YQ=="[..],
            &b";k=v".repeat(14),
            b";inline=1\x07\x1b]1337;FilePart=aGk=\x07\x1b]1337;FileEnd\x07",
        ]
        .concat();
        let mut term = crate::terminal::Terminal::new(20, 5);
        term.process(&stream);
        assert_eq!(term.get_completed_transfers().len(), 1);
        assert_eq!(fed(true, &[&stream]), stream);
    }

    #[test]
    fn a_header_past_the_terminals_limit_is_forwarded_and_not_kept() {
        let stream = long_header(MAX_OSC, b'1');
        let mut term = crate::terminal::Terminal::new(20, 5);
        term.process(&stream);
        assert_eq!(term.graphics_count(), 0);
        let mut filter = ImageStrip::default();
        let mut out = Vec::new();
        for read in stream.chunks(16 * 1024) {
            out.extend_from_slice(&filter.feed(read, true, MAX_OSC));
            assert!(filter.held.len() <= MAX_OSC + 2);
        }
        assert!(out == stream);
        assert!(filter.held.capacity() <= MAX_HELD_HEADER_BYTES);
    }

    #[test]
    fn a_sixel_with_a_header_too_long_to_hold_is_cancelled() {
        let mut header = b"\x1bP".to_vec();
        header.resize(3 * MAX_HELD_HEADER_BYTES, b'0');
        let sixel = [&header[..], b"q#0;2;100;0;0#0!6~\x1b\\after"].concat();
        let expected = [&header[..], b"\x18after"].concat();
        assert_split_dcs(&sixel, &expected);
        let query = [&header[..], b"$qm\x1b\\"].concat();
        assert_split_dcs(&query, &query);
    }

    fn assert_split_dcs(stream: &[u8], expected: &[u8]) {
        for at in [
            1,
            2,
            MAX_HELD_HEADER_BYTES,
            header_end(stream),
            stream.len() - 1,
        ] {
            let (head, tail) = stream.split_at(at);
            assert!(fed(true, &[head, tail]) == expected, "split at {at}");
        }
    }

    fn header_end(stream: &[u8]) -> usize {
        stream.iter().position(|&byte| byte == b'q').unwrap()
    }

    #[test]
    fn introducers_and_parameters_are_read_as_the_terminal_reads_them() {
        for (stream, expected) in [
            (&b"\x1b\n]1337;File=inline=1:AAAA\x07"[..], &b"\n"[..]),
            (b"\x1b\x7fP\xff1q~\x1b\\", b""),
            (b"\x1b]1337;MultipartFile=name=a:b;inline=1\x07", b""),
            (
                b"\x1b]1337;File=inline=1;inline=0:AAAA\x07",
                b"\x1b]1337;File=inline=1;inline=0:AAAA\x07",
            ),
        ] {
            for at in 0..=stream.len() {
                let (head, tail) = stream.split_at(at);
                assert_eq!(fed(true, &[head, tail]), expected, "{stream:?} at {at}");
            }
        }
    }
}
