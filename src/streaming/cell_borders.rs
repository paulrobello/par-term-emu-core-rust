//! Cell border side channel: read a session terminal's border state as the
//! wire update a client draws from.
//!
//! The server owns the exact per-cell border state, so it sends state, not
//! bytes: a client cannot track the `cell-border` pen through xterm.js. The
//! snapshot carries the border table and every bordered screen and
//! scrollback row; a row update carries the rows an Output frame changed
//! (and, because a cell's geometry depends on its neighbours, the rows
//! above and below), each as a whole replacement of that row's borders.
//!
//! Rows are viewport-relative and signed like the wire's `CellBorderRow`: a
//! screen row `0..=rows-1` reads the active grid, a negative row `-k` the
//! main grid's scrollback line `k` above the screen.

use crate::cell_borders::{BorderSet, BorderStore};
use crate::streaming::protocol::{
    BorderColorInfo, BorderRow, BorderRun, BorderSetEntry, BorderSetInfo, BorderStrokeInfo,
    CellBorderUpdate,
};
use crate::terminal::Terminal;
use std::collections::{BTreeSet, HashMap};

/// The wire colour of a core border colour.
pub(crate) fn color_info(color: crate::cell_borders::BorderColor) -> BorderColorInfo {
    use crate::cell_borders::BorderColor;
    match color {
        BorderColor::DefaultFg => BorderColorInfo::DEFAULT_FG,
        BorderColor::Rgb(value) => BorderColorInfo::rgb(value),
        BorderColor::Palette(index) => BorderColorInfo::palette(index),
    }
}

/// The wire stroke of a core stroke.
pub(crate) fn stroke_info(stroke: crate::cell_borders::BorderStroke) -> BorderStrokeInfo {
    use crate::cell_borders::BorderStyle;
    BorderStrokeInfo {
        width: u16::from(stroke.width),
        color: color_info(stroke.color),
        centered: stroke.centered,
        above: stroke.above,
        priority: u16::from(stroke.priority),
        style: match stroke.style {
            BorderStyle::Solid => "solid",
            BorderStyle::Double => "double",
            BorderStyle::Dashed => "dashed",
            BorderStyle::Dotted => "dotted",
        }
        .to_string(),
    }
}

/// The wire set of a core set; the outside colour is `None` when the arcs
/// leave the cell background alone.
pub(crate) fn set_info(set: BorderSet) -> BorderSetInfo {
    use crate::cell_borders::BorderOutside;
    BorderSetInfo {
        strokes: set.strokes.iter().map(|s| stroke_info(*s)).collect(),
        joints: u16::from(set.joints.bits()),
        outside: match set.outside {
            BorderOutside::None => None,
            BorderOutside::Rgb(value) => Some(BorderColorInfo::rgb(value)),
            BorderOutside::Palette(index) => Some(BorderColorInfo::palette(index)),
            BorderOutside::DefaultBg => Some(BorderColorInfo {
                kind: "default_bg".to_string(),
                value: 0,
            }),
        },
        radius: set.radius,
    }
}

/// A table entry for `id` as the store holds it.
pub(crate) fn set_entry(store: &BorderStore, id: u32) -> BorderSetEntry {
    BorderSetEntry {
        id,
        set: set_info(store.get(id)),
    }
}

/// Whether the terminal may hold a border anywhere: its table is not empty.
/// A cell refers to a set by id, so an empty table means no cell is
/// bordered and nothing can change that until a set is interned.
pub(crate) fn holds_borders(terminal: &Terminal) -> bool {
    !terminal.border_store().is_empty()
}

/// `cells`' bordered cells as runs of one set, ascending by column.
fn runs(cells: &[crate::cell::Cell]) -> Vec<BorderRun> {
    let mut runs: Vec<BorderRun> = Vec::new();
    for (col, cell) in cells.iter().enumerate() {
        let set = cell.border_id();
        if set == 0 {
            continue;
        }
        match runs.last_mut() {
            // A wide character's two halves hold masked variants of one
            // set, two different ids: the run ends at the base cell.
            Some(run) if run.set == set && run.col + run.len == col as u32 => run.len += 1,
            _ => runs.push(BorderRun {
                col: col as u32,
                len: 1,
                set,
            }),
        }
    }
    runs
}

/// One row's cells: a screen row of the active grid, or (negative) a
/// scrollback line of the main grid, `-k` being the line `k` above the
/// screen. `None` when the row does not exist.
fn row_cells(terminal: &Terminal, row: i32) -> Option<&[crate::cell::Cell]> {
    if row >= 0 {
        return terminal.active_grid().row(row as usize);
    }
    let grid = terminal.grid();
    let index = grid.scrollback_len() as i64 + i64::from(row);
    if index < 0 {
        return None;
    }
    grid.scrollback_line(index as usize)
}

/// The borders of `rows` (any order, any sign), ascending by row number,
/// every requested row that exists included even when it has no borders.
pub(crate) fn border_rows(
    terminal: &Terminal,
    rows: impl IntoIterator<Item = i32>,
) -> Vec<BorderRow> {
    let mut rows: Vec<i32> = rows.into_iter().collect();
    rows.sort_unstable();
    rows.dedup();
    rows.into_iter()
        .filter_map(|row| {
            let cells = row_cells(terminal, row)?;
            Some(BorderRow {
                row,
                runs: runs(cells),
            })
        })
        .collect()
}

/// The rows a set of damaged screen rows puts in play: each damaged row,
/// the row above and the row below (a cell's arcs and joins read its
/// neighbours), the row above row 0 being scrollback line `-1`.
pub(crate) fn neighbour_rows(dirty: impl IntoIterator<Item = usize>, rows: usize) -> BTreeSet<i32> {
    let mut out = BTreeSet::new();
    for row in dirty {
        if row >= rows {
            continue;
        }
        let row = row as i32;
        out.insert(row - 1);
        out.insert(row);
        if row + 1 < rows as i32 {
            out.insert(row + 1);
        }
    }
    out
}

/// The snapshot: the whole border table and every bordered screen row of
/// the active grid, then every bordered scrollback row of the main grid.
pub(crate) fn snapshot(terminal: &Terminal) -> CellBorderUpdate {
    let store = terminal.border_store();
    let sets: Vec<BorderSetEntry> = (1..=store.len() as u32)
        .map(|id| set_entry(store, id))
        .collect();
    let grid_rows = terminal.active_grid().rows();
    let history = terminal.grid().scrollback_len();
    let candidates = -(history as i32)..grid_rows as i32;
    let rows: Vec<BorderRow> = border_rows(terminal, candidates)
        .into_iter()
        .filter(|row| !row.runs.is_empty())
        .collect();
    CellBorderUpdate { sets, rows }
}

/// The table entries a viewer needs to read `rows`: every id the rows refer
/// to whose current set is not the one the update stream last defined, or
/// was never defined at all. `known` is updated in place.
pub(crate) fn define_sets(
    terminal: &Terminal,
    rows: &[BorderRow],
    known: &mut HashMap<u32, BorderSet>,
) -> Vec<BorderSetEntry> {
    let store = terminal.border_store();
    let mut out: Vec<BorderSetEntry> = Vec::new();
    for id in rows
        .iter()
        .flat_map(|row| row.runs.iter())
        .map(|run| run.set)
        .collect::<BTreeSet<u32>>()
    {
        let current = store.get(id);
        if known.get(&id) != Some(&current) {
            known.insert(id, current);
            out.push(BorderSetEntry {
                id,
                set: set_info(current),
            });
        }
    }
    out
}

/// Per-session memory of what the update stream has told viewers: the
/// damage generation consumed, the border sets the stream defined, and the
/// rows it last described as bordered (so a row that loses its last border
/// is sent again, empty).
#[derive(Debug, Default)]
pub(crate) struct BorderStream {
    /// The terminal damage generation consumed by the last update.
    damage_generation: u64,
    /// The sets the update stream defined, by id.
    known: HashMap<u32, BorderSet>,
    /// The rows the stream last described as bordered.
    bordered: BTreeSet<i32>,
}

impl BorderStream {
    /// Replace the viewer's entire border state, including the delta baseline.
    #[cfg(feature = "mux")]
    pub(crate) fn replace(&mut self, terminal: &Terminal) -> CellBorderUpdate {
        let update = if holds_borders(terminal) {
            snapshot(terminal)
        } else {
            CellBorderUpdate {
                sets: Vec::new(),
                rows: Vec::new(),
            }
        };
        self.damage_generation = terminal.damage_generation();
        self.bordered = update.rows.iter().map(|row| row.row).collect();
        self.known = update
            .sets
            .iter()
            .map(|entry| (entry.id, terminal.border_store().get(entry.id)))
            .collect();
        update
    }

    /// The row update for the screen rows damaged since the last call,
    /// following the Output frame that carried those changes. `None` when
    /// the session holds no borders or nothing changed.
    pub(crate) fn update(&mut self, terminal: &Terminal) -> Option<CellBorderUpdate> {
        let generation = terminal.damage_generation();
        let rows_count = terminal.active_grid().rows();
        let dirty: Vec<usize> = terminal.dirty_rows_since(self.damage_generation).collect();
        self.damage_generation = generation;
        if !holds_borders(terminal) {
            return None;
        }
        let damaged = neighbour_rows(dirty, rows_count);
        let mut candidates = damaged.clone();
        candidates.extend(self.bordered.iter().copied());
        let rows: Vec<BorderRow> = border_rows(terminal, candidates)
            .into_iter()
            .filter(|row| {
                let bordered = !row.runs.is_empty();
                let was = self.bordered.contains(&row.row);
                if bordered {
                    self.bordered.insert(row.row);
                } else {
                    self.bordered.remove(&row.row);
                }
                // A damaged row is sent when it holds borders or just lost
                // its last one (empty, so its client clears it); a row that
                // is not damaged and still bordered is unchanged.
                (damaged.contains(&row.row) && (bordered || was)) || (was && !bordered)
            })
            .collect();
        if rows.is_empty() {
            return None;
        }
        let sets = define_sets(terminal, &rows, &mut self.known);
        Some(CellBorderUpdate { sets, rows })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::streaming::protocol::BORDER_SEGMENT_COUNT;
    use std::collections::BTreeMap;

    /// Rows as `(row, [(col, len, set)])`, the shape the assertions spell.
    type RowRuns = Vec<(i32, Vec<(u32, u32, u32)>)>;

    fn bordered(cols: usize, rows: usize) -> Terminal {
        let mut terminal = Terminal::new(cols, rows);
        terminal.set_cell_border_features(Some(crate::cell_borders::CellBorderFeatures::ALL));
        terminal
    }

    fn id(terminal: &Terminal, col: usize, row: usize) -> u32 {
        terminal.active_grid().get(col, row).unwrap().border_id()
    }

    fn outline_top(terminal: &mut Terminal, row: usize, col: usize, cols: usize) {
        terminal.process(
            format!(
                "\x1b[{};{}H\x1bP1+bcell-border;set;3;16;80c5b7;0;1;1;{cols}\x1b\\",
                row + 1,
                col + 1
            )
            .as_bytes(),
        );
    }

    #[test]
    fn set_info_mirrors_every_core_field() {
        use crate::cell_borders::{
            BorderColor, BorderJoints, BorderOutside, BorderSegments, BorderStroke, BorderStyle,
        };
        let mut set = BorderSet::EMPTY;
        set.set_stroke(
            BorderSegments::TOP,
            BorderStroke {
                width: 32,
                color: BorderColor::Rgb(0x80_c5b7),
                centered: true,
                above: false,
                priority: 3,
                style: BorderStyle::Double,
            },
        );
        set.set_stroke(
            BorderSegments::H_LEFT,
            BorderStroke {
                width: 4,
                color: BorderColor::Palette(7),
                above: true,
                style: BorderStyle::Dotted,
                ..BorderStroke::EMPTY
            },
        );
        set.joints = BorderJoints::CORNER_TOP_LEFT | BorderJoints::CENTER_BOTTOM_RIGHT;
        set.outside = BorderOutside::Palette(9);
        set.radius = 96;

        let info = set_info(set);
        assert_eq!(info.strokes.len(), BORDER_SEGMENT_COUNT);
        let top = &info.strokes[0];
        assert_eq!(
            (
                top.width,
                top.centered,
                top.above,
                top.priority,
                top.style.as_str()
            ),
            (32, true, false, 3, "double")
        );
        assert_eq!(top.color, BorderColorInfo::rgb(0x80_c5b7));
        assert_eq!(info.strokes[0], info.strokes[1], "TOP set both halves");
        let h_left = &info.strokes[8];
        assert_eq!(
            (
                h_left.width,
                h_left.centered,
                h_left.above,
                h_left.style.as_str()
            ),
            (4, false, true, "dotted")
        );
        assert_eq!(h_left.color, BorderColorInfo::palette(7));
        assert_eq!(info.strokes[2].width, 0, "an absent segment stays absent");
        assert_eq!(info.joints, 1 | 32);
        assert_eq!(info.outside, Some(BorderColorInfo::palette(9)));
        assert_eq!(info.radius, 96);
        assert!(!info.is_empty());

        let bare = set_info(BorderSet::EMPTY);
        assert!(bare.is_empty());
        assert_eq!(bare.strokes.len(), BORDER_SEGMENT_COUNT);
        assert_eq!(bare.outside, None);
    }

    #[test]
    fn snapshot_carries_the_table_the_screen_and_the_scrollback() {
        let mut terminal = bordered(10, 4);
        outline_top(&mut terminal, 3, 2, 3);
        outline_top(&mut terminal, 1, 0, 10);
        // Two line feeds from the bottom row scroll screen rows 0 and 1
        // above the screen: the full-width top edge (old row 1) is the
        // scrollback line directly above the screen, the box (old row 3)
        // is now screen row 1.
        terminal.process(b"\x1b[4;1H\n\n");
        assert_eq!(terminal.grid().scrollback_len(), 2);
        let box_id = id(&terminal, 2, 1);
        assert_ne!(box_id, 0);

        let snap = snapshot(&terminal);
        assert_eq!(
            snap.sets.iter().map(|e| e.id).collect::<Vec<_>>(),
            (1..=terminal.border_store().len() as u32).collect::<Vec<_>>(),
            "the whole table, in id order"
        );
        assert_eq!(snap.sets[0], set_entry(terminal.border_store(), 1));
        let rows: RowRuns = snap
            .rows
            .iter()
            .map(|r| {
                (
                    r.row,
                    r.runs
                        .iter()
                        .map(|run| (run.col, run.len, run.set))
                        .collect(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            vec![(-1, vec![(0, 10, 1)]), (1, vec![(2, 3, box_id)])],
            "bordered rows only, ascending, scrollback negative"
        );
    }

    #[test]
    fn snapshot_is_empty_for_a_session_without_borders() {
        let terminal = Terminal::new(10, 4);
        assert!(!holds_borders(&terminal));
        assert_eq!(snapshot(&terminal), CellBorderUpdate::default());
        assert!(update(&mut BorderStream::default(), &terminal).is_none());
    }

    fn update(stream: &mut BorderStream, terminal: &Terminal) -> Option<CellBorderUpdate> {
        stream.update(terminal)
    }

    fn runs_of(update: &CellBorderUpdate) -> RowRuns {
        update
            .rows
            .iter()
            .map(|r| {
                (
                    r.row,
                    r.runs
                        .iter()
                        .map(|run| (run.col, run.len, run.set))
                        .collect(),
                )
            })
            .collect()
    }

    type Grid = BTreeMap<i32, BTreeMap<u32, u32>>;

    fn grid_of(rows: &[BorderRow]) -> Grid {
        let mut grid = Grid::new();
        for row in rows {
            for run in &row.runs {
                for col in run.col..run.col + run.len {
                    grid.entry(row.row).or_default().insert(col, run.set);
                }
            }
        }
        grid
    }

    /// A bordered session's row updates, applied to an empty grid in
    /// arrival order (each row a whole replacement), equal the snapshot
    /// taken afterwards.
    #[test]
    fn row_updates_applied_to_an_empty_grid_equal_the_snapshot() {
        let mut terminal = bordered(12, 5);
        let mut stream = BorderStream::default();
        let mut applied = Grid::new();
        let mut defined: std::collections::BTreeSet<u32> = Default::default();

        let script: [&[u8]; 7] = [
            b"\x1b[1;1H\x1bP1+bcell-border;set;3;16;80c5b7;0;1;1;10\x1b\\",
            b"\x1b[2;1H\x1bP1+bcell-border;set;192;16;p3;1;0;4;1\x1b\\",
            b"\x1b[2;10H\x1bP1+bcell-border;set;12;16;p3;1;0;4;1\x1b\\",
            b"\x1b[5;1H\x1bP1+bcell-border;set;48;16;fg;0;0;1;10\x1b\\",
            b"\x1b[1;1H\x1bP1+bcell-border;round;1;1;1;outside=default\x1b\\\x1b[1;10H\x1bP1+bcell-border;round;2;1;1\x1b\\",
            b"\x1b[3;1H\x1bP1+bcell-border;set;4095;8;fg;0;0;1;3\x1b\\",
            b"\x1b[4;1HHello\r\nworld\x1b[3;2H\x1bP1+bcell-border;clear;4095;1;2\x1b\\",
        ];
        for step in script {
            terminal.process(step);
            let frame = update(&mut stream, &terminal).expect("a bordered session sends an update");
            defined.extend(frame.sets.iter().map(|e| e.id));
            for row in &frame.rows {
                match row.runs.is_empty() {
                    true => {
                        applied.remove(&row.row);
                    }
                    false => {
                        applied.remove(&row.row);
                        applied.extend(grid_of(std::slice::from_ref(row)));
                    }
                }
                for run in &row.runs {
                    assert!(
                        defined.contains(&run.set),
                        "set {} defined before use",
                        run.set
                    );
                }
            }
        }

        let snap = snapshot(&terminal);
        assert_eq!(
            applied,
            grid_of(&snap.rows),
            "the updates converge on the snapshot"
        );
        assert!(!snap.rows.is_empty());
    }

    #[test]
    fn update_lists_the_damaged_rows_and_their_neighbours_and_clears_emptied_rows() {
        let mut terminal = bordered(8, 4);
        let mut stream = BorderStream::default();
        assert!(
            update(&mut stream, &terminal).is_none(),
            "no borders yet: nothing"
        );

        // Row 1 only: the frame names rows 0, 1 and 2 (neighbours), and
        // lists row 1 as bordered; rows 0 and 2 have no borders and were
        // never bordered, so they are not sent.
        outline_top(&mut terminal, 1, 2, 3);
        let frame = update(&mut stream, &terminal).unwrap();
        assert_eq!(runs_of(&frame), vec![(1, vec![(2, 3, 1)])]);
        assert_eq!(frame.sets, vec![set_entry(terminal.border_store(), 1)]);
        assert!(
            update(&mut stream, &terminal).is_none(),
            "no damage: nothing"
        );

        // Writing text into the middle of the bordered row does not change
        // its borders: the row is re-read and comes back unchanged.
        terminal.process(b"\x1b[1;3Hx");
        let frame = update(&mut stream, &terminal).unwrap();
        assert_eq!(runs_of(&frame), vec![(1, vec![(2, 3, 1)])]);
        assert!(
            frame.sets.is_empty(),
            "a set the stream defined is not sent again"
        );

        // Clearing the whole row sends it back with no runs.
        terminal.process(b"\x1b[2;1H\x1bP1+bcell-border;clear;4095;1;8\x1b\\");
        let frame = update(&mut stream, &terminal).unwrap();
        assert_eq!(runs_of(&frame), vec![(1, vec![])]);

        // A bordered row keeps its borders as the screen scrolls it into
        // scrollback, and damage in row 0 reaches scrollback line -1.
        let mut stream = BorderStream::default();
        terminal.process(b"\x1b[1;1H\x1bP1+bcell-border;set;4095;16;fg;1;0;1;8\x1b\\");
        let top = id(&terminal, 0, 0);
        assert_ne!(top, 0);
        update(&mut stream, &terminal).unwrap();
        terminal.process(b"\x1b[4;1H\n");
        terminal.process(b"\x1b[1;1H\x1bP1+bcell-border;clear;4095;1;8\x1b\\");
        let frame = update(&mut stream, &terminal).unwrap();
        assert_eq!(
            runs_of(&frame),
            vec![(-1, vec![(0, 8, top)]), (0, vec![])],
            "the scrolled-off line is re-read, and the new row 0 clears"
        );
    }

    #[test]
    fn a_redefined_id_is_sent_again() {
        let mut terminal = bordered(8, 4);
        let mut stream = BorderStream::default();
        outline_top(&mut terminal, 1, 0, 8);
        update(&mut stream, &terminal).unwrap();
        // The stream's idea of id 1 is now wrong (as after a table sweep).
        stream.known.insert(1, BorderSet::EMPTY);
        terminal.process(b"\x1b[2;1Hy");
        let frame = update(&mut stream, &terminal).unwrap();
        assert_eq!(frame.sets, vec![set_entry(terminal.border_store(), 1)]);
    }

    #[test]
    fn neighbour_rows_span_above_below_and_into_scrollback() {
        let rows = neighbour_rows([0, 3], 5);
        assert_eq!(
            rows.into_iter().collect::<Vec<_>>(),
            vec![-1, 0, 1, 2, 3, 4]
        );
        assert_eq!(
            neighbour_rows([4], 5).into_iter().collect::<Vec<_>>(),
            vec![3, 4],
            "no row past the bottom"
        );
        assert!(neighbour_rows([], 5).is_empty());
    }
}
