//! Kitty keyboard protocol flags and modifyOtherKeys mode (ARC-003).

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

    /// Push keyboard flags to stack
    pub fn push_keyboard_flags(&mut self, flags: u16) {
        self.keyboard_state
            .keyboard_stack
            .push(self.keyboard_state.keyboard_flags);
        self.keyboard_state.keyboard_flags = flags;
    }

    /// Pop keyboard flags from stack
    pub fn pop_keyboard_flags(&mut self, count: usize) {
        for _ in 0..count {
            if let Some(flags) = self.keyboard_state.keyboard_stack.pop() {
                self.keyboard_state.keyboard_flags = flags;
            }
        }
    }

    /// Set Kitty keyboard protocol flags (for testing/direct control)
    pub fn set_keyboard_flags(&mut self, flags: u16) {
        self.keyboard_state.keyboard_flags = flags;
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
    use super::keyboard_push_sequences;
    use crate::terminal::Terminal;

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
