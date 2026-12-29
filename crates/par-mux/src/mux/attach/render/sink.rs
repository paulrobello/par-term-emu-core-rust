//! The stdout flush sink: run-length frame encoding and the host cursor's DECSCUSR placement.

use super::cell_borders::{encode_underlined_frame, CellBorder};
use super::hyperlinks::CellLink;
use super::underline::Underline;
use super::FlushSink;
use par_term_emu_core::cursor::CursorStyle;
use ratatui::buffer::Cell as RtCell;
use ratatui::style::{Color as RtColor, Modifier as RtModifier};
use std::fmt::Write as _;
use std::io::Write as _;

/// The stdout sink: [`encode_frame`] keeps a frame's byte volume near the
/// cell count instead of several times it. Frame cadence (16 ms) does the
/// rest.
pub(super) struct StdoutSink;

impl FlushSink for StdoutSink {
    fn flush(
        &mut self,
        diff: &[(u16, u16, RtCell)],
        borders: &[(u32, CellBorder)],
        links: &[(u32, CellLink)],
    ) {
        self.flush_frame(diff, borders, links, &[]);
    }

    fn flush_frame(
        &mut self,
        diff: &[(u16, u16, RtCell)],
        borders: &[(u32, CellBorder)],
        links: &[(u32, CellLink)],
        underlines: &[(u32, Underline)],
    ) {
        let out = encode_underlined_frame(diff, borders, links, underlines);
        super::trace_input(format_args!(
            "frame flush {} cells {} bytes",
            diff.len(),
            out.len()
        ));
        let mut stdout = std::io::stdout().lock();
        let _ = stdout.write_all(out.as_bytes());
        let _ = stdout.flush();
    }

    fn write_raw(&mut self, bytes: &[u8]) {
        let mut stdout = std::io::stdout().lock();
        let _ = stdout.write_all(bytes);
        let _ = stdout.flush();
    }

    fn repaint_all(&mut self) {
        super::trace_input(format_args!("repaint_all (clear screen)"));
        let mut stdout = std::io::stdout().lock();
        // Reset whatever a pane app's passthrough bytes (or a previous
        // session) left borrowed on the host — a DECSTBM sized for a
        // pre-restart screen displaces every later scroll — then clear,
        // home, hide the cursor: the renderer owns the screen.
        let _ = stdout.write_all(crate::mux::attach::HOST_TERMINAL_RESET);
        let _ = stdout.write_all(b"\x1b[2J\x1b[H\x1b[?25l");
        let _ = stdout.flush();
    }

    fn anchor_hidden_cursor(&mut self, x: u16, y: u16) {
        super::trace_cursor(format_args!("anchor_hidden_cursor ({x}, {y})"));
        let mut stdout = std::io::stdout().lock();
        let _ = write!(stdout, "\x1b[{};{}H", y + 1, x + 1);
        let _ = stdout.flush();
    }

    fn place_cursor(&mut self, cursor: Option<(u16, u16, CursorStyle)>) {
        super::trace_cursor(format_args!("place_cursor {cursor:?}"));
        let mut out = String::with_capacity(24);
        match cursor {
            Some((x, y, style)) => {
                // 0-based window cell -> 1-based CUP, then the DECSCUSR
                // shape, then show.
                let _ = write!(out, "\x1b[{};{}H", y + 1, x + 1);
                push_cursor_shape(&mut out, style);
                out.push_str("\x1b[?25h");
            }
            None => out.push_str("\x1b[?25l"),
        }
        let mut stdout = std::io::stdout().lock();
        let _ = stdout.write_all(out.as_bytes());
        let _ = stdout.flush();
    }
}

/// The DECSCUSR spelling for one core cursor shape (`CSI Ps SP q`, xterm
/// ctlseqs "Set cursor style"), mapped from the pane's tracked DECSCUSR
/// state. Blink variants keep blinking: the blink rate is the host's.
pub(super) fn push_cursor_shape(out: &mut String, style: CursorStyle) {
    let ps = match style {
        CursorStyle::BlinkingBlock => 0,
        CursorStyle::SteadyBlock => 2,
        CursorStyle::BlinkingUnderline => 3,
        CursorStyle::SteadyUnderline => 4,
        CursorStyle::BlinkingBar => 5,
        CursorStyle::SteadyBar => 6,
    };
    let _ = write!(out, "\x1b[{ps} q");
}

/// One cell's SGR run: reset, then emit only what differs from default.
pub(super) fn write_styled(out: &mut String, cell: &RtCell) {
    out.push_str("\x1b[0m");
    if cell.fg != RtColor::Reset {
        write_color(out, cell.fg, true);
    }
    if cell.bg != RtColor::Reset {
        write_color(out, cell.bg, false);
    }
    if cell.modifier.contains(RtModifier::BOLD) {
        out.push_str("\x1b[1m");
    }
    if cell.modifier.contains(RtModifier::DIM) {
        out.push_str("\x1b[2m");
    }
    if cell.modifier.contains(RtModifier::ITALIC) {
        out.push_str("\x1b[3m");
    }
    if cell.modifier.contains(RtModifier::UNDERLINED) {
        out.push_str("\x1b[4m");
    }
    if cell.modifier.contains(RtModifier::REVERSED) {
        out.push_str("\x1b[7m");
    }
    if cell.modifier.contains(RtModifier::SLOW_BLINK) {
        out.push_str("\x1b[5m");
    }
    if cell.modifier.contains(RtModifier::HIDDEN) {
        out.push_str("\x1b[8m");
    }
    if cell.modifier.contains(RtModifier::CROSSED_OUT) {
        out.push_str("\x1b[9m");
    }
}

pub(super) fn write_color(out: &mut String, color: RtColor, fg: bool) {
    let base = if fg { 38 } else { 48 };
    match color {
        RtColor::Reset => {}
        // The named variants only arise if a future mapping introduces
        // them; emit their closest indexed spelling so the match stays
        // exhaustive and the output stays 256-color-correct.
        RtColor::Black => {
            let _ = write!(out, "\x1b[{base};5;0m");
        }
        RtColor::Red => {
            let _ = write!(out, "\x1b[{base};5;1m");
        }
        RtColor::Green => {
            let _ = write!(out, "\x1b[{base};5;2m");
        }
        RtColor::Yellow => {
            let _ = write!(out, "\x1b[{base};5;3m");
        }
        RtColor::Blue => {
            let _ = write!(out, "\x1b[{base};5;4m");
        }
        RtColor::Magenta => {
            let _ = write!(out, "\x1b[{base};5;5m");
        }
        RtColor::Cyan => {
            let _ = write!(out, "\x1b[{base};5;6m");
        }
        RtColor::Gray => {
            let _ = write!(out, "\x1b[{base};5;7m");
        }
        RtColor::DarkGray => {
            let _ = write!(out, "\x1b[{base};5;8m");
        }
        RtColor::LightRed => {
            let _ = write!(out, "\x1b[{base};5;9m");
        }
        RtColor::LightGreen => {
            let _ = write!(out, "\x1b[{base};5;10m");
        }
        RtColor::LightYellow => {
            let _ = write!(out, "\x1b[{base};5;11m");
        }
        RtColor::LightBlue => {
            let _ = write!(out, "\x1b[{base};5;12m");
        }
        RtColor::LightMagenta => {
            let _ = write!(out, "\x1b[{base};5;13m");
        }
        RtColor::LightCyan => {
            let _ = write!(out, "\x1b[{base};5;14m");
        }
        RtColor::White => {
            let _ = write!(out, "\x1b[{base};5;15m");
        }
        RtColor::Indexed(i) => {
            let _ = write!(out, "\x1b[{base};5;{i}m");
        }
        RtColor::Rgb(r, g, b) => {
            let _ = write!(out, "\x1b[{base};2;{r};{g};{b}m");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::cell_borders::encode_frame;
    use super::*;

    fn cell(symbol: &str, fg: RtColor) -> RtCell {
        let mut c = RtCell::new(" ");
        c.set_symbol(symbol);
        c.fg = fg;
        c
    }

    /// Adjacent cells share one CUP and one SGR; a jump or a style change
    /// emits exactly its own escape, nothing per cell beyond the glyph.
    #[test]
    fn frame_encoding_rides_runs_and_jumps() {
        let diff = vec![
            (5, 3, cell("a", RtColor::Reset)),
            (6, 3, cell("b", RtColor::Reset)),
            (7, 3, cell("c", RtColor::Reset)),
            (9, 3, cell("d", RtColor::Reset)), // jump within the row
            (0, 4, cell("e", RtColor::Indexed(2))), // row change + style
            (1, 4, cell("f", RtColor::Indexed(2))),
        ];
        let out = encode_frame(&diff, &[], &[]);
        assert_eq!(
            out,
            concat!(
                "\x1b[4;6H",  // CUP to (5,3) 0-based -> 1-based
                "\x1b[0m",    // Reset style: the reset alone
                "abc",        // the run: no per-cell CUP or SGR
                "\x1b[4;10H", // the jump to (9,3)
                "d",
                "\x1b[5;1H",           // row change -> CUP
                "\x1b[0m\x1b[38;5;2m", // style change: reset + fg
                "ef"                   // the run
            )
        );
    }

    /// r3-attach-01: a concealed, struck or blinking cell keeps its style,
    /// and the plain cell after it sheds it.
    #[test]
    fn hidden_strikethrough_and_blink_reach_the_host() {
        for (modifier, sgr) in [
            (RtModifier::HIDDEN, "\x1b[8m"),
            (RtModifier::CROSSED_OUT, "\x1b[9m"),
            (RtModifier::SLOW_BLINK, "\x1b[5m"),
        ] {
            let mut styled = cell("s", RtColor::Reset);
            styled.modifier = modifier;
            let diff = vec![(0, 0, styled), (1, 0, cell("p", RtColor::Reset))];
            let out = encode_frame(&diff, &[], &[]);
            assert_eq!(out, format!("\x1b[1;1H\x1b[0m{sgr}s\x1b[0mp"));
        }
    }

    /// A wide glyph advances the cursor two columns, so the next cell
    /// always re-addresses explicitly; its trailing cell (empty symbol)
    /// writes nothing and leaves the address bookkeeping aligned.
    #[test]
    fn wide_glyphs_readdress_the_next_cell() {
        let mut trailing = RtCell::new(" ");
        trailing.set_symbol("");
        let diff = vec![
            (2, 7, cell("x", RtColor::Reset)),
            (3, 7, cell("漢", RtColor::Reset)),
            (4, 7, trailing),
            (5, 7, cell("y", RtColor::Reset)),
        ];
        let out = encode_frame(&diff, &[], &[]);
        assert_eq!(
            out,
            concat!(
                "\x1b[8;3H\x1b[0m", // CUP + style, then…
                "x漢",              // the wide glyph rides the run
                "y"                 // (5,7): the trailing cell was skipped,
                                    // and after 漢 the cursor sits exactly
                                    // here — no CUP needed
            )
        );
    }
}
