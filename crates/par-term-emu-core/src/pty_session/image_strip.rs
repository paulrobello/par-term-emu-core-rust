//! Removes inline image data from the output handed to the output callbacks,
//! for the chunks of a terminal with graphics off: Sixel, Kitty graphics and
//! OSC 1337 inline images. Everything else passes byte for byte.
//!
//! A sequence is kept or dropped whole, by the mode in force when its header
//! named it. No payload is stored, only a header until it does that.

use crate::graphics::iterm::ITermParser;
use std::borrow::Cow;

/// cap: Bytes of a sequence header held back until it names the sequence.
/// A longer header is forwarded, with the rest of its sequence.
const MAX_HELD_HEADER_BYTES: usize = 8 * 1024;

const ESC: u8 = 0x1b;

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    /// Forwarding.
    #[default]
    Pass,
    Escape,
    DcsHeader,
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
    /// A dropped `MultipartFile` is open: its parts are dropped too.
    multipart: bool,
}

impl ImageStrip {
    /// Whether the last sequence fed is, so far, not forwarded.
    pub(crate) fn withholds(&self) -> bool {
        self.state != State::Pass
    }

    /// What of `data` to forward. `strip` is whether graphics are off.
    pub(crate) fn feed<'a>(&mut self, data: &'a [u8], strip: bool) -> Cow<'a, [u8]> {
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
                b'_' if strip => self.hold(byte, Apc, out),
                b']' => self.hold(byte, OscHeader, out),
                _ => self.release(byte, strip, out),
            },
            DcsHeader => match byte {
                b'q' if strip => self.discard(DropSixel),
                // Parameters, and the controls a DCS header ignores.
                b'0'..=b';' | 0x00..=0x17 | 0x19 | 0x1c..=0x1f | 0x7f => {
                    self.hold(byte, DcsHeader, out)
                }
                _ => self.release(byte, strip, out),
            },
            Apc => match byte {
                b'G' if strip => self.discard(DropKitty),
                _ => self.release(byte, strip, out),
            },
            OscHeader => match byte {
                0x07 | 0x18 | 0x1a => {
                    if self.drops_osc(strip) {
                        self.discard(Pass);
                    } else {
                        self.release(byte, strip, out);
                    }
                }
                ESC => {
                    if self.drops_osc(strip) {
                        self.discard(DropEnded);
                    } else {
                        self.release(byte, strip, out);
                    }
                }
                _ => {
                    self.hold(byte, OscHeader, out);
                    if self.state == OscHeader {
                        self.classify_osc(byte, strip, out);
                    }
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
        if self.held.len() > MAX_HELD_HEADER_BYTES {
            self.flush(out);
        }
    }

    /// Forward what is held.
    fn flush(&mut self, out: &mut Vec<u8>) {
        out.append(&mut self.held);
        self.state = State::Pass;
    }

    /// No image: forward what is held, then `byte`.
    fn release(&mut self, byte: u8, strip: bool, out: &mut Vec<u8>) {
        self.flush(out);
        self.step(byte, strip, out);
    }

    fn discard(&mut self, next: State) {
        self.held.clear();
        self.state = next;
    }

    /// The held OSC without `ESC ]` and the controls the parser ignores.
    fn osc_body(&self) -> Vec<u8> {
        self.held[2..]
            .iter()
            .copied()
            .filter(|&byte| byte >= 0x20)
            .collect()
    }

    /// Decide as early as the header allows, so other OSCs are not delayed.
    fn classify_osc(&mut self, byte: u8, strip: bool, out: &mut Vec<u8>) {
        const COMMAND: &[u8] = b"1337;";
        // Longer than any name below, so later bytes need no new check.
        if self.held.len() <= 64 {
            let body = self.osc_body();
            let may_be_image = if body.len() <= COMMAND.len() {
                COMMAND.starts_with(&body)
            } else {
                let name = &body[COMMAND.len().min(body.len())..];
                body.starts_with(COMMAND)
                    && [&b"File="[..], b"MultipartFile=", b"FilePart=", b"FileEnd"]
                        .iter()
                        .any(|known| known.starts_with(name) || name.starts_with(known))
            };
            if !may_be_image {
                return self.flush(out);
            }
        }
        // `File=` parameters end at the colon, a part's name at its `=`.
        let decided = match byte {
            b':' => self.osc_body().starts_with(b"1337;File="),
            b'=' => self.osc_body() == b"1337;FilePart=",
            _ => false,
        };
        if decided {
            if self.drops_osc(strip) {
                self.discard(State::DropOsc);
            } else {
                self.flush(out);
            }
        }
    }

    /// Whether the held OSC carries inline image data not to forward.
    fn drops_osc(&mut self, strip: bool) -> bool {
        let body = self.osc_body();
        let Some(command) = body.strip_prefix(b"1337;") else {
            return false;
        };
        let inline = |params: &[u8]| {
            let params = params
                .split(|&byte| byte == b':')
                .next()
                .unwrap_or_default();
            let mut parser = ITermParser::new();
            strip
                && parser
                    .parse_params(&String::from_utf8_lossy(params))
                    .is_ok()
                && parser.is_inline()
        };
        if let Some(params) = command.strip_prefix(b"File=") {
            inline(params)
        } else if let Some(params) = command.strip_prefix(b"MultipartFile=") {
            self.multipart = inline(params);
            self.multipart
        } else if command.starts_with(b"FilePart=") {
            self.multipart
        } else if command == b"FileEnd" {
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
        b"\x1b]1337;SetUserVar=a=aGk=\x07\x1b]1337;CurrentDir=/\x07\x1b]133;A\x07",
    ];

    fn fed(strip: bool, parts: &[&[u8]]) -> Vec<u8> {
        let mut filter = ImageStrip::default();
        let mut out = Vec::new();
        for part in parts {
            out.extend_from_slice(&filter.feed(part, strip));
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
                let mut out = filter.feed(head, first).into_owned();
                out.extend_from_slice(&filter.feed(tail, !first));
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
            let mut out = filter.feed(multipart[0], first).into_owned();
            for part in &multipart[1..] {
                out.extend_from_slice(&filter.feed(part, !first));
            }
            let expected = if first {
                Vec::new()
            } else {
                multipart.concat()
            };
            assert_eq!(out, expected, "{first}");
        }
    }

    #[test]
    fn a_header_past_the_cap_is_forwarded_and_not_kept() {
        let mut stream = b"\x1b]1337;File=name=".to_vec();
        stream.resize(3 * MAX_HELD_HEADER_BYTES, b'A');
        stream.extend_from_slice(b";inline=1:AAAA\x07");
        assert_eq!(fed(true, &[&stream]), stream);
    }
}
