//! The passthrough `Session`'s status row: composition, the DECSTBM
//! reservation draw, and the tracked-cell cursor placement.

use super::*;

/// The most a pane can show of a `(cols, rows)` host grid: the host minus the
/// reserved status row. It is the size report [`Session::resync`] sends, and
/// [`Session::pane_grid`] starts from it: the shadow emulator must not be
/// taller, or the shadow tracks a scrolled pane's cursor onto the
/// status row (outside the `1;rows-1` scroll region) and every status draw
/// parks the host cursor where line feeds never scroll (card 01a11d62).
pub(super) fn pane_grid(cols: u16, rows: u16) -> (u16, u16) {
    (cols, rows.saturating_sub(1).max(1))
}

/// How long the pane may be silent inside a sequence before the status row
/// gives up on the rest of it.
const UNFINISHED_QUIET: std::time::Duration = std::time::Duration::from_secs(5);
/// The same for a sequence that keeps receiving bytes and never ends.
const UNFINISHED_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Holds the status row back while the host is inside a pane's sequence.
#[derive(Debug, Default)]
pub(super) struct RowGate {
    /// When the draw now waiting was first put off.
    owed_since: Option<std::time::Instant>,
    last_output: Option<std::time::Instant>,
}

impl RowGate {
    pub(super) fn saw_output(&mut self) {
        self.last_output = Some(std::time::Instant::now());
    }
}

impl Session {
    /// The pane's grid on a `(cols, rows)` host: what the host can show, or
    /// less when the daemon keeps the pane smaller. The scroll region, the
    /// shadow emulator and the output filter all follow it.
    pub(super) fn pane_grid(&self, cols: u16, rows: u16) -> (u16, u16) {
        let (cols, rows) = pane_grid(cols, rows);
        match self.pane_size {
            Some((pane_cols, pane_rows)) => (cols.min(pane_cols), rows.min(pane_rows)),
            None => (cols, rows),
        }
    }

    /// Whether the pane's bytes stopped inside an escape sequence, a control
    /// string, a character or a synchronized update: anything written to the
    /// host now would land inside it. In an update the shadow only buffers,
    /// so its cursor and pen are behind the host's.
    fn host_mid_sequence(&self) -> bool {
        let pane = self.emulator.terminal();
        pane.synchronized_updates()
            || !pane.unfinished_character().is_empty()
            || !pane.unfinished_sequence().is_empty()
    }

    /// Draw the status row a pane sequence held back, once it has ended.
    pub(super) fn draw_owed_status(&mut self) {
        if self.reporting.row.owed_since.is_some() && !self.host_mid_sequence() {
            self.draw_status();
        }
    }

    /// End a sequence the pane left open, on the host and in the shadow.
    fn abort_unfinished(&mut self) {
        // The update goes first: CAN inside it would only be buffered.
        const UPDATE_END: &[u8] = b"\x1b[?2026l";
        // CAN ends the parser's sequence, ST the Kitty pre-filter's.
        const ABORT: &[u8] = b"\x18\x1b\\";
        let synchronized = self.emulator.terminal().synchronized_updates();
        if synchronized {
            self.emulator.feed(UPDATE_END);
        }
        self.emulator.feed(ABORT);
        // What the filter held never reached the host.
        self.border_queries = Default::default();
        write_host(ABORT);
        if synchronized {
            write_host(UPDATE_END);
        }
    }

    /// Whether the host grid changed since the last status draw. The
    /// first call sees `drawn_size == None` and reports true; the draw
    /// then records the size.
    pub(super) fn size_changed(&mut self) -> bool {
        let size = conn::terminal_grid();
        let changed = self.drawn_size != Some(size);
        self.drawn_size = Some(size);
        changed
    }

    /// The composed status line, sans padding/positioning: session name,
    /// pane title, agent count, and the held-dead cue with its respawn
    /// hint.
    pub(super) fn status_line(&self) -> String {
        // Pane titles come from OSC 0/2 in pane output, and names from the
        // control socket: strip controls before they reach the host.
        let session = if self.session_name.is_empty() {
            "-".into()
        } else {
            crate::mux::strip_controls(&self.session_name)
        };
        let title = if self.pane_title.is_empty() {
            crate::mux::strip_controls(&self.pane)
        } else {
            crate::mux::strip_controls(&self.pane_title)
        };
        // The workspaces segment leads the line: every workspace's name
        // in id order, the DISPLAYED session's workspace bracketed (the
        // daemon's active one when the session carries none — the TUI
        // audit's F1: the bracket names what the view shows, not the
        // daemon-wide pointer).
        let mut line = String::new();
        if !self.workspaces.is_empty() {
            line.push(' ');
            let bracket = self
                .session_workspace
                .clone()
                .or_else(|| self.active_workspace.clone());
            for (index, (id, name)) in self.workspaces.iter().enumerate() {
                if index > 0 {
                    line.push(' ');
                }
                let name = crate::mux::strip_controls(name);
                if Some(id) == bracket.as_ref() {
                    line.push('[');
                    line.push_str(&name);
                    line.push(']');
                } else {
                    line.push_str(&name);
                }
            }
            line.push_str(" |");
        }
        line.push_str(&format!(" {session} | {title}"));
        // The host wraps a narrower pane's lines at its own width, so say
        // which width the pane has.
        if let (Some((cols, rows)), Some((host_cols, _))) = (self.pane_size, self.drawn_size) {
            if cols < host_cols {
                line.push_str(&format!(" | pane {cols}x{rows}"));
            }
        }
        if self.agents > 0 {
            line.push_str(&format!(" | {} agent(s)", self.agents));
        }
        if let Some(code) = self.exited {
            let chord = format!(
                "{} {}",
                crate::mux::attach::panels::spell_key(self.prefix),
                crate::mux::config::spell_chord(&self.management.respawn)
            );
            match code {
                Some(code) => line.push_str(&format!(" | (exited {code} — {chord} respawns)")),
                None => line.push_str(&format!(" | (exited ? — {chord} respawns)")),
            }
        }
        // The prefix cue: while the prefix chord is armed (sent, awaiting
        // its second key) the row says so — the indication the combo was
        // seen (tmux's status-line prefix indication).
        if self.prefix_pending {
            line = format!(" prefix |{line}");
        }
        // A reload (or its failure) leads the line: it is the freshest
        // fact and the one the user is waiting to see.
        if let Some(flash) = &self.flash {
            line = format!(" {} |{line}", flash.text);
        }
        line
    }

    /// The status line: draw `session | title [| N agents] [| (exited N —
    /// C-b r respawns)]` inverse-video on the reserved bottom row, set the
    /// pane's scroll region, margins and origin mode again (the draw needs
    /// them off), and re-place the cursor ABSOLUTELY at the pane's tracked
    /// cell.
    ///
    /// The draw never uses ESC 7/ESC 8: it would replace the pane's cursor
    /// save, or give the host one the pane does not have. The pen and the
    /// character set are written out again from the shadow, and the cursor
    /// is an absolute CUP at the shadow's tracked cell.
    pub(super) fn draw_status(&mut self) {
        self.draw_status_at(std::time::Instant::now());
    }

    /// Put off while the pane is inside a sequence, up to a limit.
    pub(super) fn draw_status_at(&mut self, now: std::time::Instant) {
        let (cols, rows) = conn::terminal_grid();
        if rows < 2 || cols < 2 {
            return; // nowhere to put a status row
        }
        if self.host_mid_sequence() {
            let since = *self.reporting.row.owed_since.get_or_insert(now);
            let last = self.reporting.row.last_output.unwrap_or(since);
            if now.saturating_duration_since(last) < UNFINISHED_QUIET
                && now.saturating_duration_since(since) < UNFINISHED_LIMIT
            {
                return;
            }
            self.abort_unfinished();
        }
        self.reporting.row.owed_since = None;
        let bytes = self.status_draw_bytes(rows, cols);
        write_host(&bytes);
    }

    /// The status draw's byte emission, `(rows, cols)` parameterized so the
    /// headless suite can assert the cursor contract. The tracked-cell CUP
    /// closes the byte run.
    pub(super) fn status_draw_bytes(&mut self, rows: u16, cols: u16) -> Vec<u8> {
        let bottom = rows; // DECSTBM + CUP rows are 1-indexed inclusive
        let line = self.status_line();
        let width = (cols as usize).saturating_sub(1);
        let (head, used) = super::text_input::truncate_to_width(&line, width);
        let mut text = head.to_string();
        if used < width {
            text.push_str(&" ".repeat(width - used));
        }
        // Re-fits the shadow, so it comes before reading its margins.
        let (tracked_col, tracked_row) = self.tracked_cell(rows, cols);
        let pane_rows = usize::from(self.pane_grid(cols, rows).1);
        // Without scrollback: the modes, the pen and the saved slots.
        let Ok(pane) = self.emulator.terminal().try_capture_snapshot_capped(0) else {
            return Vec::new();
        };
        let (mut top, mut region_bottom) = (pane.scroll_region_top, pane.scroll_region_bottom);
        region_bottom = region_bottom.min(pane_rows - 1);
        if top >= region_bottom {
            top = 0;
            region_bottom = pane_rows - 1;
        }
        let margins = pane
            .use_lr_margins
            .then_some((pane.left_margin, pane.right_margin));

        let mut draw = String::from("\x1b[?6l");
        if margins.is_some() {
            draw.push_str("\x1b[?69l");
        }
        // ASCII for the text; the pane's set is put back below.
        draw.push_str("\x1b(B\x0f");
        // The row is the client's own: outside any link the pane has open.
        let linked = pane.open_hyperlink_id != 0;
        if linked {
            draw.push_str("\x1b]8;;\x1b\\");
        }
        draw.push_str(&format!("\x1b[{bottom};1H\x1b[0m\x1b[7m{text}\x1b[0m"));
        if linked {
            let terminal = self.emulator.terminal();
            draw.push_str(&link_sequence(terminal, pane.open_hyperlink_id));
        }
        draw.push_str(&pen_and_charset(&pane));
        // DECSTBM, DECSLRM and origin mode home the cursor, so the cursor
        // is placed last.
        draw.push_str(&format!("\x1b[{};{}r", top + 1, region_bottom + 1));
        let (mut row, mut col) = (usize::from(tracked_row), usize::from(tracked_col));
        if let Some((left, right)) = margins {
            draw.push_str(&format!("\x1b[?69h\x1b[{};{}s", left + 1, right + 1));
            if pane.origin_mode {
                col = col.saturating_sub(left);
            }
        }
        if pane.origin_mode {
            draw.push_str("\x1b[?6h");
            row = row.saturating_sub(top);
        }
        if pane.pending_wrap {
            let terminal = self.emulator.terminal();
            draw.push_str(&wrapped_cell(
                terminal,
                &pane,
                (usize::from(tracked_col), usize::from(tracked_row)),
                (col, row),
            ));
        } else {
            draw.push_str(&format!("\x1b[{};{}H", row + 1, col + 1));
        }
        draw.into_bytes()
    }

    /// The pane's tracked cursor cell, `(col, row)`, 0-based, clamped into
    /// the pane's content region ([`Session::pane_grid`]). The shadow
    /// emulator is re-fit to the pane grid when that changed; its tracked cursor is the pane's truth — including over a
    /// held-dead pane, where the frozen screen's cell is the right place
    /// to put the cursor.
    pub(super) fn tracked_cell(&mut self, rows: u16, cols: u16) -> (u16, u16) {
        let (pane_cols, pane_rows) = self.pane_grid(cols, rows);
        let (ecols, erows) = self.emulator.terminal().size();
        if (ecols as u16, erows as u16) != (pane_cols, pane_rows) {
            // Re-fit to the pane grid; the tracked cursor survives the
            // re-fit (the core Terminal clamps it into bounds).
            self.emulator.resize(pane_cols, pane_rows);
        }
        let cursor = self.emulator.terminal().cursor();
        let (col, row) = (cursor.col as u16, cursor.row as u16);
        (
            col.min(pane_cols.saturating_sub(1)),
            row.min(pane_rows.saturating_sub(1)),
        )
    }
}

/// What opens link `id` of `terminal` on the host; for none, what closes it.
fn link_sequence(terminal: &par_term_emu_core::terminal::Terminal, id: u32) -> String {
    terminal
        .get_hyperlink_url(id)
        .filter(|uri| !uri.chars().any(char::is_control))
        .map(|uri| format!("\x1b]8;;{uri}\x1b\\"))
        .unwrap_or_else(|| "\x1b]8;;\x1b\\".to_string())
}

/// What opens again the link `terminal`'s program has open, if any.
pub(super) fn open_link(terminal: &par_term_emu_core::terminal::Terminal) -> Option<String> {
    let pane = terminal.try_capture_snapshot_capped(0).ok()?;
    (pane.open_hyperlink_id != 0).then(|| link_sequence(terminal, pane.open_hyperlink_id))
}

/// Put the cursor back with its wrap pending, which a CUP cancels: print the
/// pane's last cell again. `at` is the cell in the grid, `cup` the same cell as
/// CUP addresses it.
fn wrapped_cell(
    terminal: &par_term_emu_core::terminal::Terminal,
    pane: &par_term_emu_core::terminal::replay_snapshot::TerminalSnapshot,
    at: (usize, usize),
    cup: (usize, usize),
) -> String {
    use par_term_emu_core::cell_borders::{encode_pen_transition, BorderSet};

    let Some(cells) = terminal.active_grid().row(at.1) else {
        return format!("\x1b[{};{}H", cup.1 + 1, cup.0 + 1);
    };
    let wide = at.0 > 0 && cells[at.0].flags().wide_char_spacer();
    let (cell, col) = if wide {
        (&cells[at.0 - 1], cup.0.saturating_sub(1))
    } else {
        (&cells[at.0], cup.0)
    };
    let link = |id: u32| link_sequence(terminal, id);
    let cell_link = cell.flags().hyperlink_id.map_or(0, |id| id.get());
    let open_link = pane.open_hyperlink_id;

    let mut out = format!("\x1b[{};{}H", cup.1 + 1, col + 1);
    if pane.insert_mode {
        out.push_str("\x1b[4l");
    }
    out.push_str("\x1b(B\x0f");
    out.push_str(&sgr(
        cell.fg(),
        cell.bg(),
        cell.underline_color(),
        cell.flags(),
    ));
    if let Some(&border) = (cell.border_id() as usize)
        .checked_sub(1)
        .and_then(|index| pane.border_sets.get(index))
    {
        out.push_str(&encode_pen_transition(BorderSet::EMPTY, border));
    }
    if cell_link != open_link {
        out.push_str(&link(cell_link));
    }
    out.push_str(&cell.get_grapheme());
    if cell_link != open_link {
        out.push_str(&link(open_link));
    }
    if pane.insert_mode {
        out.push_str("\x1b[4h");
    }
    out.push_str(&pen_and_charset(pane));
    out
}

/// The pane's pen, border pen included, and its character set, written over
/// a reset pen and ASCII in G0.
fn pen_and_charset(
    pane: &par_term_emu_core::terminal::replay_snapshot::TerminalSnapshot,
) -> String {
    use par_term_emu_core::cell_borders::{encode_pen_transition, BorderSet};
    use par_term_emu_core::terminal::Charset;

    let mut out = pen(pane);
    let border = (pane.border_id as usize)
        .checked_sub(1)
        .and_then(|index| pane.border_sets.get(index));
    if let Some(&border) = border {
        out.push_str(&encode_pen_transition(BorderSet::EMPTY, border));
    }
    if pane.charsets.g0 == Charset::DecLineDrawing {
        out.push_str("\x1b(0");
    }
    if pane.charsets.active_g == 1 {
        out.push('\x0e');
    }
    out
}

/// The SGR run for the pane's current pen.
fn pen(pane: &par_term_emu_core::terminal::replay_snapshot::TerminalSnapshot) -> String {
    sgr(pane.fg, pane.bg, pane.underline_color, &pane.flags)
}

/// The SGR run for one set of attributes, from any pen. The core's default
/// colors are omitted, as its own replay omits them.
fn sgr(
    fg: par_term_emu_core::color::Color,
    bg: par_term_emu_core::color::Color,
    underline_color: Option<par_term_emu_core::color::Color>,
    flags: &par_term_emu_core::cell::CellFlags,
) -> String {
    use par_term_emu_core::cell::UnderlineStyle;
    use par_term_emu_core::color::{Color, NamedColor};

    let mut params = vec!["0".to_string()];
    for (on, code) in [
        (flags.bold(), "1"),
        (flags.dim(), "2"),
        (flags.italic(), "3"),
        (flags.blink(), "5"),
        (flags.reverse(), "7"),
        (flags.hidden(), "8"),
        (flags.strikethrough(), "9"),
        (flags.overline(), "53"),
    ] {
        if on {
            params.push(code.to_string());
        }
    }
    if flags.underline() {
        params.push(
            match flags.underline_style {
                UnderlineStyle::Double => "4:2",
                UnderlineStyle::Curly => "4:3",
                UnderlineStyle::Dotted => "4:4",
                UnderlineStyle::Dashed => "4:5",
                _ => "4",
            }
            .to_string(),
        );
    }
    let color = |color: Color, layer: u8| match color {
        Color::Named(named) => {
            let index = named as u8;
            if layer == 58 {
                format!("58;5;{index}")
            } else if index < 8 {
                format!("{}", layer - 8 + index)
            } else {
                format!("{}", layer + 52 + index - 8)
            }
        }
        Color::Indexed(index) => format!("{layer};5;{index}"),
        Color::Rgb(r, g, b) => format!("{layer};2;{r};{g};{b}"),
    };
    if fg != Color::Named(NamedColor::White) {
        params.push(color(fg, 38));
    }
    if bg != Color::Named(NamedColor::Black) {
        params.push(color(bg, 48));
    }
    if let Some(underline) = underline_color {
        params.push(color(underline, 58));
    }
    format!("\x1b[{}m", params.join(";"))
}
