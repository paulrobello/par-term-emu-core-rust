//! Cell border pen API (ARC-003): the store readout and
//! [`Terminal::apply_cell_border`], the one entry point pen commands go
//! through.
//!
//! The pen itself is `TextAttributes::border_id`; every write, erase, edit
//! and scroll path reads it where it builds or blanks a cell. The
//! capability reply and the rectangle commands are separate concerns and
//! are accepted and ignored here.

use super::Terminal;
use crate::cell_borders::{BorderSet, BorderStore, BorderStoreError, CellBorderCommand};

impl Terminal {
    /// The terminal's table of interned border sets. A cell's or the pen's
    /// border id indexes it; 0 is no borders.
    pub fn border_store(&self) -> &BorderStore {
        &self.borders.store
    }

    /// The current border pen: the set every cell the terminal writes or
    /// blanks from now on takes a copy of.
    pub fn border_pen(&self) -> BorderSet {
        self.borders.store.get(self.attrs.border_id)
    }

    /// Apply one parsed cell-border command to the pen.
    ///
    /// A `Pen` command changes the set the pen holds and interns the result.
    /// `Query` and `Paint` return `Ok(())` and change nothing. When the
    /// table is full and the command needs a new set, the error is returned
    /// and the pen is unchanged. The two masked variants a wide character
    /// prints with are interned before the pen is committed, so a pen is
    /// only ever committed with every set a printed character will store.
    pub fn apply_cell_border(
        &mut self,
        command: &CellBorderCommand,
    ) -> Result<(), BorderStoreError> {
        if let CellBorderCommand::Pen(change) = command {
            let next = self.borders.store.apply(self.attrs.border_id, *change)?;
            self.borders.ensure_wide_variants(next)?;
            self.attrs.border_id = next;
        }
        Ok(())
    }

    /// The `(base, spacer)` border ids a wide character printed with the
    /// current pen stores on its two cells.
    pub(crate) fn pen_wide_pair(&mut self) -> (u32, u32) {
        self.borders.wide_variants(self.attrs.border_id)
    }
}
