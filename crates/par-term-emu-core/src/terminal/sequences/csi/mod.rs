//! CSI (Control Sequence Introducer) sequence handling dispatcher

mod color_stack;
mod cursor;
mod edit;
mod erase;
mod keyboard;
pub(crate) mod mode;
mod report;
mod scroll;
mod style;
mod window;

use crate::cursor::Cursor;
use crate::debug;
use crate::graphics::GraphicsStore;
use crate::grid::Grid;
use crate::terminal::{ColorThemeState, EventBroker, Terminal, TextAttributes};
use vte::Params;

/// First parameter as a count; 0 or missing means 1 (the VT default the
/// cursor-motion and insert/delete handlers share).
pub(super) fn count_param(params: &Params) -> usize {
    let n = params
        .iter()
        .next()
        .and_then(|p| p.first())
        .copied()
        .unwrap_or(1) as usize;
    if n == 0 {
        1
    } else {
        n
    }
}

/// Intermediates that route `CSI u` to the Kitty keyboard protocol rather
/// than SCORC/DECSMBV.
const KITTY_KEYBOARD_INTERMEDIATES: &[u8] = b"=?><";

/// Intermediates that route `CSI p` to the report handler: DECSCL (`"`),
/// DECSTR (`!`), and DECRQM (`$`).
const REPORT_P_INTERMEDIATES: &[u8] = b"\"!$";

/// Whether a sequence with these intermediates (private marker included) and
/// final byte has a handler. A handler added for a new form is listed here.
fn is_implemented_form(intermediates: &[u8], action: char) -> bool {
    let finals = match intermediates {
        [] => return true,
        b"?" => "hlJKncqmu",
        b">" => "cqmu",
        b"=" | b"<" => "u",
        b" " => "qtu",
        b"\"" => "qp",
        b"!" => "p",
        b"$" => "prtvxz{",
        b"*" => "xy",
        b"#" => "PQR",
        b"?$" => "p",
        b"?\"" => "q",
        _ => return false,
    };
    finals.contains(action)
}

/// True when any byte of `wanted` appears among the sequence's intermediates.
fn has_any_intermediate(intermediates: &[u8], wanted: &[u8]) -> bool {
    intermediates.iter().any(|b| wanted.contains(b))
}

fn log_unsupported_csi(action: char) {
    debug::log(
        debug::DebugLevel::Debug,
        "CSI",
        &format!("Unsupported CSI action: {}", action),
    );
}

impl Terminal {
    /// VTE CSI dispatch - handle CSI sequences. The root of the CSI
    /// fan-out: every family's handler is reached from here, so this is the
    /// one CSI function that holds `Terminal`.
    pub(in crate::terminal) fn csi_dispatch_impl(
        &mut self,
        params: &Params,
        intermediates: &[u8],
        _ignore: bool,
        action: char,
    ) {
        // Extract params for debug logging only when a Debug-level message
        // will be written — this runs for every CSI sequence (QA-112), and
        // the Vec is not used by the dispatch itself (the 's' branch reads
        // params.is_empty() directly).
        if debug::is_enabled(debug::DebugLevel::Debug) {
            let params_vec: Vec<i64> = params
                .iter()
                .flat_map(|subparams| subparams.iter().copied().map(|p| p as i64))
                .collect();

            debug::log_csi_dispatch(&params_vec, intermediates, action);
        }

        // A private marker or intermediate makes a different command; running
        // the plain one for it corrupts the screen.
        if !is_implemented_form(intermediates, action) {
            log_unsupported_csi(action);
            return;
        }

        match action {
            'A' | 'B' | 'C' | 'D' | 'a' | 'e' | 'H' | 'f' | 'E' | 'F' | 'G' | '`' | 'd' | 'I'
            | 'Z' | 'g' => {
                self.handle_csi_cursor(action, params, intermediates);
            }
            'J' if !self.alt_screen_active
                && params.iter().next().and_then(|p| p.first()) == Some(&3) =>
            {
                self.erase_primary_saved_lines();
            }
            'J' | 'K' | 'X' => {
                // Inlined grid selection: `active_grid_mut()` would borrow
                // all of `self`, and this arm splits borrows with
                // `&mut self.graphics.graphics_store` below.
                let grid = if self.alt_screen_active {
                    &mut self.alt_grid
                } else {
                    &mut self.grid
                };
                handle_csi_erase_dispatch(
                    EraseDispatchCtx {
                        grid,
                        graphics_store: &mut self.graphics.graphics_store,
                        events: &mut self.events,
                        attrs: &self.attrs,
                        cursor: &self.cursor,
                        pending_wrap: &mut self.pending_wrap,
                        alternate: self.alt_screen_active,
                        closed_zone: &mut self.shell_state.closed_zone_id,
                        command_history: (!self.alt_screen_active)
                            .then_some(&mut self.command_history_state),
                    },
                    action,
                    params,
                    intermediates,
                );
            }
            'S' | 'T' => {
                let ctx = crate::terminal::damage::row_operation_ctx(self);
                scroll::handle_csi_scroll(ctx.scroll, ctx.margins, action, params);
            }
            'm' => {
                // Plain SGR leaves the keyboard protocols alone.
                let before = (!intermediates.is_empty()).then(|| self.keyboard_protocols_on());
                style::handle_csi_style(
                    &mut self.attrs,
                    &mut self.keyboard_state,
                    &self.theme,
                    &mut self.response_buffer,
                    action,
                    params,
                    intermediates,
                );
                if let Some(before) = before {
                    self.report_keyboard_protocols(before);
                }
            }
            'h' | 'l' => {
                self.handle_csi_mode(action, params, intermediates);
            }
            'n' | 'c' => {
                report::handle_csi_report(report::report_ctx(self), action, params, intermediates);
            }
            'y' => {
                if intermediates.contains(&b'*') {
                    // DECRQCRA - Request Checksum of Rectangular Area
                    // Same split-borrow constraint as the 'J' arm: the
                    // grid field selection must not borrow all of `self`,
                    // because `&mut self.response_buffer` rides along.
                    let grid = if self.alt_screen_active {
                        &self.alt_grid
                    } else {
                        &self.grid
                    };
                    let area = window::RectArea::new(
                        &self.margins,
                        self.modes.origin_mode,
                        (grid.cols(), grid.rows()),
                    );
                    report::handle_decrqcra(grid, area, &mut self.response_buffer, params);
                } else {
                    report::handle_csi_report(
                        report::report_ctx(self),
                        action,
                        params,
                        intermediates,
                    );
                }
            }
            'q' => {
                // q can be DECSCUSR (with space), DECSCA (with "), or XTVERSION (with >)
                if intermediates.contains(&b' ') {
                    self.handle_csi_cursor(action, params, intermediates);
                } else if intermediates.contains(&b'"') {
                    erase::handle_decsca(&mut self.modes, params);
                } else {
                    report::handle_csi_report(
                        report::report_ctx(self),
                        action,
                        params,
                        intermediates,
                    );
                }
            }
            't' | 'r' => {
                window::handle_csi_window(window::window_ctx(self), action, params, intermediates);
            }
            's' => {
                // s can be SCOSC (no params) or DECSLRM (with params, only if DECLRMM is set)
                // We check if there are any parameters to distinguish them
                if !params.is_empty() && self.margins.use_lr_margins {
                    window::handle_csi_window(
                        window::window_ctx(self),
                        action,
                        params,
                        intermediates,
                    );
                    self.pending_wrap = false;
                } else {
                    self.handle_csi_cursor(action, params, intermediates);
                }
            }
            'x' => {
                // x can be DECREQTPARM (no intermediates), rectangular area
                // operations (with $), or DECSACE (with *).
                if intermediates.contains(&b'$') {
                    window::handle_csi_window(
                        window::window_ctx(self),
                        action,
                        params,
                        intermediates,
                    );
                } else if intermediates.contains(&b'*') {
                    window::handle_decsace(&mut self.modes, params);
                } else {
                    report::handle_csi_report(
                        report::report_ctx(self),
                        action,
                        params,
                        intermediates,
                    );
                }
            }
            'v' | 'z' => {
                // Rectangular area operations (DECCRA, etc.)
                if intermediates.contains(&b'$') {
                    window::handle_csi_window(
                        window::window_ctx(self),
                        action,
                        params,
                        intermediates,
                    );
                }
            }
            '{' => {
                // { with $ is DECSERA (Selective Erase Rectangular Area)
                if intermediates.contains(&b'$') {
                    let (bg, border_id) = (self.attrs.bg, self.attrs.border_id);
                    let area =
                        window::RectArea::new(&self.margins, self.modes.origin_mode, self.size());
                    erase::handle_decsera(self.active_grid_mut(), area, bg, border_id, params);
                }
            }
            'L' | 'M' | '@' => {
                let ctx = crate::terminal::damage::row_operation_ctx(self);
                edit::handle_csi_edit(ctx.scroll.rows, ctx.cursor, ctx.margins, action, params);
                // IL and DL, when they act, leave the cursor at the start of
                // the line (ECMA-48, xterm).
                let region = self.margins.scroll_region_top..=self.margins.scroll_region_bottom;
                if action != '@'
                    && !self.margins.excludes_col(self.cursor.col)
                    && region.contains(&self.cursor.row)
                {
                    self.cursor.col = if self.margins.use_lr_margins {
                        self.margins.left_margin
                    } else {
                        0
                    };
                    self.pending_wrap = false;
                }
            }
            'P' if !intermediates.contains(&b'#') => {
                // Bare P is DCH (delete chars)
                let ctx = crate::terminal::damage::row_operation_ctx(self);
                edit::handle_csi_edit(ctx.scroll.rows, ctx.cursor, ctx.margins, action, params);
            }
            'P'..='R' => {
                // With #: XTPUSHCOLORS / XTPOPCOLORS / XTREPORTCOLORS. Bare Q
                // is unused and bare R is the CPR reply an application would
                // echo, not something we act on.
                let before = self.theme.cell_colors();
                self.change_defaults(|term| {
                    handle_csi_color_stack(
                        &mut term.theme,
                        &mut term.response_buffer,
                        action,
                        params,
                        intermediates,
                    );
                });
                if before != self.theme.cell_colors() {
                    self.invalidate_visible_screen();
                }
            }
            'p' => {
                // p can be DECSCL (with "), DECSTR (with !), or DECRQM (with $)
                if has_any_intermediate(intermediates, REPORT_P_INTERMEDIATES) {
                    self.handle_csi_p(params, intermediates);
                }
            }
            'b' if intermediates.is_empty() => {
                // REP - repeat the preceding graphic character
                self.repeat_last_graphic(count_param(params));
            }
            'u' => {
                // u can be SCORC (no params), DECSMBV (with params),
                // or Kitty keyboard protocol (with =, ?, >, or < intermediates)
                if has_any_intermediate(intermediates, KITTY_KEYBOARD_INTERMEDIATES) {
                    let before = self.keyboard_protocols_on();
                    keyboard::handle_csi_keyboard(
                        &mut self.keyboard_state,
                        &mut self.response_buffer,
                        action,
                        params,
                        intermediates,
                    );
                    self.report_keyboard_protocols(before);
                } else {
                    self.handle_csi_cursor(action, params, intermediates);
                }
            }
            _ => {
                log_unsupported_csi(action);
            }
        }
    }

    /// Whether the Kitty keyboard protocol and modifyOtherKeys are on.
    fn keyboard_protocols_on(&self) -> [bool; 2] {
        [
            self.keyboard_state.keyboard_flags != 0,
            self.keyboard_state.modify_other_keys_mode != 0,
        ]
    }

    /// Raise `ModeChanged` for each protocol a sequence turned on or off.
    /// Programs repeat these sequences often, so nothing else raises one.
    fn report_keyboard_protocols(&mut self, before: [bool; 2]) {
        let after = self.keyboard_protocols_on();
        for (i, name) in ["keyboard_protocol", "modify_other_keys"]
            .into_iter()
            .enumerate()
        {
            if before[i] != after[i] {
                self.events
                    .push(crate::terminal::TerminalEvent::ModeChanged(
                        name.to_string(),
                        after[i],
                    ));
            }
        }
    }

    /// REP (`CSI Ps b`): print the graphic character printed last `count`
    /// more times, through the same path as printed text (charset, pen,
    /// wrapping, wide characters). Programs whose terminfo lists `rep`
    /// (xterm-256color does) draw runs with it: htop's meter bars, dialog
    /// and mc lines. Nothing happens when the sequence does not directly
    /// follow a printed character, or when that was a zero-width one or one
    /// that joins the cell before it (a skin tone).
    /// Stays on `Terminal` because it prints through `Perform::print`, the
    /// full print path.
    pub(crate) fn repeat_last_graphic(&mut self, count: usize) {
        let Some(c) = self.charset_state.rep_char else {
            return;
        };
        let width = if c.is_ascii() {
            1
        } else {
            crate::unicode_width_config::char_width(c, &self.unicode_state.width_config)
        };
        // Nor is a skin tone, which has a width but joins the cell before it.
        if width == 0
            || crate::terminal::write::joins_previous_cell(c, self.unicode_state.codepoint_widths)
        {
            return;
        }
        // One screenful of cells at most, as in VTE: repeats past it only add
        // scrollback, and `CSI 65535 b` is 8 bytes of output. All the REPs of
        // one read share a budget, so many of them cost no more.
        let (cols, rows) = self.size();
        let screen = cols.saturating_mul(rows);
        let budget = screen.saturating_mul(crate::terminal::state::REP_SCREENFULS_PER_READ);
        let allowed = budget
            .saturating_sub(self.charset_state.rep_cells)
            .max(cols)
            .min(screen);
        let mut left = count.min(allowed / width);
        self.charset_state.rep_cells = self.charset_state.rep_cells.saturating_add(left * width);
        while left > 0 {
            vte::Perform::print(self, c);
            left -= 1;
            // Printable ASCII is already written a row at a time.
            if !c.is_ascii() {
                left -= self.copy_print_across_row(c, left);
            }
        }
    }
}

/// The state ED / EL / ECH (and DECSED / DECSEL) touch: the active screen,
/// the graphics store and event broker the erase handlers take, the SGR
/// pen, the cursor, and the delayed-wrap flag.
struct EraseDispatchCtx<'a> {
    grid: &'a mut Grid,
    graphics_store: &'a mut GraphicsStore,
    events: &'a mut EventBroker,
    attrs: &'a TextAttributes,
    cursor: &'a Cursor,
    pending_wrap: &'a mut bool,
    /// `grid` is the alternate screen's.
    alternate: bool,
    /// The zone `OSC 133;D` closed.
    closed_zone: &'a mut Option<usize>,
    /// The command rows of the primary screen; `None` on the alternate one,
    /// whose erases leave them alone.
    command_history: Option<&'a mut crate::terminal::CommandHistoryState>,
}

/// ED / EL / ECH, or DECSED / DECSEL when the only intermediate is `?`:
/// erase through the grid handler with the SGR pen (its background for
/// BCE and its border id), then apply the xterm wrap-state rules for
/// right-part erases.
fn handle_csi_erase_dispatch(
    ctx: EraseDispatchCtx<'_>,
    action: char,
    params: &Params,
    intermediates: &[u8],
) {
    let EraseDispatchCtx {
        grid,
        graphics_store,
        events,
        attrs,
        cursor,
        pending_wrap,
        alternate,
        closed_zone,
        command_history,
    } = ctx;
    let (bg, border_id) = (attrs.bg, attrs.border_id);
    if intermediates == b"?" && matches!(action, 'J' | 'K') {
        erase::handle_csi_selective_erase(
            grid,
            graphics_store,
            events,
            bg,
            border_id,
            (cursor.col, cursor.row),
            alternate,
            action,
            params,
        );
    } else {
        erase::handle_csi_erase(
            grid,
            graphics_store,
            events,
            bg,
            border_id,
            (cursor.col, cursor.row),
            alternate,
            closed_zone,
            action,
            params,
        );
    }
    if let Some(history) = command_history.filter(|_| action == 'J') {
        match params
            .iter()
            .next()
            .and_then(|p| p.first())
            .copied()
            .unwrap_or(0)
        {
            // ED 0 from home erases the screen too (`clear` under
            // TERM=screen). A shell sends ED 0 after its prompt mark, so the
            // running command and the zones stay.
            0 if (cursor.col, cursor.row) == (0, 0) => {
                history.forget_output_rows_from(grid.screen_top_row(), true)
            }
            2 => history.forget_output_rows_from(grid.screen_top_row(), false),
            _ => {}
        }
    }
    // xterm parity: a right-part erase kills the wrap state.
    // ClearRight (EL 0, and ECH which routes through it) ends
    // with LineClrWrapped + ResetWrap — "with the right part
    // cleared, we can't be wrapping"; ClearLine (EL 2) resets
    // the pending wrap; ClearLeft (EL 1) clears neither.
    // ED 0 and 2 erase the right part too; ED 1 keeps the wrap, as EL 1 does.
    let right_erase = match action {
        'X' => Some(true),
        'J' => match params
            .iter()
            .next()
            .and_then(|p| p.first())
            .copied()
            .unwrap_or(0)
        {
            0 => Some(true),
            2 => Some(false),
            _ => None,
        },
        'K' => match params
            .iter()
            .next()
            .and_then(|p| p.first())
            .copied()
            .unwrap_or(0)
        {
            0 => Some(true),
            2 => Some(false),
            _ => None,
        },
        _ => None,
    };
    if let Some(clear_row_flag) = right_erase {
        *pending_wrap = false;
        if clear_row_flag {
            grid.set_line_wrapped(cursor.row, false);
        }
    }
}

/// The `CSI # P/Q/R` color-stack sequences; anything without the `#`
/// intermediate is unsupported.
fn handle_csi_color_stack(
    theme: &mut ColorThemeState,
    response: &mut Vec<u8>,
    action: char,
    params: &Params,
    intermediates: &[u8],
) {
    if !intermediates.contains(&b'#') {
        log_unsupported_csi(action);
        return;
    }
    match action {
        'P' => color_stack::handle_xtpushcolors(theme, params),
        'Q' => color_stack::handle_xtpopcolors(theme, params),
        _ => color_stack::handle_xtreportcolors(theme, response),
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod count_param_tests {
    use super::count_param;

    /// The first CSI's params, through a real vte parse.
    fn first_param_count(seq: &[u8]) -> usize {
        struct Capture(Option<usize>);
        impl vte::Perform for Capture {
            fn csi_dispatch(&mut self, params: &vte::Params, _: &[u8], _: bool, _: char) {
                self.0.get_or_insert(count_param(params));
            }
        }
        let mut capture = Capture(None);
        vte::Parser::new().advance(&mut capture, seq);
        capture.0.expect("a CSI dispatched")
    }

    #[test]
    fn zero_and_missing_mean_one() {
        assert_eq!(first_param_count(b"\x1b[0A"), 1, "param 0");
        assert_eq!(first_param_count(b"\x1b[A"), 1, "missing param");
        assert_eq!(first_param_count(b"\x1b[5A"), 5, "param 5");
    }
}
