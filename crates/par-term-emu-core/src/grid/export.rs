//! Export and string conversion methods for the terminal grid

use crate::cell::{Cell, UnderlineStyle};
use crate::cell_borders::{
    encode_pen_reset, encode_pen_transition, encode_set, exact_wide_pen, pen_transition_is_lossy,
    BorderSet, BorderStore,
};
use crate::color::{Color, NamedColor};
use crate::grapheme;
use crate::grid::Grid;
use std::collections::HashMap;
use std::num::NonZeroU32;

/// The longest URI a replay re-emits as an OSC 8 link. A longer one (or one
/// holding a control character, which could end the OSC early) exports as
/// plain text.
const MAX_LINK_URI_BYTES: usize = 4096;

/// Append the ANSI SGR escape sequence for `fg`/`bg`/`flags` to `result`.
///
/// Emits `\x1b[0` followed by the foreground, background, and attribute codes,
/// terminating with `m`. Used by the styled export paths so the SGR-building
/// logic lives in exactly one place.
///
/// The crate-wide DEFAULT colors — fg `Named(White)`, bg `Named(Black)`, the
/// `Cell::default()` values — are OMITTED: a replaying host paints them with
/// its own default colors, which is what the pane's own host did for every
/// cell the pane never explicitly styled. Emitting them instead (`37`/`40`,
/// palette entries) replays through the HOST's palette and paints visible
/// bands around default-colored text whose true appearance was the host
/// default (the manual-pass grey-prompt-band bug). The cost is a documented
/// conflation: an EXPLICIT `ESC[37m`/`ESC[40m` also exports as default.
fn push_sgr_style(result: &mut String, fg: &Color, bg: &Color, flags: &crate::cell::CellFlags) {
    result.push_str("\x1b[0");
    push_sgr_color(result, fg, NamedColor::White, SgrLayer::Foreground);
    push_sgr_color(result, bg, NamedColor::Black, SgrLayer::Background);
    push_sgr_flags(result, flags);
    result.push('m');
}

/// The SGR run that makes a receiver's pen these attributes, starting from
/// any pen. SGR 0 alone for the defaults.
pub(crate) fn pen_sequence(
    fg: &Color,
    bg: &Color,
    underline_color: Option<Color>,
    flags: &crate::cell::CellFlags,
) -> String {
    let mut out = String::new();
    push_sgr_style(&mut out, fg, bg, flags);
    push_underline_color(&mut out, underline_color);
    out
}

/// Append the SGR 58 run for `color`; nothing for the default.
fn push_underline_color(out: &mut String, color: Option<Color>) {
    use std::fmt::Write as _;
    match color {
        Some(Color::Rgb(r, g, b)) => {
            let _ = write!(out, "\x1b[58;2;{r};{g};{b}m");
        }
        Some(Color::Indexed(i)) => {
            let _ = write!(out, "\x1b[58;5;{i}m");
        }
        Some(Color::Named(named)) => {
            let code = named_fg_code(named);
            let index = if code >= 90 { code - 82 } else { code - 30 };
            let _ = write!(out, "\x1b[58;5;{index}m");
        }
        None => {}
    }
}

/// Which SGR color slot a color is emitted into.
#[derive(Clone, Copy)]
enum SgrLayer {
    Foreground,
    Background,
}

impl SgrLayer {
    /// The extended-color introducer (`38` / `48`).
    fn extended(self) -> u8 {
        match self {
            SgrLayer::Foreground => 38,
            SgrLayer::Background => 48,
        }
    }

    /// Offset added to a named color's foreground code: background codes
    /// sit exactly 10 above (`30..=37` → `40..=47`, `90..=97` → `100..=107`).
    fn named_offset(self) -> u8 {
        match self {
            SgrLayer::Foreground => 0,
            SgrLayer::Background => 10,
        }
    }
}

/// Append one color's SGR parameters (with leading `;`), omitting `default`.
/// Writes into `result` directly (no per-cell temp `String` — this runs once
/// per styled cell on the export hot path).
fn push_sgr_color(result: &mut String, color: &Color, default: NamedColor, layer: SgrLayer) {
    use std::fmt::Write as _;
    match color {
        Color::Named(nc) if *nc == default => {}
        Color::Named(nc) => {
            let code = named_fg_code(*nc) + layer.named_offset();
            let _ = write!(result, ";{code}");
        }
        Color::Indexed(i) => {
            let _ = write!(result, ";{};5;{i}", layer.extended());
        }
        Color::Rgb(r, g, b) => {
            let _ = write!(result, ";{};2;{r};{g};{b}", layer.extended());
        }
    }
}

/// The SGR foreground code for a named color (`30..=37`, `90..=97`).
fn named_fg_code(nc: NamedColor) -> u8 {
    match nc {
        NamedColor::Black => 30,
        NamedColor::Red => 31,
        NamedColor::Green => 32,
        NamedColor::Yellow => 33,
        NamedColor::Blue => 34,
        NamedColor::Magenta => 35,
        NamedColor::Cyan => 36,
        NamedColor::White => 37,
        NamedColor::BrightBlack => 90,
        NamedColor::BrightRed => 91,
        NamedColor::BrightGreen => 92,
        NamedColor::BrightYellow => 93,
        NamedColor::BrightBlue => 94,
        NamedColor::BrightMagenta => 95,
        NamedColor::BrightCyan => 96,
        NamedColor::BrightWhite => 97,
    }
}

/// Append the attribute-flag SGR parameters (with leading `;`).
fn push_sgr_flags(result: &mut String, flags: &crate::cell::CellFlags) {
    if flags.bold() {
        result.push_str(";1");
    }
    if flags.dim() {
        result.push_str(";2");
    }
    if flags.italic() {
        result.push_str(";3");
    }
    // Styles beyond the plain underline need the colon form.
    match flags.underline_style {
        UnderlineStyle::Double => result.push_str(";4:2"),
        UnderlineStyle::Curly => result.push_str(";4:3"),
        UnderlineStyle::Dotted => result.push_str(";4:4"),
        UnderlineStyle::Dashed => result.push_str(";4:5"),
        _ if flags.underline() => result.push_str(";4"),
        _ => {}
    }
    if flags.blink() {
        result.push_str(";5");
    }
    if flags.reverse() {
        result.push_str(";7");
    }
    if flags.hidden() {
        result.push_str(";8");
    }
    if flags.strikethrough() {
        result.push_str(";9");
    }
    if flags.overline() {
        result.push_str(";53");
    }
}

/// The SGR attributes a styled export last emitted; starts (and resets) at
/// the default white-on-black, no flags.
///
/// `pen` is the border pen the export last sent. Every SGR run starts with
/// SGR 0, which clears the pen, so `pen` is [`BorderSet::EMPTY`] after every
/// [`SgrState::push_style`]; a border-aware export re-sends the next bordered
/// cell's pen from there.
#[derive(Clone, PartialEq, Eq)]
struct SgrState {
    fg: Color,
    bg: Color,
    flags: crate::cell::CellFlags,
    underline_color: Option<Color>,
    pen: BorderSet,
    /// The OSC 8 link the export left open. OSC 8 state is independent of
    /// SGR, so a style run neither closes nor reopens it.
    link: Option<NonZeroU32>,
    /// DECSCA as the export left it; only a replay export writes it.
    protected: bool,
}

impl SgrState {
    fn reset() -> Self {
        Self {
            fg: Color::Named(NamedColor::White),
            bg: Color::Named(NamedColor::Black),
            flags: crate::cell::CellFlags::default(),
            underline_color: None,
            pen: BorderSet::EMPTY,
            link: None,
            protected: false,
        }
    }

    /// Emit the SGR run for `fg`/`bg`/`flags`/`underline_color` and record it: the style is now
    /// current and the receiver's pen is clear.
    fn push_style(
        &mut self,
        result: &mut String,
        fg: &Color,
        bg: &Color,
        flags: &crate::cell::CellFlags,
        underline_color: Option<Color>,
    ) {
        // The run starts with SGR 0, so every attribute is sent again.
        push_sgr_style(result, fg, bg, flags);
        push_underline_color(result, underline_color);
        self.underline_color = underline_color;
        self.fg = *fg;
        self.bg = *bg;
        self.flags = *flags;
        self.pen = BorderSet::EMPTY;
    }
}

/// Whether printing the cell at `col` after its left neighbour would give it
/// another width than it has here: a one-column cluster that widens wherever a
/// spacer fits (an emoji with U+FE0F printed in the last column, then given
/// room by a resize), or a regional indicator after a lone one, which printing
/// would join into a flag.
fn changes_width_in_place(row_cells: &[Cell], col: usize, cols: usize) -> bool {
    let cell = &row_cells[col];
    if col + cell.width() >= cols {
        return false;
    }
    let lone = |cell: &Cell| {
        !cell.flags.wide_char()
            && grapheme::is_regional_indicator(cell.c)
            && cell.combining().is_empty()
    };
    if col > 0 && grapheme::is_regional_indicator(cell.c) && lone(&row_cells[col - 1]) {
        return true;
    }
    !cell.flags.wide_char()
        && !cell.combining().is_empty()
        && grapheme::is_wide_grapheme(&cell.get_grapheme())
}

/// Print `cell` so that it keeps its width: at the end of the terminal
/// row, where it cannot widen or join, then pulled back to column `col`.
/// The row must be blank from `col` on. The pen must be the cell's; the cursor
/// ends after the cell. Only column moves are sent, so it serves a history
/// line written with CR and LF as well as an addressed screen row.
fn push_at_row_end(
    result: &mut String,
    state: &mut SgrState,
    cell: &Cell,
    col: usize,
    cols: usize,
) {
    use std::fmt::Write as _;
    let at = cols - cell.width();
    let _ = write!(result, "\x1b[{}G", at + 1);
    push_cluster(result, cell);
    // Some receivers (xterm.js) give the blanks a deletion brings in the
    // current background, so it runs under the default pen.
    let (fg, bg, flags, underline_color) = (state.fg, state.bg, state.flags, state.underline_color);
    result.push_str("\x1b[0m");
    state.pen = BorderSet::EMPTY;
    let _ = write!(result, "\x1b[{}G\x1b[{}P", col + 1, at - col);
    state.push_style(result, &fg, &bg, &flags, underline_color);
    let _ = write!(result, "\x1b[{}G", col + cell.width() + 1);
}

fn push_cluster(result: &mut String, cell: &Cell) {
    result.push(cell.c);
    for &combining in cell.combining() {
        result.push(combining);
    }
}

/// Append `row_cells` up to column `last_sig` (exclusive), skipping wide-char
/// spacers and emitting an SGR run whenever a cell's style differs from
/// `state` — the cell loop every styled export shares (QA-214). Row framing
/// (cursor addressing, resets, newlines) stays with the caller. Returns
/// whether anything needing a trailing SGR 0 was emitted.
///
/// With a border table, a cell whose border set differs from the pen `state`
/// last sent gets the pen commands that make it current in front of its
/// character, so a replaying terminal prints it with its borders; without
/// one, borders are ignored. A row without borders exports byte-identically
/// either way.
///
/// `keep_widths` is for a replay that writes one terminal row; with it a
/// cluster keeps the width it has here ([`changes_width_in_place`]).
// The row framing, the pen state and the two optional tables are all needed.
#[allow(clippy::too_many_arguments)]
fn push_styled_cells_inner(
    result: &mut String,
    row_cells: &[Cell],
    last_sig: usize,
    state: &mut SgrState,
    borders: Option<&BorderStore>,
    links: Option<&HashMap<u32, String>>,
    cols: usize,
    keep_widths: bool,
) -> bool {
    let mut emitted_sgr = false;
    for (col, cell) in row_cells.iter().enumerate() {
        if cell.flags.wide_char_spacer() {
            continue;
        }
        if col >= last_sig {
            break;
        }
        let cell_fg = cell.fg();
        let cell_bg = cell.bg();
        // PM-032: the wide-character shape bits are cell metadata, not
        // styling — a wide cluster among default-styled cells must not
        // fire an SGR run (and its trailing reset).
        let cell_style_flags = {
            let mut flags = cell.flags;
            flags.set_wide_char(false);
            flags.set_wide_char_spacer(false);
            flags
        };
        let underline_color = cell.underline_color();
        if cell_fg != state.fg
            || cell_bg != state.bg
            || cell_style_flags != state.flags
            || underline_color != state.underline_color
        {
            state.push_style(
                result,
                &cell_fg,
                &cell_bg,
                &cell_style_flags,
                underline_color,
            );
            emitted_sgr = true;
        }
        if let Some(links) = links {
            push_link_transition(result, state, cell.flags.hyperlink_id, links);
            push_protection(result, state, cell.flags.guarded());
        }
        let kept = keep_widths && changes_width_in_place(row_cells, col, cols);
        if let Some(borders) = borders {
            let spacer = if cell.flags.wide_char() {
                spacer_set(borders, row_cells, col)
            } else {
                BorderSet::EMPTY
            };
            let base = borders.get(cell.border_id());
            // A wide pair no pen prints exactly (a rectangle painted one
            // half) prints under the empty pen and is then painted cell by
            // cell.
            let printed = if cell.flags.wide_char() {
                exact_wide_pen(base, spacer)
            } else {
                Some(base)
            };
            let repaint = match printed {
                Some(pen) => {
                    emitted_sgr |= push_cell_pen(result, state, pen);
                    None
                }
                None => {
                    push_cell_pen(result, state, BorderSet::EMPTY);
                    Some((base, spacer))
                }
            };
            if kept {
                push_at_row_end(result, state, cell, col, cols);
            } else {
                push_cluster(result, cell);
            }
            if let Some((base, spacer)) = repaint {
                push_wide_repaint(result, base, spacer, col + 2 == cols);
                emitted_sgr = true;
            }
        } else {
            if kept {
                push_at_row_end(result, state, cell, col, cols);
            } else {
                push_cluster(result, cell);
            }
        }
    }
    emitted_sgr
}

/// Bring the receiver's OSC 8 link to `want` ahead of a cell being written:
/// open it, switch to it, or close the open one. A link whose URI is unknown
/// to `links` or unsafe to emit leaves the cell plain. The `id` parameter
/// names the link, so one wrapped over several rows stays one link.
fn push_link_transition(
    result: &mut String,
    state: &mut SgrState,
    want: Option<NonZeroU32>,
    links: &HashMap<u32, String>,
) {
    let uri = want.and_then(|id| links.get(&id.get())).filter(|uri| {
        !uri.is_empty() && uri.len() <= MAX_LINK_URI_BYTES && !uri.chars().any(char::is_control)
    });
    let want = want.filter(|_| uri.is_some());
    if state.link == want {
        return;
    }
    match (want, uri) {
        (Some(id), Some(uri)) => {
            result.push_str(&format!("\x1b]8;id=l{id};{uri}\x1b\\"));
        }
        _ => result.push_str("\x1b]8;;\x1b\\"),
    }
    state.link = want;
}

/// Open link `id` on a receiver that has none open, under the checks of
/// [`push_link_transition`].
pub(crate) fn push_open_link(
    result: &mut String,
    id: Option<NonZeroU32>,
    links: &HashMap<u32, String>,
) {
    push_link_transition(result, &mut SgrState::reset(), id, links);
}

/// Bring the receiver's DECSCA mode to `want` ahead of a cell being written.
fn push_protection(result: &mut String, state: &mut SgrState, want: bool) {
    if state.protected != want {
        result.push_str(if want { "\x1b[1\"q" } else { "\x1b[0\"q" });
        state.protected = want;
    }
}

/// Close the OSC 8 link the export left open, if any.
fn end_link(result: &mut String, state: &mut SgrState) {
    if state.link.take().is_some() {
        result.push_str("\x1b]8;;\x1b\\");
    }
}

/// Bring the receiver's pen to `set` ahead of a cell being written, and
/// record it in `state`. Returns whether anything was emitted.
fn push_cell_pen(result: &mut String, state: &mut SgrState, set: BorderSet) -> bool {
    if set == state.pen {
        return false;
    }
    if pen_transition_is_lossy(state.pen, set) {
        // No DCS command clears an outside colour or a radius. SGR 0 clears
        // the whole pen and the style run starts with it, so the current
        // style is sent again and the transition is made from the empty set,
        // which is always exact.
        let (fg, bg, flags) = (state.fg, state.bg, state.flags);
        state.push_style(result, &fg, &bg, &flags, state.underline_color);
    }
    result.push_str(&encode_pen_transition(state.pen, set));
    state.pen = set;
    true
}

/// The border set of the spacer after the wide character at `col`, or the
/// empty set when there is none.
fn spacer_set(borders: &BorderStore, row_cells: &[Cell], col: usize) -> BorderSet {
    row_cells
        .get(col + 1)
        .filter(|next| next.flags.wide_char_spacer())
        .map_or(BorderSet::EMPTY, |next| borders.get(next.border_id()))
}

/// After a wide character printed under the empty pen, paint each of its
/// cells up to its stored border set with 1x1 rectangles. The print left the
/// cursor past the spacer, or on it at the right edge (the wrap pending), so
/// the moves are relative and a newline-framed export stays independent of
/// the row it is replayed on. The cursor ends where the print left it.
fn push_wide_repaint(result: &mut String, base: BorderSet, spacer: BorderSet, at_right_edge: bool) {
    if !base.is_empty() {
        result.push_str(if at_right_edge { "\x1b[D" } else { "\x1b[2D" });
        result.push_str(&encode_set(base));
        result.push_str("\x1b[C");
    } else if !at_right_edge {
        result.push_str("\x1b[D");
    }
    result.push_str(&encode_set(spacer));
    if !at_right_edge {
        result.push_str("\x1b[C");
    }
}

/// Clear the pen at the end of a row, a line or an export when the export
/// left it non-empty, so later output never picks it up. Returns whether the
/// caller must now emit its trailing SGR 0 (that SGR 0 also clears an outside
/// colour or a radius, which no DCS command can).
fn end_border_pen(result: &mut String, state: &mut SgrState) -> bool {
    if state.pen.is_empty() {
        return false;
    }
    result.push_str(&encode_pen_reset(state.pen));
    state.pen = BorderSet::EMPTY;
    true
}

impl Grid {
    /// Export the entire buffer (scrollback + visible) as plain text
    pub fn export_text_buffer(&self) -> String {
        let mut result = String::new();
        // Where the logical line being written starts: only its end is
        // trimmed, so a space ahead of a wrap stays.
        let mut line_start = 0;
        let trim_line = |result: &mut String, start: usize| {
            let kept = result[start..].trim_end().len();
            result.truncate(start + kept);
        };

        // Export scrollback
        for i in 0..self.scrollback_lines {
            if let Some(line) = self.scrollback_line_without_pad(i) {
                result.push_str(&crate::text_utils::cells_to_plain_text(line));

                if !self.is_scrollback_wrapped(i) {
                    trim_line(&mut result, line_start);
                    result.push('\n');
                    line_start = result.len();
                }
            }
        }

        // Export current screen
        for row in 0..self.rows {
            if let Some(row_cells) = self.row_without_pad(row) {
                result.push_str(&crate::text_utils::cells_to_plain_text(row_cells));

                if row < self.rows - 1 {
                    if !self.is_line_wrapped(row) {
                        trim_line(&mut result, line_start);
                        result.push('\n');
                        line_start = result.len();
                    }
                } else {
                    trim_line(&mut result, line_start);
                    if result.len() > line_start {
                        result.push('\n');
                    }
                }
            }
        }

        result
    }

    /// Get current screen content as string
    pub fn content_as_string(&self) -> String {
        let mut result = String::new();
        for row in 0..self.rows {
            let line = self.row_text(row);
            result.push_str(line.trim_end());
            result.push('\n');
        }
        result
    }

    /// Helper to find the last significant column in a row (non-space,
    /// styled or bordered)
    fn find_last_significant(&self, row_cells: &[Cell]) -> usize {
        let default_fg = Color::Named(NamedColor::White);
        let default_bg = Color::Named(NamedColor::Black);
        let default_flags = crate::cell::CellFlags::default();

        let mut last_significant = 0;
        for (col, cell) in row_cells.iter().enumerate() {
            if cell.flags.wide_char_spacer() {
                continue;
            }
            let has_content = cell.c != ' ' || cell.has_combining_chars();
            let has_styling = cell.fg() != default_fg
                || cell.bg() != default_bg
                || cell.flags != default_flags
                || cell.underline_color().is_some();
            if has_content || has_styling || cell.border_id() != 0 {
                last_significant = col + 1;
            }
        }
        last_significant
    }

    /// Screen rows a replay of this row's styled export fills at `cols`
    /// columns: a scrollback row kept from a wider screen wraps, and a wide
    /// character that does not fit starts the next row.
    pub(crate) fn replayed_rows(&self, row_cells: &[Cell]) -> usize {
        let last_sig = self.find_last_significant(row_cells);
        let (mut rows, mut col) = (1, 0);
        for cell in row_cells[..last_sig]
            .iter()
            .filter(|cell| !cell.flags.wide_char_spacer())
        {
            let width = if cell.flags.wide_char() { 2 } else { 1 };
            if col + width > self.cols && col > 0 {
                rows += 1;
                col = 0;
            }
            col += width;
        }
        rows
    }

    /// One logical line (the rows it wraps over) with SGR styling, ending in
    /// the reset state. Trailing unstyled blanks are dropped, and a control
    /// character held by a cell is written as a space. Borders and links are
    /// not carried.
    pub(crate) fn styled_logical_line(&self, rows: &[&[Cell]]) -> String {
        let mut cells: Vec<Cell> = rows.concat();
        for cell in &mut cells {
            if cell.c.is_control() {
                cell.c = ' ';
            }
            if cell.combining().iter().any(|c| c.is_control()) {
                cell.combining = None;
            }
        }
        let last_sig = self.find_last_significant(&cells);
        let mut result = String::new();
        let mut state = SgrState::reset();
        if push_styled_cells_inner(
            &mut result,
            &cells,
            last_sig,
            &mut state,
            None,
            None,
            self.cols,
            false,
        ) {
            result.push_str("\x1b[0m");
        }
        result
    }

    /// Export the entire buffer with ANSI styling. Cell borders are not
    /// carried: a bordered blank cell is still significant, but no pen
    /// commands are sent. See [`Self::export_styled_buffer_with_borders`].
    pub fn export_styled_buffer(&self) -> String {
        self.export_styled_buffer_inner(None)
    }

    /// [`Self::export_styled_buffer`] carrying cell borders: before a cell
    /// whose border set differs from the pen last sent, the pen commands that
    /// make it current; at the end of every line that carried a pen, a pen
    /// reset ahead of the line's SGR 0. A buffer without borders exports
    /// byte-identically.
    pub fn export_styled_buffer_with_borders(&self, borders: &BorderStore) -> String {
        self.export_styled_buffer_inner(Some(borders))
    }

    fn export_styled_buffer_inner(&self, borders: Option<&BorderStore>) -> String {
        let mut result = String::new();
        let mut state = SgrState::reset();

        for i in 0..self.scrollback_lines {
            if let Some(line) = self.scrollback_line(i) {
                let last_sig = self.find_last_significant(line);
                let carried = state != SgrState::reset();
                let emitted = push_styled_cells_inner(
                    &mut result,
                    line,
                    last_sig,
                    &mut state,
                    borders,
                    None,
                    self.cols,
                    false,
                );
                if !self.is_scrollback_wrapped(i) {
                    let pen_carried = end_border_pen(&mut result, &mut state);
                    // PM-032: a row the program never styled is plain text —
                    // the reset only exists to end an SGR run (this row's,
                    // or a pen carried across wrapped rows).
                    if emitted || carried || pen_carried {
                        result.push_str("\x1b[0m\n");
                    } else {
                        result.push('\n');
                    }
                    state = SgrState::reset();
                }
            }
        }

        for row in 0..self.rows {
            if let Some(line) = self.row(row) {
                let last_sig = self.find_last_significant(line);
                let carried = state != SgrState::reset();
                let emitted = push_styled_cells_inner(
                    &mut result,
                    line,
                    last_sig,
                    &mut state,
                    borders,
                    None,
                    self.cols,
                    false,
                );
                if row < self.rows - 1 {
                    if !self.is_line_wrapped(row) {
                        let pen_carried = end_border_pen(&mut result, &mut state);
                        if emitted || carried || pen_carried {
                            result.push_str("\x1b[0m\n");
                        } else {
                            result.push('\n');
                        }
                        state = SgrState::reset();
                    }
                } else if last_sig > 0 {
                    let pen_carried = end_border_pen(&mut result, &mut state);
                    if emitted || carried || pen_carried {
                        result.push_str("\x1b[0m\n");
                    } else {
                        result.push('\n');
                    }
                }
            }
        }
        // A wrapped row carried a pen into a blank last row.
        if end_border_pen(&mut result, &mut state) {
            result.push_str("\x1b[0m");
        }

        result
    }

    /// One row's cells with ANSI styling: SGR-diffed text up to the last
    /// significant cell, then a reset. No cursor movement or line ending.
    /// Cell borders are not carried; see
    /// [`Self::push_standalone_row`], which every producer uses.
    /// The border-free bytes are pinned by `test_styled_exports_golden_bytes`.
    #[cfg(test)]
    pub(crate) fn export_row_styled(&self, row_cells: &[Cell]) -> String {
        self.export_row_styled_inner(row_cells, None, None)
    }

    /// [`Self::export_row_styled`] carrying cell borders, as
    /// [`Self::export_visible_screen_styled_with_borders`] does per row.
    #[cfg(test)]
    pub(crate) fn export_row_styled_with_borders(
        &self,
        row_cells: &[Cell],
        borders: &BorderStore,
    ) -> String {
        self.export_row_styled_inner(row_cells, Some(borders), None)
    }

    /// The styled bytes, borders and OSC 8 links of the cell that is printed
    /// again to leave a wrap pending. `cells` is a slice of a row, so `stays`
    /// says whether the print leaves the cursor on its last column.
    pub(crate) fn export_wrap_cell(
        &self,
        cells: &[Cell],
        borders: &BorderStore,
        links: &HashMap<u32, String>,
        stays: bool,
    ) -> String {
        let mut result = String::new();
        let last_sig = self.find_last_significant(cells);
        if last_sig == 0 {
            return result;
        }
        let mut state = SgrState::reset();
        let emitted = push_styled_cells_inner(
            &mut result,
            cells,
            last_sig,
            &mut state,
            Some(borders),
            Some(links),
            if stays { cells.len() } else { usize::MAX },
            false,
        );
        end_link(&mut result, &mut state);
        push_protection(&mut result, &mut state, false);
        if end_border_pen(&mut result, &mut state) || emitted {
            result.push_str("\x1b[0m");
        }
        result
    }

    #[cfg(test)]
    fn export_row_styled_inner(
        &self,
        row_cells: &[Cell],
        borders: Option<&BorderStore>,
        links: Option<&HashMap<u32, String>>,
    ) -> String {
        let mut result = String::new();
        if self
            .push_standalone_row(&mut result, row_cells, borders, links, false)
            .is_some()
        {
            result.push_str("\x1b[0m");
        }
        result
    }

    /// Append one row's cells up to its last significant cell, SGR-diffed
    /// from the default state (no style carries in from a previous row).
    /// Returns `None` when the row has no significant cell (nothing is
    /// appended), else whether the row needs its trailing SGR 0. The caller
    /// frames the row (cursor addressing, trailing reset, newline).
    fn push_standalone_row(
        &self,
        result: &mut String,
        row_cells: &[Cell],
        borders: Option<&BorderStore>,
        links: Option<&HashMap<u32, String>>,
        keep_widths: bool,
    ) -> Option<bool> {
        let last_sig = self.find_last_significant(row_cells);
        if last_sig == 0 {
            return None;
        }
        let mut state = SgrState::reset();
        let emitted = push_styled_cells_inner(
            result,
            row_cells,
            last_sig,
            &mut state,
            borders,
            links,
            self.cols,
            keep_widths,
        );
        end_link(result, &mut state);
        push_protection(result, &mut state, false);
        Some(end_border_pen(result, &mut state) || emitted)
    }

    /// [`Self::push_standalone_row`] with borders and links for a whole
    /// history line, replayed from the start of a blank row: a cluster keeps the width
    /// it has here. A line wider than the grid wraps in the replay, where
    /// there is no one row to keep it on.
    pub(crate) fn export_history_line_styled(
        &self,
        row_cells: &[Cell],
        borders: &BorderStore,
        links: &HashMap<u32, String>,
    ) -> String {
        let mut result = String::new();
        let keep = row_cells.len() <= self.cols;
        if self
            .push_standalone_row(&mut result, row_cells, Some(borders), Some(links), keep)
            .is_some()
        {
            result.push_str("\x1b[0m");
        }
        result
    }

    /// Export only the visible screen with ANSI styling. Cell borders are
    /// not carried; see [`Self::export_visible_screen_styled_with_borders`].
    pub fn export_visible_screen_styled(&self) -> String {
        self.export_visible_screen_styled_inner(None, None)
    }

    /// [`Self::export_visible_screen_styled`] carrying cell borders. A row
    /// that carried a pen ends with a pen reset and then its SGR 0, which
    /// clears the outside colour and radius too, so no row leaves a pen for
    /// the next. A screen without borders exports byte-identically.
    pub fn export_visible_screen_styled_with_borders(&self, borders: &BorderStore) -> String {
        self.export_visible_screen_styled_inner(Some(borders), None)
    }

    /// [`Self::export_visible_screen_styled_with_borders`] also carrying OSC 8
    /// hyperlinks, resolved against `links` (the terminal's id-to-URI
    /// table). A screen without links exports byte-identically.
    pub fn export_visible_screen_styled_with_borders_and_links(
        &self,
        borders: &BorderStore,
        links: &HashMap<u32, String>,
    ) -> String {
        self.export_visible_screen_styled_inner(Some(borders), Some(links))
    }

    fn export_visible_screen_styled_inner(
        &self,
        borders: Option<&BorderStore>,
        links: Option<&HashMap<u32, String>>,
    ) -> String {
        use std::fmt::Write as _;
        let mut result = String::new();
        result.push_str("\x1b[H");

        for row in 0..self.rows {
            if let Some(row_cells) = self.row(row) {
                let row_start = result.len();
                let _ = write!(result, "\x1b[{};1H", row + 1);
                if self
                    .push_standalone_row(&mut result, row_cells, borders, links, true)
                    .is_some()
                {
                    result.push_str("\x1b[0m");
                } else {
                    // Blank row: drop the cursor address just written.
                    result.truncate(row_start);
                }
            }
        }
        result
    }

    /// Export the visible screen as newline-framed rows with inline SGR —
    /// the `capture-pane -e` shape (tmux's `-e` precedent: one line per
    /// grid row, escape bytes inline, no cursor addressing).
    ///
    /// Unlike [`Self::export_visible_screen_styled`] (cursor-addressed,
    /// for replay into an emulator), every row becomes exactly one
    /// `\n`-terminated line, empty rows included. A row that emitted no
    /// SGR run is plain text; a row that did is terminated with
    /// `\x1b[0m` before its newline. Cell borders are not carried; see
    /// [`Self::export_visible_screen_styled_lines_with_borders`].
    pub fn export_visible_screen_styled_lines(&self) -> String {
        self.export_visible_screen_styled_lines_inner(None)
    }

    /// [`Self::export_visible_screen_styled_lines`] carrying cell borders.
    /// A row that carried a pen is terminated with the pen reset and
    /// `\x1b[0m` before its newline, like a row with an SGR run. A screen
    /// without borders exports byte-identically.
    pub fn export_visible_screen_styled_lines_with_borders(&self, borders: &BorderStore) -> String {
        self.export_visible_screen_styled_lines_inner(Some(borders))
    }

    fn export_visible_screen_styled_lines_inner(&self, borders: Option<&BorderStore>) -> String {
        let mut result = String::new();
        for row in 0..self.rows {
            let emitted_sgr = self
                .row(row)
                .and_then(|row_cells| {
                    self.push_standalone_row(&mut result, row_cells, borders, None, false)
                })
                .unwrap_or(false);
            if emitted_sgr {
                result.push_str("\x1b[0m");
            }
            result.push('\n');
        }
        result
    }

    /// Export scrollback lines only, with ANSI styling
    ///
    /// The styled counterpart of the plain scrollback export: the same line
    /// selection and order (`max_lines` keeps the NEWEST rows, emitted
    /// newest-first like the Plain path), with per-run SGR so colors and
    /// attributes survive the export.
    ///
    /// Soft-wrapped rows are joined into their logical line: the logical
    /// lines are emitted newest-first, each one's rows in grid order (a
    /// wrapped row continues into the NEWER row below it). Every emitted
    /// line ends with a reset and newline, including a line whose head is
    /// cut off by `max_lines` (only its newest rows are exported) and a
    /// newest row whose continuation is still on screen.
    ///
    /// Cell borders are not carried; see
    /// [`Self::export_scrollback_styled_with_borders`].
    pub fn export_scrollback_styled(&self, max_lines: Option<usize>) -> String {
        self.export_scrollback_styled_inner(max_lines, None)
    }

    /// [`Self::export_scrollback_styled`] carrying cell borders, with a pen
    /// reset ahead of each line's reset. A buffer without borders exports
    /// byte-identically.
    pub fn export_scrollback_styled_with_borders(
        &self,
        max_lines: Option<usize>,
        borders: &BorderStore,
    ) -> String {
        self.export_scrollback_styled_inner(max_lines, Some(borders))
    }

    fn export_scrollback_styled_inner(
        &self,
        max_lines: Option<usize>,
        borders: Option<&BorderStore>,
    ) -> String {
        let lines_to_export = max_lines
            .unwrap_or(self.scrollback_lines)
            .min(self.scrollback_lines);
        let first = self.scrollback_lines - lines_to_export;
        let mut result = String::new();

        let mut end = self.scrollback_lines;
        while end > first {
            let mut start = end - 1;
            while start > first && self.is_scrollback_wrapped(start - 1) {
                start -= 1;
            }
            let mut state = SgrState::reset();
            for i in start..end {
                if let Some(line) = self.scrollback_line(i) {
                    let last_sig = self.find_last_significant(line);
                    push_styled_cells_inner(
                        &mut result,
                        line,
                        last_sig,
                        &mut state,
                        borders,
                        None,
                        self.cols,
                        false,
                    );
                }
            }
            end_border_pen(&mut result, &mut state);
            result.push_str("\x1b[0m\n");
            end = start;
        }

        result
    }

    /// Generate a debug snapshot of the grid
    pub fn debug_snapshot(&self) -> String {
        use std::fmt::Write;
        let mut output = String::new();
        writeln!(
            output,
            "Grid: {}x{} (scrollback: {}/{})",
            self.cols, self.rows, self.scrollback_lines, self.max_scrollback
        )
        .expect("writing to a String cannot fail");
        for row in 0..self.rows {
            let line: String = (0..self.cols)
                .map(|col| {
                    if let Some(cell) = self.get(col, row) {
                        if cell.c == '\0' || cell.c == ' ' {
                            ' '
                        } else {
                            cell.c
                        }
                    } else {
                        '?'
                    }
                })
                .collect();
            writeln!(output, "{:3}: |{}|", row, line).expect("writing to a String cannot fail");
        }
        output
    }
}
