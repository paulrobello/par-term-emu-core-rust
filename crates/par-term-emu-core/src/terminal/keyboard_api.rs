//! Kitty keyboard protocol flags and modifyOtherKeys mode (ARC-003).

use super::state::MAX_KEYBOARD_STACK;
use super::Terminal;

impl Terminal {
    /// Process a buffered Sixel command (color, raster, repeat)
    /// Get current Kitty keyboard protocol flags
    pub fn keyboard_flags(&self) -> u16 {
        self.keyboard_state.keyboard_flags
    }

    /// The visible screen's keyboard flag stack, oldest entry first. The
    /// current flags are not an entry.
    pub fn keyboard_stack(&self) -> &[u16] {
        &self.keyboard_state.keyboard_stack
    }

    /// The main screen's flag stack (oldest entry first) and flags while the
    /// alternate screen is shown, which leaving it brings back. `None` on the
    /// main screen, and when the pair is an empty stack and 0.
    pub fn hidden_keyboard_state(&self) -> Option<(&[u16], u16)> {
        let keyboard = &self.keyboard_state;
        let pair = (keyboard.hidden_stack.as_slice(), keyboard.hidden_flags);
        (self.is_alt_screen_active() && (!pair.0.is_empty() || pair.1 != 0)).then_some(pair)
    }

    /// Set the pair [`hidden_keyboard_state`](Self::hidden_keyboard_state)
    /// reads. Does nothing on the main screen. A stack over the limit keeps
    /// its newest entries.
    pub fn set_hidden_keyboard_state(&mut self, stack: &[u16], flags: u16) {
        if !self.is_alt_screen_active() {
            return;
        }
        let newest = &stack[stack.len().saturating_sub(MAX_KEYBOARD_STACK)..];
        self.keyboard_state.hidden_stack = newest.to_vec();
        self.keyboard_state.hidden_flags = flags;
    }

    /// Push keyboard flags to stack. A full stack drops its oldest entry.
    pub fn push_keyboard_flags(&mut self, flags: u16) {
        self.keyboard_state.push_flags(flags);
    }

    /// Pop keyboard flags from stack
    pub fn pop_keyboard_flags(&mut self, count: usize) {
        for _ in 0..count {
            // A pop that finds no entry resets all flags.
            self.keyboard_state.keyboard_flags =
                self.keyboard_state.keyboard_stack.pop().unwrap_or(0);
        }
    }

    /// Set Kitty keyboard protocol flags (for testing/direct control)
    pub fn set_keyboard_flags(&mut self, flags: u16) {
        self.keyboard_state.keyboard_flags = flags;
    }

    /// What the program is answered when it queries the keyboard flags
    /// (`CSI ? u`), for a host that asks without feeding the parser.
    pub fn keyboard_flags_reply(&self) -> String {
        flags_reply(self.keyboard_state.keyboard_flags)
    }

    /// Get modifyOtherKeys mode (XTerm extension)
    /// 0 = disabled, 1 = report modifiers for special keys, 2 = report modifiers for all keys
    pub fn modify_other_keys_mode(&self) -> u8 {
        self.keyboard_state.modify_other_keys_mode
    }

    /// Set modifyOtherKeys mode (for testing/direct control)
    pub fn set_modify_other_keys_mode(&mut self, mode: u8) {
        // Clamp to valid range (0-2)
        self.keyboard_state.modify_other_keys_mode = mode.min(2);
    }
}

/// The Kitty keyboard flags report, `CSI ? flags u`.
pub(crate) fn flags_reply(flags: u16) -> String {
    format!("\x1b[?{flags}u")
}

/// The sequences that rebuild a keyboard flag stack and the current flags on a
/// screen that holds none: `CSI = first u`, then `CSI > n u` for each further
/// entry and for `flags`. An empty `stack` gives `CSI = 0 u`, followed by
/// `CSI > flags u` when `flags` is not 0.
pub fn keyboard_push_sequences(stack: &[u16], flags: u16) -> String {
    let Some((first, rest)) = stack.split_first() else {
        return match flags {
            0 => "\x1b[=0u".to_string(),
            _ => format!("\x1b[=0u\x1b[>{flags}u"),
        };
    };
    let mut out = format!("\x1b[={first}u");
    for entry in rest.iter().chain(std::iter::once(&flags)) {
        out.push_str(&format!("\x1b[>{entry}u"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{keyboard_push_sequences, MAX_KEYBOARD_STACK};
    use crate::terminal::Terminal;

    #[test]
    fn the_hidden_pair_shows_and_is_set_on_the_alternate_screen_only() {
        let mut term = Terminal::new(20, 4);
        term.set_hidden_keyboard_state(&[1], 2);
        term.process(b"\x1b[>5u");
        assert_eq!(term.hidden_keyboard_state(), None, "main screen");
        term.process(b"\x1b[?1049h");
        assert_eq!(term.hidden_keyboard_state(), Some((&[0][..], 5)));
        term.set_hidden_keyboard_state(&[3, 1], 8);
        assert_eq!(term.hidden_keyboard_state(), Some((&[3, 1][..], 8)));
        term.process(b"\x1b[?1049l");
        assert_eq!(
            (term.keyboard_stack(), term.keyboard_flags()),
            (&[3, 1][..], 8)
        );
        term.process(b"\x1b[?1049h");
        term.set_hidden_keyboard_state(&[], 0);
        assert_eq!(term.hidden_keyboard_state(), None, "nothing to name");
        let long: Vec<u16> = (0..MAX_KEYBOARD_STACK as u16 + 2).collect();
        term.set_hidden_keyboard_state(&long, 1);
        let (stack, _) = term.hidden_keyboard_state().expect("a pair");
        assert_eq!((stack.len(), stack[0]), (MAX_KEYBOARD_STACK, 2));
    }

    #[test]
    fn push_sequences_rebuild_stack_and_flags() {
        for (stack, flags) in [
            (&[][..], 0),
            (&[][..], 5),
            (&[0][..], 1),
            (&[3, 1, 8][..], 0),
        ] {
            let mut term = Terminal::new(20, 4);
            term.process(keyboard_push_sequences(stack, flags).as_bytes());
            assert_eq!(term.keyboard_flags(), flags, "{stack:?}");
            // An empty stack with flags leaves the one push over zero.
            let want: &[u16] = match (stack, flags) {
                ([], f) if f != 0 => &[0],
                _ => stack,
            };
            assert_eq!(term.keyboard_stack(), want);
        }
        assert_eq!(keyboard_push_sequences(&[], 0), "\x1b[=0u");
        assert_eq!(
            keyboard_push_sequences(&[3, 1], 8),
            "\x1b[=3u\x1b[>1u\x1b[>8u"
        );
    }
}
