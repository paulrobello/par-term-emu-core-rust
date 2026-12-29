//! What par-mux writes to a user's terminal to take back the modes a
//! pane's bytes turned on there: passthrough attach and the raw pane stream.

/// Kitty keyboard flags: pop everything, then clear what was set without a
/// push. Never a bare `CSI u`, which restores the cursor.
const KEYBOARD_OFF: &[u8] = b"\x1b[<99u\x1b[=0u";

/// Puts back the palette, the default and cursor colors and the pointer
/// shape, and closes an open hyperlink. A replay restores none of the colors
/// or the pointer shape, and ends inside the link the pane still has open.
pub(crate) const PANE_LOOKS_OFF: &[u8] =
    b"\x1b]104\x07\x1b]110\x07\x1b]111\x07\x1b]112\x07\x1b]22;text\x1b\\\x1b]8;;\x1b\\";

/// Saves the host's window and icon titles, and puts them back.
pub(crate) const TITLE_SAVE: &[u8] = b"\x1b[22;0t";
pub(crate) const TITLE_RESTORE: &[u8] = b"\x1b[23;0t";

/// The modes a replay does not carry, turned off on the showing screen.
fn process_modes_off() -> Vec<u8> {
    // `CSI > 4 m` puts modifyOtherKeys at the host's initial value. A reset
    // follows it that ends in `CSI 0 m`, for a host that reads it as
    // underline.
    let mut out = b"\x1b[?2026l".to_vec();
    out.extend_from_slice(KEYBOARD_OFF);
    // Reverse video (?5) is off by default on every host. Reverse wraparound
    // (?45) and backarrow (?67) are left alone, as alternate scroll is: each
    // default is the user's own terminal setting.
    out.extend_from_slice(b"\x1b[>4m\x1b[?5l\x1b[?1016l\x1b[?2048l\x1b[?2031l");
    out
}

/// What passthrough mode writes once the shown process is gone, leaving its
/// screen up. Each screen has its own keyboard stack, so under the alternate
/// screen the main one is visited too; mode 47 switches without clearing.
#[cfg(feature = "attach")]
pub(crate) fn dead_process_reset(alt_screen: bool) -> Vec<u8> {
    let mut out = process_modes_off();
    out.extend_from_slice(b"\x1b[0m");
    out.extend_from_slice(PANE_LOOKS_OFF);
    if alt_screen {
        out.extend_from_slice(b"\x1b[?47l");
        out.extend_from_slice(KEYBOARD_OFF);
        out.extend_from_slice(b"\x1b[?47h");
    }
    out
}

/// A pane replay minus the history it opens with: history lines from the
/// home position, then a push off the bottom row and an erase (the shape
/// `export_screen_restore_sequence` writes). Any other shape is returned
/// whole, so nothing is dropped on a guess.
#[cfg(feature = "attach")]
pub(crate) fn without_history(replay: &str) -> &str {
    // The control client strips a line's trailing CR, so a blank oldest
    // line leaves a bare LF behind the home.
    if !replay.starts_with("\x1b[H\r") && !replay.starts_with("\x1b[H\n") {
        return replay;
    }
    // History rows hold styling only, so the first `CSI n;1H` is the push.
    for (at, _) in replay.match_indices(";1H\n") {
        let before = replay[..at].trim_end_matches(|c: char| c.is_ascii_digit());
        if before.len() < at && before.ends_with("\x1b[") {
            let screen = replay[at + 3..].trim_start_matches('\n');
            // The push ends by erasing what it left, for a target of
            // another size; without the push that erase goes too.
            return screen.strip_prefix("\x1b[H\x1b[J").unwrap_or(screen);
        }
    }
    replay
}

/// Host terminal state a pane app (or a killed session) may have left
/// borrowed: scroll region, origin mode, SGR attributes, cursor visibility,
/// autowrap, margins, insert and newline modes, protection and character
/// sets. A DECSTBM sized for a pre-restart screen survives `ESC[2J` and
/// displaces everything later drawn, scrolled, or wrapped inside it, so
/// every clear this client writes is prefixed with the reset.
/// Never `CSI s`: a host without left/right margins reads it as save-cursor.
pub(crate) const HOST_TERMINAL_RESET: &[u8] =
    b"\x1b[?69l\x1b[r\x1b[?6l\x1b[0m\x1b[?25h\x1b[?7h\x1b[4l\x1b[20l\x1b[0\"q\x1b(B\x1b)B\x0f";

/// What passthrough mode writes to the host before a replay and on exit,
/// where the pane's own bytes reach the host: [`HOST_TERMINAL_RESET`] plus
/// the screen and input modes the render client owns and so must keep.
/// `reset_tabs` puts a tab stop every eight of the host's `cols`.
pub(crate) fn passthrough_host_reset(cols: u16, reset_tabs: bool) -> Vec<u8> {
    // Leaving the alternate screen restores a saved cursor, pen, character
    // set and origin mode, so it goes before their resets.
    let mut out = b"\x1b[?1049l".to_vec();
    out.extend_from_slice(HOST_TERMINAL_RESET);
    out.extend_from_slice(
        b"\x1b[?1l\x1b>\x1b[?2004l\x1b[?2032l\x1b[?1004l\x1b[?9l\x1b[?1000l\x1b[?1002l\x1b[?1003l\
          \x1b[?1005l\x1b[?1006l\x1b[?1015l\x1b[0 q",
    );
    if reset_tabs {
        out.extend_from_slice(b"\x1b[3g");
        for col in (0..cols).step_by(8) {
            out.extend_from_slice(format!("\x1b[{}G\x1bH", col + 1).as_bytes());
        }
        out.push(b'\r');
    }
    out
}

/// What passthrough mode writes to the host when it leaves:
/// [`passthrough_host_reset`] plus the modes a replay does not carry, which
/// stay on across a redraw of the same pane (a switch to another pane takes
/// them back itself). Alternate
/// scroll (1007) is left alone: its default is the host's own setting and
/// cannot be read back.
pub(crate) fn passthrough_exit_reset(cols: u16, reset_tabs: bool) -> Vec<u8> {
    let mut out = process_modes_off();
    out.extend_from_slice(PANE_LOOKS_OFF);
    out.extend_from_slice(&passthrough_host_reset(cols, reset_tabs));
    out.extend_from_slice(KEYBOARD_OFF);
    out
}
