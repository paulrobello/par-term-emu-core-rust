//! Cell border API (ARC-003): the store readout, the two enablement
//! switches, and [`Terminal::apply_cell_border`], the one entry point pen
//! and rectangle commands go through.
//!
//! The pen itself is `TextAttributes::border_id`; every write, erase, edit
//! and scroll path reads it where it builds or blanks a cell. The wire
//! protocol reaches this module through `sequences/dcs`, which discards
//! every command while [`Terminal::cell_borders_enabled`] is false.

use super::Terminal;
use crate::cell_borders::{
    BorderChange, BorderSet, BorderStore, BorderStoreError, CellBorderCommand, CellBorderFeatures,
};
use crate::grid::Grid;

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

    /// Whether `cell-border` commands in the byte stream are applied. Off by
    /// default; see [`Self::set_cell_borders`].
    pub fn cell_borders_enabled(&self) -> bool {
        self.borders.enabled
    }

    /// The feature list the capability query (`DCS 1 + b cell-border;q`) is
    /// answered with, or `None` when the query is never answered.
    pub fn cell_border_features(&self) -> Option<CellBorderFeatures> {
        self.borders.features
    }

    /// Choose whether `DCS 1 + b cell-border` commands in the byte stream are
    /// applied.
    ///
    /// Off (the default), every such sequence is discarded as an unknown DCS
    /// and the capability query is never answered, so applications fall back
    /// to box-drawing characters. The library cannot know what its embedder
    /// draws, so each embedder turns on what it can honour. On, `pen` and the
    /// rectangle commands change the pen and the screen; the query is
    /// answered only once a feature list is set with
    /// [`Self::set_cell_border_features`].
    ///
    /// This is host configuration, not state learned from the stream: it
    /// survives RIS and a snapshot restore and is not part of the replay
    /// snapshot. Turning it off leaves the table, the pen and every border
    /// already on a cell as they are, and only stops the stream from changing
    /// them. [`Self::apply_cell_border`] is not gated on it.
    pub fn set_cell_borders(&mut self, enabled: bool) {
        self.borders.enabled = enabled;
    }

    /// Set the feature list the capability query is answered with.
    ///
    /// `Some(features)` also enables the protocol, as
    /// [`Self::set_cell_borders`] with `true`, because a terminal that
    /// advertises borders must store them, and makes `cell-border;q` answer
    /// `cell-border;ok;1;features` with exactly those features, in the
    /// [`Display`](CellBorderFeatures) order. `None` stops answering and
    /// leaves storing as it was. Advertise only what the active renderer can
    /// draw: a feature announced and not drawn is silent layout loss for the
    /// application. Like the switch, this is host configuration.
    pub fn set_cell_border_features(&mut self, features: Option<CellBorderFeatures>) {
        self.borders.features = features;
        if features.is_some() {
            self.borders.enabled = true;
        }
    }

    /// Apply one parsed cell-border command.
    ///
    /// A `Pen` command changes the set the pen holds and interns the result.
    /// A `Paint` command changes every cell of the rectangle that is `rows`
    /// tall and `cols` wide from the cursor on the active grid, clipped to
    /// the screen (scroll margins do not clip it), addressing physical cells,
    /// both halves of a wide character included; the cursor and the pen do
    /// not move. A `Query` returns `Ok(())` and changes nothing: the reply is
    /// written by the DCS handler from the configured feature list.
    ///
    /// When the table is full and a command needs a new set, the ids that
    /// no cell, pen or saved pen references any more are swept first, the
    /// table is compacted and every holder is rewritten, and the command is
    /// retried once. Sweeps are limited to one per parse pass and one per
    /// second, so a command that arrives too soon, or one whose table holds
    /// no dead set, is refused: a pen command then leaves the pen unchanged
    /// and interns nothing, and a rectangle stops at the cell that was
    /// refused, so the cells before it changed and the rest did not. The two
    /// masked variants a wide character prints with are interned together
    /// with the pen, so a pen is only ever committed with every set a
    /// printed character will store.
    ///
    /// Not gated on [`Self::set_cell_borders`]: that switch decides what the
    /// byte stream may do, and an embedder calling this directly is making
    /// its own choice.
    pub fn apply_cell_border(
        &mut self,
        command: &CellBorderCommand,
    ) -> Result<(), BorderStoreError> {
        match command {
            CellBorderCommand::Pen(change) => {
                let next = self.intern_border_pen(*change)?;
                self.attrs.border_id = next;
                Ok(())
            }
            CellBorderCommand::Paint { change, rows, cols } => {
                self.paint_cell_border_rectangle(*change, *rows, *cols)
            }
            CellBorderCommand::Query => Ok(()),
        }
    }

    /// [`Terminal::apply_cell_border`] for a rectangle command: apply
    /// `change` to each cell of the rectangle from the cursor and intern the
    /// result per cell. The first cell whose result cannot be interned ends
    /// the sweep, and its error is returned.
    ///
    /// When that refusal is a full table, the dead ids are swept
    /// ([`Terminal::reclaim_borders`]) and the rectangle is painted again. A
    /// change is idempotent, so the cells the first pass already painted come
    /// out the same, and a sweep that freed nothing refuses at the same cell.
    fn paint_cell_border_rectangle(
        &mut self,
        change: BorderChange,
        rows: u16,
        cols: u16,
    ) -> Result<(), BorderStoreError> {
        match self.paint_rectangle_once(change, rows, cols) {
            Err(BorderStoreError::TableFull) => {
                self.reclaim_borders();
                self.paint_rectangle_once(change, rows, cols)
            }
            painted => painted,
        }
    }

    /// One pass of [`Self::paint_cell_border_rectangle`], without the sweep.
    fn paint_rectangle_once(
        &mut self,
        change: BorderChange,
        rows: u16,
        cols: u16,
    ) -> Result<(), BorderStoreError> {
        let (top, left) = (self.cursor.row, self.cursor.col);
        let grid: &mut Grid = if self.alt_screen_active {
            &mut self.alt_grid
        } else {
            &mut self.grid
        };
        let mut refused = None;
        grid.map_border_ids(top, left, rows as usize, cols as usize, |id| {
            match self.borders.store.apply(id, change) {
                Ok(next) => Some(next),
                Err(error) => {
                    refused = Some(error);
                    None
                }
            }
        });
        match refused {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// The `(base, spacer)` border ids a wide character printed with the
    /// current pen stores on its two cells.
    pub(crate) fn pen_wide_pair(&mut self) -> (u32, u32) {
        self.borders.wide_variants(self.attrs.border_id)
    }
}
