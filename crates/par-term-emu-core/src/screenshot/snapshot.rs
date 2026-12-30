//! Lock-light screenshot rendering (ARC-004 remainder).
//!
//! `render_terminal` reads the grid view, cursor, theme values, and graphics
//! store. Under a shared `Arc<RwLock<Terminal>>` (`PtySession`) running the
//! full render — font shaping, pixel blitting, PNG/JPEG encoding — while
//! holding the read lock stalls the PTY reader's write lock for the whole
//! render. [`Terminal::render_snapshot`] copies that state (graphics pixel
//! buffers are `Arc`-shared), so a caller holds the lock only for the capture
//! and renders from the detached [`TerminalRenderSnapshot`].

#[cfg(test)]
use super::with_border_ids;
use super::{
    render_view, wanted_history, Borders, DefaultColors, History, Images, ScreenshotConfig,
    ScreenshotResult, SixelRenderMode,
};
use crate::cell::Cell;
use crate::cell_borders::{BorderSet, BorderStore, MAX_BORDER_SETS};
use crate::color::Color;
use crate::cursor::Cursor;
use crate::graphics::{GraphicsStoreSnapshot, TerminalGraphic};
use crate::grid::Grid;
use crate::terminal::Terminal;
#[cfg(test)]
use std::borrow::Cow;
use std::path::Path;

/// Theme values the render path reads from the terminal, copied at capture
/// time so [`render_terminal_from_snapshot`] needs no terminal access.
#[derive(Debug, Clone, Copy)]
struct RenderTheme {
    link_color: (u8, u8, u8),
    bold_color: (u8, u8, u8),
    use_bold_color: bool,
    bold_brightening: bool,
    faint_text_alpha: f32,
    default_fg: Color,
    default_bg: Color,
}

/// The terminal state a screenshot render reads, detached from the live
/// terminal. Captured with [`Terminal::render_snapshot`]; rendered with
/// [`render_terminal_from_snapshot`] / [`save_terminal_from_snapshot`].
#[derive(Debug, Clone)]
pub struct TerminalRenderSnapshot {
    /// The rendered view: visible screen, or the scrollback slice when the
    /// snapshot was taken with a `scrollback_offset` (see
    /// `Terminal::grid_with_scrollback`).
    grid: Grid,
    /// Cursor state, present only when the snapshot was taken at offset 0 —
    /// the same condition the live path used before rendering from it.
    cursor: Option<Cursor>,
    /// The graphics the render may draw. Empty when the snapshot was taken
    /// with a `scrollback_offset`: the live path renders no graphics there.
    graphics: GraphicsStoreSnapshot,
    /// The border table the grid's border ids index, in id order
    /// (`borders[id - 1]`), copied from the terminal's store.
    borders: Vec<BorderSet>,
    /// The scrollback lines above the view, oldest first, for
    /// `include_scrollback`.
    history: Vec<Vec<Cell>>,
    /// The scrollback index of `history[0]`.
    history_first_line: usize,
    theme: RenderTheme,
}

impl TerminalRenderSnapshot {
    /// The rendered view (visible screen or scrollback slice).
    pub fn grid(&self) -> &Grid {
        &self.grid
    }

    /// Cursor state; `None` for scrollback-offset snapshots.
    pub fn cursor(&self) -> Option<&Cursor> {
        self.cursor.as_ref()
    }

    /// The graphics captured alongside the view.
    pub fn graphics(&self) -> &GraphicsStoreSnapshot {
        &self.graphics
    }

    /// The border table the view's border ids index, in id order:
    /// `borders()[id - 1]` is the set interned as `id`. Empty when the
    /// terminal had interned no set.
    pub fn borders(&self) -> &[BorderSet] {
        &self.borders
    }

    /// The captured border table as a store, installed the way a restored
    /// snapshot installs it (`Terminal::restore_from_snapshot`): the table
    /// is not trusted. A set listed twice keeps its first id, the empty set
    /// draws nothing so its id reads as no borders without taking the other
    /// sets with it, and a table past [`MAX_BORDER_SETS`] installs nothing,
    /// so every id reads as no borders. The map returned beside the store
    /// takes every id the table used to the id it reads as now.
    fn border_store(&self) -> (BorderStore, Vec<u32>) {
        if self.borders.len() > MAX_BORDER_SETS as usize {
            return (BorderStore::new(), vec![0; self.borders.len() + 1]);
        }
        let mut store = BorderStore::new();
        let mut remap = Vec::with_capacity(self.borders.len() + 1);
        remap.push(0);
        for &set in &self.borders {
            // The empty set is id 0 and the cap was checked above.
            remap.push(store.intern(set).expect("capped table, empty set is id 0"));
        }
        (store, remap)
    }

    /// The view with its border ids read through the installed table.
    #[cfg(test)]
    fn grid_with_border_ids(&self, remap: &[u32]) -> Cow<'_, Grid> {
        with_border_ids(Cow::Borrowed(&self.grid), remap)
    }

    /// Apply the captured theme values to `config`: the same fills
    /// `render_terminal` made from the live terminal before this type
    /// existed.
    fn apply_theme(&self, config: &mut ScreenshotConfig) {
        if config.link_color.is_none() {
            config.link_color = Some(self.theme.link_color);
        }
        if config.bold_color.is_none() {
            config.bold_color = Some(self.theme.bold_color);
        }
        config
            .use_bold_color
            .get_or_insert(self.theme.use_bold_color);
        config
            .bold_brightening
            .get_or_insert(self.theme.bold_brightening);
        if config.faint_text_alpha.is_none_or(f32::is_nan) {
            config.faint_text_alpha = Some(self.theme.faint_text_alpha);
        }
        if config.background_color.is_none() {
            config.background_color = Some(self.theme.default_bg.to_rgb());
        }
    }
}

#[cfg(test)]
thread_local! {
    /// History lines the last snapshot captured on this thread copied.
    pub(crate) static CAPTURED_HISTORY: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

impl Terminal {
    /// Copy the state a screenshot render reads: the scrollback-offset grid
    /// view, the scrollback above it, cursor, theme values, border table and
    /// graphics store. Graphics pixel buffers are `Arc`-shared, so the capture
    /// is a cell clone plus reference bumps; hold the terminal lock for this
    /// call, then drop it and render from the returned snapshot.
    ///
    /// This captures the whole history, so that any config can render from the
    /// snapshot. When the config is known, [`Terminal::render_snapshot_for`]
    /// copies only what it reads.
    #[cfg(feature = "screenshot")]
    pub fn render_snapshot(&self, scrollback_offset: usize) -> TerminalRenderSnapshot {
        self.capture_render_state(scrollback_offset, usize::MAX)
    }

    /// [`Terminal::render_snapshot`] with only the history `config` includes:
    /// none unless `include_scrollback` is set.
    #[cfg(feature = "screenshot")]
    pub fn render_snapshot_for(
        &self,
        config: &ScreenshotConfig,
        scrollback_offset: usize,
    ) -> TerminalRenderSnapshot {
        let history_lines = wanted_history(usize::MAX, config);
        self.capture_render_state(scrollback_offset, history_lines)
    }

    #[cfg(feature = "screenshot")]
    fn capture_render_state(
        &self,
        scrollback_offset: usize,
        history_lines: usize,
    ) -> TerminalRenderSnapshot {
        let grid = self.active_grid();
        // The view starts `scrollback_offset` lines up, and the history ends
        // where it starts.
        let end = grid.scrollback_len().saturating_sub(scrollback_offset);
        let start = end.saturating_sub(history_lines);
        #[cfg(test)]
        CAPTURED_HISTORY.set(end - start);
        TerminalRenderSnapshot {
            history: (start..end)
                .filter_map(|i| grid.scrollback_line(i).map(<[Cell]>::to_vec))
                .collect(),
            history_first_line: start,
            grid: self.grid_with_scrollback(scrollback_offset),
            cursor: (scrollback_offset == 0).then_some(self.cursor),
            graphics: if scrollback_offset == 0 {
                self.graphics.graphics_store.snapshot()
            } else {
                GraphicsStoreSnapshot::virtual_only(&self.graphics.graphics_store)
            },
            borders: self.border_store().sets().to_vec(),
            theme: RenderTheme {
                link_color: self.theme.link_color.to_rgb(),
                bold_color: self.theme.bold_color.to_rgb(),
                use_bold_color: self.theme.use_bold_color,
                bold_brightening: self.host.bold_brightening,
                faint_text_alpha: self.theme.faint_text_alpha,
                default_fg: self.theme.default_fg,
                default_bg: self.theme.default_bg,
            },
        }
    }
}

/// Render a terminal's visible buffer from a snapshot taken with
/// [`Terminal::render_snapshot`]. Byte-identical to
/// [`render_terminal`](super::render_terminal) over the same state.
pub fn render_terminal_from_snapshot(
    snap: &TerminalRenderSnapshot,
    config: ScreenshotConfig,
) -> ScreenshotResult<Vec<u8>> {
    let mut config = config;
    snap.apply_theme(&mut config);

    let cursor = if config.render_cursor {
        snap.cursor.as_ref()
    } else {
        None
    };
    let graphics: &[TerminalGraphic] = if config.sixel_render_mode == SixelRenderMode::Disabled {
        &[]
    } else {
        snap.graphics.placements()
    };
    let (borders, remap) = snap.border_store();
    let rows = snap.history.iter().map(Vec::as_slice).collect();
    let mut history = History::new(rows, snap.history_first_line, &config);
    if config.sixel_render_mode != SixelRenderMode::Disabled {
        history.graphics = snap.graphics.scrollback();
    }
    render_view(
        &snap.grid,
        &history,
        cursor,
        Images {
            placed: graphics,
            placeholders: snap.graphics.virtual_images(),
        },
        Some(Borders {
            store: &borders,
            default_fg: snap.theme.default_fg.to_rgb(),
            remap: &remap,
        }),
        Some(DefaultColors {
            fg: snap.theme.default_fg,
            bg: snap.theme.default_bg,
        }),
        config,
    )
}

/// Render from a snapshot and save the image to `path`; the snapshot-side
/// counterpart of [`save_terminal`](super::save_terminal).
pub fn save_terminal_from_snapshot(
    snap: &TerminalRenderSnapshot,
    path: &Path,
    config: ScreenshotConfig,
) -> ScreenshotResult<()> {
    let bytes = render_terminal_from_snapshot(snap, config)?;
    std::fs::write(path, bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cell_borders::{BorderColor, BorderSegments, BorderStroke};
    use crate::graphics::{next_graphic_id, GraphicProtocol};
    use crate::screenshot::render_terminal;
    use std::sync::Arc;

    /// A terminal with scrollback, themed colors, and two on-screen graphics
    /// (Sixel + Kitty), so a parity render exercises text, theme, cursor, and
    /// both graphics-blit paths.
    fn busy_terminal() -> Terminal {
        let mut term = Terminal::with_scrollback(40, 12, 100);
        for i in 0..30 {
            term.process(format!("scroll line {i}\r\n").as_bytes());
        }
        term.process(b"\x1b[1;31mbold red\x1b[0m and \x1b[4mlink text\x1b[0m plain");
        term.set_link_color(Color::Rgb(10, 20, 30));
        term.set_bold_color(Color::Rgb(200, 100, 50));
        term.set_use_bold_color(true);
        term.set_faint_text_alpha(0.35);

        let mut sixel = TerminalGraphic::new(
            next_graphic_id(),
            GraphicProtocol::Sixel,
            (2, 3),
            16,
            8,
            gradient_pixels(16, 8, 1),
        );
        sixel.set_cell_dimensions(8, 16);
        term.graphics_store_mut().add_graphic(sixel);

        term.graphics_store_mut()
            .add_graphic(TerminalGraphic::with_shared_pixels(
                next_graphic_id(),
                GraphicProtocol::Kitty,
                (24, 6),
                12,
                10,
                Arc::new(gradient_pixels(12, 10, 2)),
            ));
        term
    }

    /// A deterministic RGBA buffer with per-position variation, so a missing
    /// or misplaced graphic blit changes the rendered bytes.
    fn gradient_pixels(width: usize, height: usize, salt: u8) -> Vec<u8> {
        (0..width * height * 4)
            .map(|i| ((i * 7 + salt as usize * 31) % 251) as u8)
            .collect()
    }

    /// The pre-snapshot body of `render_terminal`, kept as the parity
    /// reference: it reads the live terminal directly instead of a snapshot,
    /// border store and default foreground included.
    fn live_reference_render(
        term: &Terminal,
        mut config: ScreenshotConfig,
        scrollback_offset: usize,
    ) -> ScreenshotResult<Vec<u8>> {
        if config.link_color.is_none() {
            config.link_color = Some(term.theme.link_color.to_rgb());
        }
        if config.bold_color.is_none() {
            config.bold_color = Some(term.theme.bold_color.to_rgb());
        }
        config
            .use_bold_color
            .get_or_insert(term.theme.use_bold_color);
        config
            .bold_brightening
            .get_or_insert(term.host.bold_brightening);
        config
            .faint_text_alpha
            .get_or_insert(term.theme.faint_text_alpha);
        if config.background_color.is_none() {
            config.background_color = Some(term.theme.default_bg.to_rgb());
        }

        let grid = term.grid_with_scrollback(scrollback_offset);
        let cursor = if config.render_cursor && scrollback_offset == 0 {
            Some(&term.cursor)
        } else {
            None
        };
        let graphics =
            if config.sixel_render_mode != SixelRenderMode::Disabled && scrollback_offset == 0 {
                term.all_graphics()
            } else {
                &[]
            };
        let history = History::of_grid(&grid, &config);
        let borders = Borders {
            store: term.border_store(),
            default_fg: term.theme.default_fg.to_rgb(),
            remap: &[],
        };
        let defaults = DefaultColors {
            fg: term.theme.default_fg,
            bg: term.theme.default_bg,
        };
        render_view(
            &grid,
            &history,
            cursor,
            Images {
                placed: graphics,
                placeholders: term.graphics_store().snapshot().virtual_images(),
            },
            Some(borders),
            Some(defaults),
            config,
        )
    }

    #[test]
    fn snapshot_render_matches_live_render_with_graphics() {
        let term = busy_terminal();
        for mode in [
            SixelRenderMode::HalfBlocks,
            SixelRenderMode::Pixels,
            SixelRenderMode::Disabled,
        ] {
            let config = ScreenshotConfig {
                sixel_render_mode: mode,
                ..ScreenshotConfig::default()
            };
            let from_snapshot =
                render_terminal_from_snapshot(&term.render_snapshot(0), config.clone());
            let from_live = live_reference_render(&term, config, 0);
            assert_eq!(
                from_snapshot.unwrap(),
                from_live.unwrap(),
                "snapshot render must be byte-identical to the live render (mode {mode:?})"
            );
        }
    }

    #[test]
    fn snapshot_render_matches_live_render_with_cursor_and_scrollback_offset() {
        let term = busy_terminal();
        let config = ScreenshotConfig {
            render_cursor: true,
            ..ScreenshotConfig::default()
        };
        let from_snapshot = render_terminal_from_snapshot(&term.render_snapshot(0), config.clone());
        let from_live = live_reference_render(&term, config, 0);
        assert_eq!(from_snapshot.unwrap(), from_live.unwrap());

        // A scrollback-offset snapshot drops cursor and graphics on both
        // paths alike.
        let offset_config = ScreenshotConfig::default();
        let from_snapshot =
            render_terminal_from_snapshot(&term.render_snapshot(2), offset_config.clone());
        let from_live = live_reference_render(&term, offset_config, 2);
        assert_eq!(from_snapshot.unwrap(), from_live.unwrap());
    }

    #[test]
    fn offset_snapshot_carries_no_cursor_or_graphics() {
        let term = busy_terminal();
        let snap = term.render_snapshot(2);
        assert!(snap.cursor().is_none());
        assert!(snap.graphics().is_empty());
        assert_eq!(snap.grid().rows(), 12);
        assert_eq!(snap.grid().cols(), 40);

        let at_zero = term.render_snapshot(0);
        assert!(at_zero.cursor().is_some());
        assert_eq!(at_zero.graphics().placements().len(), 2);
    }

    #[test]
    fn snapshot_render_is_detached_from_later_terminal_activity() {
        let mut term = busy_terminal();
        let config = ScreenshotConfig::default();
        let snap = term.render_snapshot(0);
        let before = render_terminal_from_snapshot(&snap, config.clone()).unwrap();

        // Mutate the terminal on both channels the render reads: more text
        // and one more on-screen graphic.
        term.process(b"\r\nlater output");
        term.graphics_store_mut().add_graphic(TerminalGraphic::new(
            next_graphic_id(),
            GraphicProtocol::Sixel,
            (10, 8),
            8,
            8,
            gradient_pixels(8, 8, 9),
        ));

        let after = render_terminal_from_snapshot(&snap, config.clone()).unwrap();
        assert_eq!(before, after, "snapshot must not observe later output");
        let live_now = render_terminal(&term, config, 0).unwrap();
        assert_ne!(
            live_now, after,
            "the later output must be visible to a fresh live render"
        );
    }

    /// A snapshot carries the border table: a bordered screen renders the
    /// same from the snapshot as from the live terminal it was taken from,
    /// and the table is what makes the difference.
    #[test]
    fn snapshot_render_carries_cell_borders() {
        use crate::cell_borders::{
            BorderChange, BorderColor, BorderSegments, BorderStroke, CellBorderCommand,
        };

        let mut term = Terminal::with_scrollback(20, 4, 10);
        term.apply_cell_border(&CellBorderCommand::Pen(BorderChange::Segments {
            mask: BorderSegments::OUTLINE,
            stroke: BorderStroke {
                width: 32,
                color: BorderColor::Rgb(0xff_0000),
                centered: true,
                ..BorderStroke::EMPTY
            },
        }))
        .expect("pen command applies");
        term.process(b"bordered");
        assert_ne!(
            term.active_grid().get(0, 0).unwrap().border_id(),
            0,
            "the printed cells take the pen"
        );
        let config = ScreenshotConfig::default();

        let snap = term.render_snapshot(0);
        assert_eq!(snap.borders(), term.border_store().sets());
        // The pen plus the two wide-character variants interned beside it.
        assert_eq!(snap.borders().len(), 3);

        let from_snapshot = render_terminal_from_snapshot(&snap, config.clone()).unwrap();
        let from_live = live_reference_render(&term, config.clone(), 0).unwrap();
        assert_eq!(
            from_snapshot, from_live,
            "a bordered screen renders the same from a snapshot as live"
        );

        // The table drives the pixels: the same view without it renders the
        // borders' cells plain, so the bytes differ.
        let mut plain = snap.clone();
        plain.borders.clear();
        let without = render_terminal_from_snapshot(&plain, config).unwrap();
        assert_ne!(
            from_snapshot, without,
            "the border table changes the render"
        );
    }

    /// Save-from-snapshot writes a readable file (round-trip through
    /// `save_terminal_from_snapshot`).
    #[test]
    fn save_from_snapshot_writes_the_rendered_bytes() {
        let term = busy_terminal();
        let snap = term.render_snapshot(0);
        let path = std::env::temp_dir().join(format!(
            "ptecr-snap-test-{}-{}.png",
            std::process::id(),
            crate::text_utils::unix_millis()
        ));
        let result = save_terminal_from_snapshot(&snap, &path, ScreenshotConfig::default());
        let saved = result.map(|()| std::fs::read(&path).unwrap_or_default());
        let _ = std::fs::remove_file(&path);
        let saved = saved.unwrap();
        assert_eq!(&saved[0..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(
            saved,
            render_terminal_from_snapshot(&snap, ScreenshotConfig::default()).unwrap()
        );
    }

    /// A snapshot of a blank 3x1 screen over black whose border table is
    /// `table`, the three cells carrying ids 1, 2 and 3.
    fn snapshot_with_table(table: Vec<BorderSet>) -> TerminalRenderSnapshot {
        let term = Terminal::with_scrollback(3, 1, 0);
        let mut snap = term.render_snapshot(0);
        for col in 0..3 {
            let cell = snap.grid.get_mut(col, 0).unwrap();
            cell.set_bg(Color::Rgb(0, 0, 0));
            cell.border_id = col as u32 + 1;
        }
        snap.borders = table;
        snap
    }

    /// A set drawing an inside horizontal centreline in `0xRRGGBB`.
    fn centreline(rgb: u32) -> BorderSet {
        let mut set = BorderSet::EMPTY;
        set.set_stroke(
            BorderSegments::HORIZONTAL,
            BorderStroke {
                width: 64,
                color: BorderColor::Rgb(rgb),
                ..BorderStroke::EMPTY
            },
        );
        set
    }

    /// The colour at the centre of cell `col` on row 0 of the rendered
    /// snapshot, where a horizontal centreline crosses. The 3x1 view with
    /// the default 10 pixels of padding gives the cell size from the image.
    fn centre_colour(snap: &TerminalRenderSnapshot, col: usize) -> (u8, u8, u8) {
        let config = ScreenshotConfig {
            background_color: Some((0, 0, 0)),
            iterm2_color_boost: false,
            minimum_contrast: 0.0,
            ..ScreenshotConfig::default()
        };
        assert_eq!(config.padding_px, 10);
        let bytes = render_terminal_from_snapshot(snap, config).unwrap();
        let image = image::load_from_memory(&bytes).unwrap().to_rgba8();
        let (cell_width, cell_height) = ((image.width() - 20) / 3, image.height() - 20);
        let x = 10 + col as u32 * cell_width + cell_width / 2;
        let y = 10 + cell_height / 2;
        let p = image.get_pixel(x, y);
        (p[0], p[1], p[2])
    }

    /// A set the table lists twice is one set at its first id, and a cell
    /// holding either id shows it: the render reads a snapshot's table the
    /// way a restore does. A store never lists a set twice, so the table is
    /// hand-built.
    #[test]
    fn snapshot_render_reads_a_set_listed_twice_through_its_first_id() {
        let snap = snapshot_with_table(vec![
            centreline(0xff_0000),
            centreline(0x00_00ff),
            centreline(0xff_0000),
        ]);
        assert_eq!(centre_colour(&snap, 0), (255, 0, 0));
        assert_eq!(centre_colour(&snap, 1), (0, 0, 255));
        assert_eq!(
            centre_colour(&snap, 2),
            (255, 0, 0),
            "id 3 is the first set, listed again"
        );
    }

    /// The empty set draws nothing, so it drops out alone: the other sets
    /// keep their cells and its id reads as no borders.
    #[test]
    fn snapshot_render_keeps_the_other_sets_beside_an_empty_set() {
        let snap = snapshot_with_table(vec![
            centreline(0xff_0000),
            BorderSet::EMPTY,
            centreline(0x00_00ff),
        ]);
        assert_eq!(centre_colour(&snap, 0), (255, 0, 0));
        assert_eq!(
            centre_colour(&snap, 1),
            (0, 0, 0),
            "the empty set draws nothing"
        );
        assert_eq!(centre_colour(&snap, 2), (0, 0, 255));
    }

    /// A table past the cap installs nothing: no border draws, and every
    /// cell id reads as no borders, in range of the empty table.
    #[test]
    fn snapshot_render_installs_nothing_from_an_oversized_table() {
        let snap = snapshot_with_table(vec![centreline(0xff_0000); MAX_BORDER_SETS as usize + 1]);
        let (store, remap) = snap.border_store();
        assert!(store.is_empty());
        let grid = snap.grid_with_border_ids(&remap);
        for col in 0..3 {
            let id = grid.get(col, 0).unwrap().border_id();
            assert_eq!(id, 0, "cell {col}'s id reads as no borders");
            assert!(id as usize <= store.len(), "cell {col}'s id is in range");
        }
        for col in 0..3 {
            assert_eq!(
                centre_colour(&snap, col),
                (0, 0, 0),
                "cell {col} draws no border"
            );
        }
    }
}
