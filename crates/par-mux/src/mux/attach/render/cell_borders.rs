//! Cell borders on the host terminal (config `cell-borders`: `auto`,
//! `on`, `off`; default `auto`).
//!
//! Every pane emulator stores the borders its pane paints — the replay
//! seed and `%output` carry the pane's `cell-border` commands — and never
//! advertises the protocol: a pane's capability query is answered by the
//! daemon's pane terminal, on the pane's own PTY. Ratatui cells cannot
//! carry a border, so the frame keeps a [`BorderRef`] beside every cell
//! ([`super::frame::FrameBuffers`]) and [`encode_frame`] writes each
//! cell's pen transition after its SGR run and before its symbol: SGR 0
//! clears the pen, so the pen is invalid after every style run.
//!
//! The encoder owns the pen for exactly one flush. It starts from the
//! empty set and ends with a reset whenever a bordered cell went out, so
//! the pen is empty at every other point — no other host writer (the
//! chrome rows, a raw escape, `repaint_all`, the terminal reset, whose
//! own SGR 0 clears the pen anyway) ever runs with a pen set, and later
//! host output never picks one up.

use super::hyperlinks::{push_link, CellLink};
use super::underline::Underline;
use par_term_emu_core::cell_borders::{
    encode_pen_reset, encode_pen_transition, encode_set, exact_wide_pen, pen_transition_is_lossy,
    BorderOutside, BorderSet, CellBorderFeatures,
};
use ratatui::buffer::Cell as RtCell;
use ratatui::buffer::CellDiffOption;
use ratatui::style::{Color as RtColor, Modifier as RtModifier};
use std::fmt::Write as _;
use unicode_width::UnicodeWidthChar;

/// One frame cell's border as painted: the pane whose grid the cell came
/// from and the border id in that pane's store (0: none). Ids are per
/// store, so the pane rides along.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct BorderRef {
    pub pane: u32,
    pub id: u32,
}

/// One emitted cell's border, resolved against its pane's store: the pen
/// its symbol prints under and, for a wide pair no pen prints exactly,
/// the two 1x1 rectangles that restore each half after the print.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CellBorder {
    pub pen: BorderSet,
    pub repaint: Option<(BorderSet, BorderSet)>,
}

impl CellBorder {
    /// The border of a narrow cell, or of a wide pair a pen prints
    /// exactly; `None` when the set is empty.
    pub(super) fn printed(set: BorderSet) -> Option<Self> {
        (!set.is_empty()).then_some(Self {
            pen: set,
            repaint: None,
        })
    }

    /// The border of a wide glyph whose base and spacer carry `base` and
    /// `spacer`: the one pen that prints both, or the empty pen plus a
    /// rectangle per half when no pen does. The exactness check is the
    /// core's own (`cell_borders::exact_wide_pen`), not a hand-derived
    /// copy of its print masking (QA-001).
    pub(super) fn wide(base: BorderSet, spacer: BorderSet) -> Option<Self> {
        Some(match exact_wide_pen(base, spacer) {
            Some(pen) => Self { pen, repaint: None },
            None => Self {
                pen: BorderSet::EMPTY,
                repaint: Some((base, spacer)),
            },
        })
    }
}

/// The session's cell border state: the config's spelling and the host's
/// capability answer, which together decide whether frames emit pen
/// commands and what the daemon is told the host can draw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HostBorders {
    /// The config spelling in force (`auto`, `on`, `off`).
    pub(super) setting: String,
    /// The feature list of the host's `cell-border;ok` reply, when it
    /// answered support.
    features: Option<CellBorderFeatures>,
    /// A reload (which has no connection to report through) moved the
    /// decision; the pump sends the report.
    report_due: bool,
}

impl Default for HostBorders {
    fn default() -> Self {
        Self {
            setting: "auto".to_string(),
            features: None,
            report_due: false,
        }
    }
}

impl HostBorders {
    /// The config's `cell-borders` (launch and reload). Returns whether
    /// the emission decision changed, so the caller repaints and
    /// re-reports.
    pub(super) fn configure(&mut self, setting: &str) -> bool {
        let before = (self.emits(), self.reported_features());
        self.setting = setting.to_string();
        let changed = (self.emits(), self.reported_features()) != before;
        self.report_due |= changed;
        changed
    }

    /// The host's capability answer (the launch probe, or a late reply):
    /// `Some(features)` for support, `None` to withdraw it. Returns
    /// whether the emission decision changed.
    pub(super) fn observe(&mut self, features: Option<CellBorderFeatures>) -> bool {
        let before = (self.emits(), self.reported_features());
        self.features = features;
        (self.emits(), self.reported_features()) != before
    }

    /// Whether a reload moved the decision since the last report.
    pub(super) fn take_report_due(&mut self) -> bool {
        std::mem::take(&mut self.report_due)
    }

    /// Whether the host answered support and the setting permits drawing.
    pub(super) fn emits(&self) -> bool {
        self.reported_features().is_some()
    }

    /// What the daemon is told this client's host draws: the probed list
    /// unless the setting is `off`.
    pub(super) fn reported_features(&self) -> Option<CellBorderFeatures> {
        self.features.filter(|_| self.setting != "off")
    }
}

/// The control line reporting (or withdrawing) this client's host
/// capability: `set-client-cell-borders -f <features>` or `-c`.
pub(in crate::mux::attach) fn report_command(
    pane: &str,
    features: Option<CellBorderFeatures>,
) -> String {
    match features {
        Some(features) => format!("set-client-cell-borders -t {pane} -f {features}"),
        None => "set-client-cell-borders -c".to_string(),
    }
}

impl super::WindowSession {
    /// The config's `cell-borders` (launch and reload): the renderer's
    /// emission follows the decision; the daemon's record of this host
    /// follows it on the pump's next tick.
    pub(super) fn set_cell_borders(&mut self, setting: &str) {
        if self.borders.configure(setting) {
            self.renderer.set_cell_borders(self.borders.emits());
        }
    }

    /// The host's capability answer arriving after the launch probe: the
    /// emission follows the decision and the daemon's record follows at
    /// once.
    pub(super) fn observe_host_borders(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        features: Option<CellBorderFeatures>,
    ) {
        if self.borders.observe(features) {
            self.renderer.set_cell_borders(self.borders.emits());
        }
        let pane = self.focused_pane();
        if !pane.is_empty() {
            self.report_host_borders(conn, &pane);
        }
    }

    /// Send the report the decision spells; the daemon answers with an
    /// empty block, which `send_forget` discards.
    pub(super) fn report_host_borders(
        &self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        pane: &str,
    ) {
        if conn.has_command_feature("set-client-cell-borders", "features") {
            let _ = conn.send_forget(&report_command(pane, self.borders.reported_features()));
        }
    }

    /// The report a reload parked, if any (pump step 5b).
    pub(super) fn flush_border_report(&mut self, conn: &mut crate::mux::attach::conn::AttachConn) {
        if self.borders.take_report_due() {
            let pane = self.focused_pane();
            if !pane.is_empty() {
                self.report_host_borders(conn, &pane);
            }
        }
    }
}

/// [`encode_underlined_frame`] with no underlines.
#[cfg(test)]
pub(super) fn encode_frame(
    diff: &[(u16, u16, RtCell)],
    borders: &[(u32, CellBorder)],
    links: &[(u32, CellLink)],
) -> String {
    encode_underlined_frame(diff, borders, links, &[])
}

/// Encode one frame diff for the terminal. The diff arrives row-major, so
/// a cell adjacent to the last written one rides the cursor's
/// auto-advance — a CUP goes out only on a jump, and a wide glyph's
/// two-column advance never lets a following cell misplace. SGR rides
/// runs: reset+delta only when the style changes from the previously
/// emitted cell. The per-cell CUP+SGR spelling made a full htop dialog
/// redraw span ~35 bytes/cell (120 KB — more than the TTY pipe delivers
/// in one piece, so the terminal painted the stages and flashed).
///
/// `borders` lists the diff's bordered cells by index, in order. A
/// bordered cell gets its pen transition right before its symbol, a
/// style run in between having cleared the pen; an unbordered cell after
/// a bordered one gets a pen-clear; the frame ends with a pen reset when
/// the last pen was set. Without `borders` the output is the plain
/// frame's, byte for byte.
///
/// `underlines` lists the cells whose underline is not a plain one, by index
/// and in order; it is part of the style run.
pub(super) fn encode_underlined_frame(
    diff: &[(u16, u16, RtCell)],
    borders: &[(u32, CellBorder)],
    links: &[(u32, CellLink)],
    underlines: &[(u32, Underline)],
) -> String {
    let mut out = String::with_capacity(diff.len() * 8);
    // The OSC 8 link open on the host, and the next unread entry of
    // `links`. OSC 8 state is independent of SGR, so a style run neither
    // closes nor reopens it.
    let mut open_link: Option<&CellLink> = None;
    let mut next_link = 0;
    // Where the terminal cursor sits after the last emitted cell, in
    // 0-based ratatui coordinates.
    let mut cursor: Option<(u16, u16)> = None;
    let mut last_style: Option<(RtColor, RtColor, RtModifier, Underline)> = None;
    let mut next_underline = 0;
    let mut pen = BorderSet::EMPTY;
    let mut next_border = 0;
    for (index, &(x, y, ref cell)) in diff.iter().enumerate() {
        // A wide glyph's trailing cell: it writes nothing (no glyph, no
        // style landing), so skipping it entirely also skips its CUP —
        // the cursor stays past the wide glyph either way.
        if cell.symbol().is_empty() {
            continue;
        }
        if cursor != Some((x, y)) {
            // ratatui coordinates are 0-based; terminals are 1-based.
            let _ = write!(out, "\x1b[{};{}H", y + 1, x + 1);
        }
        let underline = underlines
            .get(next_underline)
            .filter(|(at, _)| *at as usize == index)
            .map(|(_, underline)| *underline);
        if underline.is_some() {
            next_underline += 1;
        }
        let underline = underline.unwrap_or_default();
        let style = (cell.fg, cell.bg, cell.modifier, underline);
        if last_style != Some(style) {
            super::sink::write_styled(&mut out, cell);
            underline.write_sgr(&mut out);
            last_style = Some(style);
            pen = BorderSet::EMPTY;
        }
        let border = borders
            .get(next_border)
            .filter(|(at, _)| *at as usize == index)
            .map(|(_, border)| *border);
        // The pen this cell prints under: its own, or the empty set when
        // it has none (a clear, so the previous cell's pen never leaks).
        let target = border.map_or(BorderSet::EMPTY, |border| border.pen);
        if pen != target {
            // No DCS command clears an outside colour or a radius.
            // SGR 0 clears the whole pen and the style run starts with
            // it, so the current style is sent again and the transition
            // is made from the empty set, which is exact.
            if pen_transition_is_lossy(pen, target) {
                super::sink::write_styled(&mut out, cell);
                underline.write_sgr(&mut out);
                pen = BorderSet::EMPTY;
            }
            out.push_str(&encode_pen_transition(pen, target));
            pen = target;
        }
        let link = links
            .get(next_link)
            .filter(|(at, _)| *at as usize == index)
            .map(|(_, link)| link);
        if link.is_some() {
            next_link += 1;
        }
        if open_link != link {
            push_link(&mut out, link);
            open_link = link;
        }
        out.push_str(cell.symbol());
        cursor = Some((x + symbol_width(cell.symbol()), y));
        if let Some((base, spacer)) = border.and_then(|border| border.repaint) {
            // Addressed absolutely: the host wraps at ITS right edge, not
            // the pane's, so the core exporter's relative moves do not
            // carry over.
            let _ = write!(out, "\x1b[{};{}H", y + 1, x + 1);
            out.push_str(&encode_set(base));
            let _ = write!(out, "\x1b[{};{}H", y + 1, x + 2);
            out.push_str(&encode_set(spacer));
            cursor = Some((x + 1, y));
        }
        // Hosts can widen emoji-presentation clusters independently of
        // their scalar widths, and a forced width is one the host may not
        // share. Address the next printed cell explicitly.
        if cell.symbol().contains('\u{fe0f}')
            || matches!(cell.diff_option, CellDiffOption::ForcedWidth(_))
        {
            cursor = None;
        }
        if border.is_some() {
            next_border += 1;
        }
    }
    if open_link.is_some() {
        push_link(&mut out, None);
    }
    if !pen.is_empty() {
        out.push_str(&encode_pen_reset(pen));
        if pen.outside != BorderOutside::None || pen.radius != 0 {
            out.push_str("\x1b[0m");
        }
    }
    out
}

/// The columns `symbol` advances the cursor after writing it. A wide
/// glyph moves two, so the bookkeeping lands past the next cell's own
/// position and that cell re-addresses explicitly.
pub(super) fn symbol_width(symbol: &str) -> u16 {
    symbol
        .chars()
        .map(|c| c.width().unwrap_or(0).min(2) as u16)
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use par_term_emu_core::cell_borders::{wide_pen, BorderJoints, BorderSegments, BorderStroke};
    use ratatui::style::Color as RtColor;

    fn cell(symbol: &str, fg: RtColor) -> RtCell {
        let mut c = RtCell::new(" ");
        c.set_symbol(symbol);
        c.fg = fg;
        c
    }

    /// A top-and-left outline of the default foreground, width 16.
    fn outline() -> BorderSet {
        let mut set = BorderSet::EMPTY;
        set.set_stroke(
            BorderSegments::TOP | BorderSegments::LEFT,
            BorderStroke {
                width: 16,
                ..BorderStroke::EMPTY
            },
        );
        set
    }

    /// A set with every segment in `mask` at the default foreground,
    /// width 16.
    fn strokes(mask: BorderSegments) -> BorderSet {
        let mut set = BorderSet::EMPTY;
        set.set_stroke(
            mask,
            BorderStroke {
                width: 16,
                ..BorderStroke::EMPTY
            },
        );
        set
    }

    /// A set with an outside colour, which no DCS command clears.
    fn rounded() -> BorderSet {
        let mut set = BorderSet::EMPTY;
        set.joints = BorderJoints::CORNER_TOP_LEFT;
        set.outside = BorderOutside::Rgb(0x0010_2030);
        set
    }

    /// The pen transition from `EMPTY` to `outline()`.
    fn outline_pen() -> String {
        encode_pen_transition(BorderSet::EMPTY, outline())
    }

    /// Feed `bytes` to a border-aware core terminal and return its
    /// current pen plus each cell's border set, row-major.
    fn replay(bytes: &str) -> (BorderSet, Vec<BorderSet>) {
        let mut term = par_term_emu_core::terminal::Terminal::new(8, 4);
        term.set_cell_borders(true);
        term.process(bytes.as_bytes());
        let store = term.border_store();
        let sets = (0..4)
            .flat_map(|row| (0..8).map(move |col| (col, row)))
            .map(|(col, row)| store.get(term.active_grid().get(col, row).unwrap().border_id()))
            .collect();
        (term.border_pen(), sets)
    }

    fn at(col: usize, row: usize) -> usize {
        row * 8 + col
    }

    /// The pen DCS follows the bordered cell's SGR run and precedes its
    /// symbol; a run of bordered cells under one pen sends one
    /// transition; an unbordered cell after a bordered one gets a
    /// pen-clear; the frame ends with the pen reset, and the replayed
    /// terminal holds the borders and an empty pen.
    #[test]
    fn pen_precedes_the_bordered_symbol_after_its_sgr_and_the_frame_clears_it() {
        let diff = vec![
            (0, 0, cell("a", RtColor::Reset)),
            (1, 0, cell("b", RtColor::Reset)),
            (2, 0, cell("c", RtColor::Reset)),
        ];
        let borders = vec![
            (0, CellBorder::printed(outline()).unwrap()),
            (1, CellBorder::printed(outline()).unwrap()),
        ];
        let out = encode_frame(&diff, &borders, &[]);
        assert_eq!(
            out,
            format!(
                concat!(
                    "\x1b[1;1H\x1b[0m", // CUP + SGR run (the pen is clear)
                    "{pen}",            // the pen, after the SGR
                    "ab",               // both bordered cells under it
                    "{clear}",          // the unbordered cell's pen-clear, ahead of it
                    "c"
                ),
                pen = outline_pen(),
                clear = encode_pen_transition(outline(), BorderSet::EMPTY),
            )
        );
        let (pen, sets) = replay(&out);
        assert_eq!(pen, BorderSet::EMPTY, "the pen is empty after the frame");
        assert_eq!(sets[at(0, 0)], outline());
        assert_eq!(sets[at(1, 0)], outline());
        assert_eq!(sets[at(2, 0)], BorderSet::EMPTY);

        // A style run between two bordered cells clears the pen, so the
        // second cell gets its pen again after the run.
        let diff = vec![
            (0, 0, cell("a", RtColor::Reset)),
            (1, 0, cell("b", RtColor::Indexed(2))),
        ];
        let borders = vec![
            (0, CellBorder::printed(outline()).unwrap()),
            (1, CellBorder::printed(outline()).unwrap()),
        ];
        let out = encode_frame(&diff, &borders, &[]);
        assert_eq!(
            out,
            format!(
                "\x1b[1;1H\x1b[0m{pen}a\x1b[0m\x1b[38;5;2m{pen}b{clear}",
                pen = outline_pen(),
                clear = encode_pen_transition(outline(), BorderSet::EMPTY)
            )
        );
        let (pen, sets) = replay(&out);
        assert_eq!(sets[at(1, 0)], outline());
        assert_eq!(pen, BorderSet::EMPTY);
    }

    /// Without borders the output is the plain frame's, byte for byte:
    /// nothing is emitted for a host that lacks the protocol.
    #[test]
    fn without_borders_the_frame_is_the_plain_frame() {
        let diff = vec![
            (5, 3, cell("a", RtColor::Reset)),
            (6, 3, cell("b", RtColor::Reset)),
            (9, 3, cell("d", RtColor::Reset)),
            (0, 4, cell("e", RtColor::Indexed(2))),
        ];
        assert_eq!(
            encode_frame(&diff, &[], &[]),
            "\x1b[4;6H\x1b[0mab\x1b[4;10Hd\x1b[5;1H\x1b[0m\x1b[38;5;2me"
        );
        assert!(!encode_frame(&diff, &[], &[]).contains("cell-border"));
    }

    #[test]
    fn frame_repositions_the_next_cell_after_vs16() {
        let diff = [
            (0, 0, cell("☺\u{fe0f}", RtColor::Reset)),
            (1, 0, cell("a", RtColor::Reset)),
            (2, 0, cell("b", RtColor::Reset)),
        ];
        let out = encode_frame(&diff, &[], &[]);

        // The frame has a one-column symbol, but a grapheme-width host
        // advances two columns before it receives the following cells.
        for codepoint_widths in [false, true] {
            let mut host = par_term_emu_core::terminal::Terminal::new(8, 4);
            host.set_codepoint_widths(codepoint_widths);
            host.process(out.as_bytes());
            let grid = host.active_grid();
            assert_eq!(grid.get(1, 0).unwrap().c(), 'a', "{out:?}");
            assert_eq!(grid.get(2, 0).unwrap().c(), 'b', "{out:?}");
            assert_eq!(grid.get(3, 0).unwrap().c(), ' ', "{out:?}");
            if codepoint_widths {
                assert_eq!(grid.get(0, 0).unwrap().get_grapheme(), "☺\u{fe0f}");
            }
        }
    }

    /// A lossy transition (the pen holds an outside colour the next set
    /// lacks) re-sends the style run and transitions from the empty set;
    /// the final reset carries the outside-bearing set's square command.
    #[test]
    fn lossy_transitions_resend_the_style_and_reset_from_empty() {
        let diff = vec![
            (0, 0, cell("a", RtColor::Reset)),
            (1, 0, cell("b", RtColor::Reset)),
        ];
        let borders = vec![
            (0, CellBorder::printed(rounded()).unwrap()),
            (1, CellBorder::printed(outline()).unwrap()),
        ];
        assert!(pen_transition_is_lossy(rounded(), outline()));
        let out = encode_frame(&diff, &borders, &[]);
        let expected = format!(
            concat!(
                "\x1b[1;1H\x1b[0m",
                "{rounded}", // EMPTY -> rounded
                "a",
                "\x1b[0m",   // the style run again: the pen is clear
                "{outline}", // EMPTY -> outline
                "b",
                "{reset}" // the frame's reset
            ),
            rounded = encode_pen_transition(BorderSet::EMPTY, rounded()),
            outline = outline_pen(),
            reset = encode_pen_reset(outline()),
        );
        assert_eq!(out, expected);
        let (pen, sets) = replay(&out);
        assert_eq!(sets[at(0, 0)], rounded());
        assert_eq!(sets[at(1, 0)], outline());
        assert_eq!(pen, BorderSet::EMPTY);
        // The transition that would have been lossy never goes out.
        assert!(!out.contains(&encode_pen_transition(rounded(), outline())));
    }

    /// A wide glyph prints under the one pen that lands on both halves;
    /// its trailing cell writes nothing. A pair no pen prints exactly
    /// prints under the empty pen and is then painted cell by cell.
    #[test]
    fn wide_glyphs_print_their_pair_pen_or_repaint_each_half() {
        let mut spacer = RtCell::new(" ");
        spacer.set_symbol("");
        let mut base_set = outline();
        base_set.set_stroke(
            BorderSegments::RIGHT_TOP,
            BorderStroke {
                width: 16,
                ..BorderStroke::EMPTY
            },
        );
        // An asymmetric pair: the spacer alone carries a bottom edge.
        let mut spacer_set = BorderSet::EMPTY;
        spacer_set.set_stroke(
            BorderSegments::BOTTOM,
            BorderStroke {
                width: 16,
                ..BorderStroke::EMPTY
            },
        );
        let diff = vec![
            (0, 0, cell("漢", RtColor::Reset)),
            (1, 0, spacer.clone()),
            (2, 0, cell("x", RtColor::Reset)),
        ];
        // A printed pair shares its top edge: the pen rebuilds both
        // halves exactly.
        let top = strokes(BorderSegments::TOP);
        let pen = wide_pen(outline(), top);
        let printed = CellBorder::wide(outline(), top).unwrap();
        assert_eq!(printed.pen, pen);
        assert!(printed.repaint.is_none());
        let out = encode_frame(&diff, &[(0, printed)], &[]);
        assert_eq!(
            out,
            format!(
                concat!(
                    "\x1b[1;1H\x1b[0m",
                    "{pen}漢",
                    "{clear}x" // (2,0): the trailing cell was skipped; the cursor sits exactly here
                ),
                pen = encode_pen_transition(BorderSet::EMPTY, pen),
                clear = encode_pen_transition(pen, BorderSet::EMPTY)
            )
        );
        let (_, sets) = replay(&out);
        assert_eq!(sets[at(0, 0)], outline());
        assert_eq!(sets[at(1, 0)], top);

        // An exact pair with strokes on both halves: both derive from
        // one pen, and the pen rebuilds them. The halves come from the
        // core's own print masking, the function the exactness check
        // itself runs.
        let pen = strokes(BorderSegments::TOP | BorderSegments::LEFT | BorderSegments::RIGHT);
        let [_, base, right_half] = par_term_emu_core::cell_borders::wide_variants(pen);
        assert!(exact_wide_pen(base, right_half).is_some());
        let diff = vec![(0, 0, cell("漢", RtColor::Reset)), (1, 0, spacer.clone())];
        let out = encode_frame(
            &diff,
            &[(0, CellBorder::wide(base, right_half).unwrap())],
            &[],
        );
        let (_, sets) = replay(&out);
        assert_eq!(sets[at(0, 0)], base);
        assert_eq!(sets[at(1, 0)], right_half);

        // An inexact pair: no pen prints the base's right-edge stroke.
        let inexact = CellBorder::wide(base_set, spacer_set).unwrap();
        assert_eq!(inexact.pen, BorderSet::EMPTY);
        assert_eq!(inexact.repaint, Some((base_set, spacer_set)));
        let diff = vec![
            (0, 0, cell("漢", RtColor::Reset)),
            (1, 0, spacer),
            (2, 0, cell("x", RtColor::Reset)),
        ];
        let out = encode_frame(&diff, &[(0, inexact)], &[]);
        let (pen, sets) = replay(&out);
        assert_eq!(sets[at(0, 0)], base_set);
        assert_eq!(sets[at(1, 0)], spacer_set);
        assert_eq!(pen, BorderSet::EMPTY);
        assert_eq!(
            sets[at(2, 0)],
            BorderSet::EMPTY,
            "the x after the repaint is unbordered"
        );
        // The glyph printed under the empty pen, each half was painted by
        // its own rectangle, and the cell after re-addresses past it.
        assert!(
            out.starts_with("\x1b[1;1H\x1b[0m漢\x1b[1;1H\x1bP1+bcell-border;set;"),
            "{}",
            out.escape_debug()
        );
        assert!(
            out.contains("\x1b[1;2H\x1bP1+bcell-border;set;"),
            "{}",
            out.escape_debug()
        );
        assert!(out.ends_with("\x1b[1;3Hx"), "{}", out.escape_debug());
    }

    /// The run-length encoding must replay to the byte-equivalent SCREEN
    /// as the old per-cell CUP+SGR spelling — a differential over
    /// deterministic pseudo-random buffer pairs (ASCII, wide CJK, box
    /// drawing, style runs, and diff gaps).
    #[test]
    fn run_length_encoding_replays_the_per_cell_screen() {
        use par_term_emu_core::terminal::Terminal;
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;

        let old_encode = |diff: &[(u16, u16, RtCell)]| -> String {
            let mut out = String::new();
            for (x, y, cell) in diff {
                out.push_str(&format!("\x1b[{};{}H", y + 1, x + 1));
                super::super::sink::write_styled(&mut out, cell);
                out.push_str(cell.symbol());
            }
            out
        };
        let mut state = 0xC0FFEEu64;
        let mut lcg = move || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            state >> 33
        };
        for case in 0..100u32 {
            let mut prev = Buffer::empty(Rect::new(0, 0, 80, 24));
            let mut next = Buffer::empty(Rect::new(0, 0, 80, 24));
            for buf in [&mut prev, &mut next] {
                for y in 0..24u16 {
                    for x in 0..80u16 {
                        let r = lcg();
                        let cell = buf.cell_mut((x, y)).unwrap();
                        let pick = r % 12;
                        cell.set_symbol(match pick {
                            0 => "漢",
                            1 => "❯",
                            2 => "│",
                            3 => "x",
                            4..=6 => "a",
                            _ => " ",
                        });
                        if r % 3 == 0 {
                            cell.fg = RtColor::Indexed(((r >> 8) % 8) as u8);
                        }
                        if r % 5 == 0 {
                            cell.bg = RtColor::Indexed(((r >> 12) % 8) as u8);
                        }
                    }
                }
            }
            let diff: Vec<(u16, u16, RtCell)> = prev
                .diff(&next)
                .into_iter()
                .map(|(x, y, c)| (x, y, c.clone()))
                .collect();
            let screen = |bytes: &str| {
                let mut t = Terminal::new(80, 24);
                t.process(bytes.as_bytes());
                t.content()
            };
            let old = screen(&old_encode(&diff));
            let new = screen(&encode_frame(&diff, &[], &[]));
            assert_eq!(old, new, "case {case} diverged; first differing row above");
        }
    }

    /// QA-001 parity: the core exporter and this client paint one shared
    /// fixture byte for byte. The fixture is a wide pair a rectangle made
    /// inexact by painting the base's right edge — a pair both sides
    /// repaint cell by cell, the core exporter through
    /// `export_styled_buffer_with_borders`, this client through
    /// `encode_frame`, both from the shared `cell_borders::encode_set`.
    #[test]
    fn core_exporter_and_attach_encoder_paint_the_shared_fixture_identically() {
        let base_cell = cell("漢", RtColor::Reset);
        let mut spacer_cell = RtCell::new(" ");
        spacer_cell.set_symbol("");

        // The shared fixture: a top-edge pen, a wide print, then a
        // rectangle painting the base's right edge alone. Read both
        // halves' sets back from the same terminal's store, so both
        // sides encode literally one pair.
        let mut term = par_term_emu_core::terminal::Terminal::new(8, 4);
        term.set_cell_borders(true);
        term.process(
            concat!(
                "\x1bP1+bcell-border;pen;3;16;p2;1;1\x1b\\", // a TOP pen
                "漢",                                        // the wide print
                "\x1b[1;1H",                                 // cursor onto the base
                "\x1bP1+bcell-border;set;4;16;p2;1;1;1;1\x1b\\", // RIGHT_TOP on the base
            )
            .as_bytes(),
        );
        let base = term
            .border_store()
            .get(term.active_grid().get(0, 0).unwrap().border_id());
        let spacer = term
            .border_store()
            .get(term.active_grid().get(1, 0).unwrap().border_id());
        assert!(
            par_term_emu_core::cell_borders::exact_wide_pen(base, spacer).is_none(),
            "fixture must be inexact, or nothing is compared"
        );

        // The core exporter's rectangles for the pair.
        let export = term
            .active_grid()
            .export_styled_buffer_with_borders(term.border_store());
        let core_base = par_term_emu_core::cell_borders::encode_set(base);
        let core_spacer = par_term_emu_core::cell_borders::encode_set(spacer);
        assert!(
            export.contains(&core_base) && export.contains(&core_spacer),
            "the core export carries the fixture rectangles: {}",
            export.escape_debug()
        );

        // The attach frame's rectangles for the same pair: identical
        // command bytes, at absolute addresses.
        let diff = vec![(0u16, 0u16, base_cell), (1u16, 0u16, spacer_cell)];
        let out = encode_frame(&diff, &[(0, CellBorder::wide(base, spacer).unwrap())], &[]);
        assert!(
            out.contains(&format!("\x1b[1;1H{core_base}"))
                && out.contains(&format!("\x1b[1;2H{core_spacer}")),
            "the attach frame carries the same rectangles: {}",
            out.escape_debug()
        );
    }

    /// The session state's two decisions across the three spellings and
    /// the probe's answers, and the control line each report spells.
    #[test]
    fn host_borders_gate_emission_and_the_report_on_the_setting_and_the_probe() {
        let features = "pen,rect,half".parse::<CellBorderFeatures>().unwrap();
        let mut borders = HostBorders::default();
        assert_eq!(borders.setting, "auto");
        assert!(!borders.emits() && borders.reported_features().is_none());
        assert!(
            borders.observe(Some(features)),
            "the probe's answer changes the decision"
        );
        assert!(borders.emits());
        assert_eq!(borders.reported_features(), Some(features));
        assert!(
            !borders.observe(Some(features)),
            "the same answer again changes nothing"
        );
        assert_eq!(
            report_command("%42", borders.reported_features()),
            "set-client-cell-borders -t %42 -f pen,rect,half"
        );

        assert!(borders.configure("off"));
        assert!(!borders.emits() && borders.reported_features().is_none());
        assert_eq!(report_command("%42", None), "set-client-cell-borders -c");

        assert!(borders.configure("on"));
        assert!(borders.emits());
        assert_eq!(borders.reported_features(), Some(features));
        assert!(
            borders.observe(None),
            "under on a withdrawn answer still changes the report"
        );
        assert!(!borders.emits(), "on still requires a host reply");
        assert_eq!(borders.reported_features(), None);
        assert!(!borders.configure("auto"));
        assert!(!borders.emits());
    }
}
