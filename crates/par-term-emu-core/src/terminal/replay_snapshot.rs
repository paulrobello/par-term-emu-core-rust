//! Terminal snapshot types for the Instant Replay feature.
//!
//! These structs capture a complete, clonable snapshot of terminal state
//! at a point in time, enabling efficient restore for replay navigation.

use super::state::{MAX_KEYBOARD_STACK, MAX_TITLE_STACK};
use crate::cell::{Cell, CellFlags};
use crate::cell_borders::{BorderSet, BorderStore};
use crate::color::Color;
use crate::cursor::Cursor;
use crate::mouse::{MouseEncoding, MouseMode};
use crate::terminal::AttributeChangeExtent;
use crate::terminal::Charset;
use crate::terminal::Terminal;
use crate::zone::Zone;
use std::num::NonZeroU32;

pub use crate::grid::GridSnapshot;

/// `true` when a `u32` is zero (serde: skip an absent border pen).
#[cfg(feature = "serde")]
fn is_zero(value: &u32) -> bool {
    *value == 0
}

#[cfg(feature = "serde")]
fn is_zero_u16(value: &u16) -> bool {
    *value == 0
}

/// What DECSC saves besides the cursor position and the rendition.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SavedDecState {
    /// Charset designated to G0
    pub g0_charset: Charset,
    /// Charset designated to G1
    pub g1_charset: Charset,
    /// Slot invoked into GL: 0 = G0, 1 = G1
    pub active_g: u8,
    /// A wrap was pending at the saved position
    pub pending_wrap: bool,
    /// Origin mode (DECOM)
    pub origin_mode: bool,
    /// Selective erase attribute (DECSCA)
    pub char_protected: bool,
}

/// The character sets in effect: the G0 and G1 designations and the shift.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CharsetSnapshot {
    /// Charset designated to G0
    pub g0: Charset,
    /// Charset designated to G1
    pub g1: Charset,
    /// Slot invoked into GL: 0 = G0, 1 = G1
    pub active_g: u8,
}

impl CharsetSnapshot {
    #[cfg(feature = "serde")]
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// A DECSC save of one screen.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SavedScreenState {
    /// Saved cursor
    pub cursor: Cursor,
    /// Saved foreground color
    pub fg: Color,
    /// Saved background color
    pub bg: Color,
    /// Saved underline color
    pub underline_color: Option<Color>,
    /// Saved cell flags
    pub flags: CellFlags,
    /// Saved border pen id (0 = empty pen)
    pub border_id: u32,
    /// Charsets, wrap, origin mode and protection
    pub dec: SavedDecState,
}

impl SavedDecState {
    #[cfg(feature = "serde")]
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// The zone ED 2 cut back to the history, whose end no later mark moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SealedZone {
    /// Id of a zone of the primary grid. A restore ignores an id that names none.
    pub id: usize,
    /// The zone takes no further result from `OSC 133;D`.
    pub finished: bool,
}

/// Snapshot of terminal state at a point in time.
///
/// Images (the graphics store) are not captured: a restored terminal shows
/// only images printed after the snapshot, and a Kitty image sent before it
/// cannot be placed. Host settings and colours are not captured either.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TerminalSnapshot {
    /// Timestamp in Unix milliseconds when this snapshot was captured
    pub timestamp: u64,
    /// Terminal width in columns
    pub cols: usize,
    /// Terminal height in rows
    pub rows: usize,

    // --- Grids ---
    /// Primary screen grid snapshot
    pub grid: GridSnapshot,
    /// Alternate screen grid snapshot
    pub alt_grid: GridSnapshot,
    /// Whether the alternate screen is currently active
    pub alt_screen_active: bool,
    /// The primary zone ED 2 cut. Absent when there is none, and in files
    /// written before it was recorded.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub sealed_zone: Option<SealedZone>,

    // --- Cursors ---
    /// Primary cursor state
    pub cursor: Cursor,
    /// Alternate screen cursor state
    pub alt_cursor: Cursor,
    /// Saved cursor (DECSC/DECRC)
    pub saved_cursor: Option<Cursor>,

    // --- Cell borders ---
    /// The interned border table in id order (`border_sets[id - 1]`), so a
    /// restored cell's border id means what it meant at capture. Absent
    /// when no set was interned; a file without it reads as no borders.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Vec::is_empty")
    )]
    pub border_sets: Vec<BorderSet>,
    /// The border pen's id at capture (0 = empty pen)
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "is_zero"))]
    pub border_id: u32,
    /// The DECSC-saved border pen's id (0 = empty pen)
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "is_zero"))]
    pub saved_border_id: u32,
    /// The OSC 8 links the captured cells name, as `(id, URI)` in id order.
    /// A file without it leaves its cells unlinked.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Vec::is_empty")
    )]
    pub hyperlinks: Vec<(u32, String)>,
    /// The id of the link open at capture (0 = none)
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "is_zero"))]
    pub open_hyperlink_id: u32,
    /// What DECSC saved besides the position and rendition
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "SavedDecState::is_default")
    )]
    pub saved_dec: SavedDecState,
    /// The alternate screen's save. The `saved_*` fields are the primary's.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub alternate_saved: Option<SavedScreenState>,

    // --- Current colors and attributes ---
    /// Current foreground color
    pub fg: Color,
    /// Current background color
    pub bg: Color,
    /// Current underline color (None = use foreground)
    pub underline_color: Option<Color>,
    /// Current cell attribute flags
    pub flags: CellFlags,

    /// Character sets in effect at capture
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "CharsetSnapshot::is_default")
    )]
    pub charsets: CharsetSnapshot,
    /// The character CSI b (REP) would repeat
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub rep_char: Option<char>,
    /// The kitty keyboard flags pushed by CSI > u, oldest first
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Vec::is_empty")
    )]
    pub keyboard_stack: Vec<u16>,
    /// The main screen's keyboard flags while the alternate screen is shown.
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "is_zero_u16"))]
    pub hidden_keyboard_flags: u16,
    /// The main screen's keyboard stack while the alternate screen is shown.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Vec::is_empty")
    )]
    pub hidden_keyboard_stack: Vec<u16>,
    /// The escape sequence and UTF-8 character received in part, as
    /// [`Terminal::unfinished_sequence`] then
    /// [`Terminal::unfinished_character`]. Output buffered by a synchronized
    /// update (DEC 2026) is not captured.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Vec::is_empty")
    )]
    pub unfinished_input: Vec<u8>,

    // --- Saved colors and attributes ---
    /// Saved foreground color
    pub saved_fg: Color,
    /// Saved background color
    pub saved_bg: Color,
    /// Saved underline color
    pub saved_underline_color: Option<Color>,
    /// Saved cell attribute flags
    pub saved_flags: CellFlags,

    // --- Terminal modes and state ---
    /// Terminal title
    pub title: String,
    /// The titles pushed by XTWINOPS 22, oldest first. Not written to a
    /// snapshot file, like the three modes below.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub title_stack: Vec<String>,
    /// Sixel display mode (DECSET 80)
    #[cfg_attr(feature = "serde", serde(skip))]
    pub sixel_display_mode: bool,
    /// Attribute change extent (DECSACE)
    #[cfg_attr(feature = "serde", serde(skip))]
    pub attribute_change_extent: AttributeChangeExtent,
    /// Drop-target reporting (DECSET 2032)
    #[cfg_attr(feature = "serde", serde(skip))]
    pub drop_target_reporting: bool,
    /// Auto-wrap mode (DECAWM)
    pub auto_wrap: bool,
    /// Origin mode (DECOM)
    pub origin_mode: bool,
    /// Insert mode (IRM)
    pub insert_mode: bool,
    /// Reverse video mode (DECSCNM)
    pub reverse_video: bool,
    /// Line feed / new line mode (LNM)
    pub line_feed_new_line_mode: bool,
    /// Application cursor keys mode
    pub application_cursor: bool,
    /// Application keypad mode (DECPAM/DECPNM)
    pub application_keypad: bool,
    /// Bracketed paste mode
    pub bracketed_paste: bool,
    /// Focus tracking mode
    pub focus_tracking: bool,
    /// Mouse tracking mode
    pub mouse_mode: MouseMode,
    /// Mouse encoding format
    pub mouse_encoding: MouseEncoding,
    /// Whether left/right margins are enabled (DECLRMM)
    pub use_lr_margins: bool,
    /// Left margin column (0-indexed)
    pub left_margin: usize,
    /// Right margin column (0-indexed)
    pub right_margin: usize,
    /// Keyboard flags (kitty keyboard protocol)
    pub keyboard_flags: u16,
    /// modifyOtherKeys mode level
    pub modify_other_keys_mode: u8,
    /// Character protection attribute (DECSCA)
    pub char_protected: bool,
    /// Whether bold text uses bright colors
    pub bold_brightening: bool,

    // --- Scroll region ---
    /// Scroll region top row (0-indexed)
    pub scroll_region_top: usize,
    /// Scroll region bottom row (0-indexed)
    pub scroll_region_bottom: usize,

    // --- Misc ---
    /// Tab stop positions (one bool per column)
    pub tab_stops: Vec<bool>,
    /// Pending wrap flag (DECAWM delayed wrap)
    pub pending_wrap: bool,
    /// Estimated memory footprint of this snapshot in bytes
    pub estimated_size_bytes: usize,
}

impl TerminalSnapshot {
    /// Estimate the memory footprint of this snapshot in bytes.
    ///
    /// This is a rough estimate covering the dominant cost centres
    /// (cell Vecs, scrollback, wrapped flags, tab stops, and zones).
    /// Small fixed-size fields are approximated by `size_of::<Self>()`.
    pub fn estimate_size(&self) -> usize {
        let base = std::mem::size_of::<Self>();

        // Grid cells: size_of::<Cell>() covers the packed color words and the
        // Option pointer for combining marks (most cells carry none, so their
        // Arc payload is not counted; combining-bearing cells add one small
        // heap allocation each, which this estimate omits).
        let cell_size = std::mem::size_of::<Cell>();
        let grid_cells = (self.grid.cells.len() + self.grid.scrollback_cells.len()) * cell_size;
        let alt_grid_cells =
            (self.alt_grid.cells.len() + self.alt_grid.scrollback_cells.len()) * cell_size;

        let wrapped_size = self.grid.wrapped.len()
            + self.grid.scrollback_wrapped.len()
            + self.alt_grid.wrapped.len()
            + self.alt_grid.scrollback_wrapped.len();

        let zone_size: usize = self
            .grid
            .zones
            .iter()
            .chain(&self.alt_grid.zones)
            .map(|z| std::mem::size_of::<Zone>() + z.command.as_ref().map_or(0, String::len))
            .sum();

        let tab_stops_size = self.tab_stops.len();
        let title_size = self.title.len()
            + self
                .title_stack
                .iter()
                .map(|title| std::mem::size_of::<String>() + title.len())
                .sum::<usize>();
        let border_size = self.border_sets.len() * std::mem::size_of::<BorderSet>();

        let link_size: usize = self
            .hyperlinks
            .iter()
            .map(|(_, url)| std::mem::size_of::<(u32, String)>() + url.len())
            .sum();

        base + grid_cells
            + alt_grid_cells
            + wrapped_size
            + zone_size
            + tab_stops_size
            + title_size
            + border_size
            + link_size
            + self.unfinished_input.len()
            + (self.keyboard_stack.len() + self.hidden_keyboard_stack.len())
                * std::mem::size_of::<u16>()
    }
}

impl Terminal {
    /// Capture a snapshot of the current terminal state. Images are not
    /// captured (see [`TerminalSnapshot`]).
    pub fn capture_snapshot(&self) -> TerminalSnapshot {
        self.snapshot_with_grids(
            self.grid.capture_snapshot(),
            self.alt_grid.capture_snapshot(),
        )
    }

    /// [`Terminal::capture_snapshot`] with each grid's scrollback bounded at
    /// the source to `max_scrollback_cells` cells, newest lines kept (see
    /// `Grid::try_capture_snapshot_capped`). For persistence, which keeps
    /// only a bounded tail and must not first flatten the whole history.
    /// Fails, with nothing captured, when the bounded buffers cannot be
    /// reserved.
    pub fn try_capture_snapshot_capped(
        &self,
        max_scrollback_cells: usize,
    ) -> Result<TerminalSnapshot, std::collections::TryReserveError> {
        let grid = self
            .grid
            .try_capture_snapshot_capped(max_scrollback_cells)?;
        let alt_grid = self
            .alt_grid
            .try_capture_snapshot_capped(max_scrollback_cells)?;
        Ok(self.snapshot_with_grids(grid, alt_grid))
    }

    fn snapshot_with_grids(&self, grid: GridSnapshot, alt_grid: GridSnapshot) -> TerminalSnapshot {
        let (cols, rows) = self.size();

        let open_hyperlink_id = self
            .hyperlink_state
            .current_hyperlink_id
            .map_or(0, |id| id.get());
        let hyperlinks = self.captured_links(&grid, &alt_grid, open_hyperlink_id);

        let mut unfinished_input = self.unfinished_sequence();
        unfinished_input.extend_from_slice(self.unfinished_character());

        // A capped capture may have dropped the zone.
        let sealed_zone = self
            .grid
            .sealed_zone()
            .filter(|id| grid.zones.iter().any(|zone| zone.id == *id))
            .map(|id| SealedZone {
                id,
                finished: self.shell_state.closed_zone_id == Some(id),
            });

        let mut snap = TerminalSnapshot {
            sealed_zone,
            timestamp: crate::text_utils::unix_millis(),
            cols,
            rows,
            grid,
            alt_grid,
            alt_screen_active: self.alt_screen_active,
            cursor: self.cursor,
            alt_cursor: self.alt_cursor,
            saved_cursor: self.saved_state[0].saved_cursor,
            alternate_saved: self.saved_state[1]
                .saved_cursor
                .map(|cursor| SavedScreenState {
                    cursor,
                    fg: self.saved_state[1].saved_fg,
                    bg: self.saved_state[1].saved_bg,
                    underline_color: self.saved_state[1].saved_underline_color,
                    flags: self.saved_state[1].saved_flags,
                    border_id: self.saved_state[1].saved_border_id,
                    dec: self.saved_state[1].saved_dec,
                }),
            hyperlinks,
            open_hyperlink_id,
            border_sets: self.borders.store.sets().to_vec(),
            border_id: self.attrs.border_id,
            saved_border_id: self.saved_state[0].saved_border_id,
            fg: self.attrs.fg,
            bg: self.attrs.bg,
            underline_color: self.attrs.underline_color,
            flags: self.attrs.flags,
            charsets: CharsetSnapshot {
                g0: self.charset_state.g0_charset,
                g1: self.charset_state.g1_charset,
                active_g: self.charset_state.active_g,
            },
            rep_char: self.charset_state.rep_char,
            keyboard_stack: self.keyboard_state.keyboard_stack.clone(),
            hidden_keyboard_flags: self.keyboard_state.hidden_flags,
            hidden_keyboard_stack: self.keyboard_state.hidden_stack.clone(),
            unfinished_input,
            saved_dec: self.saved_state[0].saved_dec,
            saved_fg: self.saved_state[0].saved_fg,
            saved_bg: self.saved_state[0].saved_bg,
            saved_underline_color: self.saved_state[0].saved_underline_color,
            saved_flags: self.saved_state[0].saved_flags,
            title: self.title_state.title.clone(),
            title_stack: self.title_state.title_stack.clone(),
            sixel_display_mode: self.modes.sixel_display_mode,
            attribute_change_extent: self.modes.attribute_change_extent,
            drop_target_reporting: self.modes.drop_target_reporting,
            auto_wrap: self.modes.auto_wrap,
            origin_mode: self.modes.origin_mode,
            insert_mode: self.modes.insert_mode,
            reverse_video: self.modes.reverse_video,
            line_feed_new_line_mode: self.modes.line_feed_new_line_mode,
            application_cursor: self.modes.application_cursor,
            application_keypad: self.modes.application_keypad,
            bracketed_paste: self.modes.bracketed_paste,
            focus_tracking: self.modes.focus_tracking,
            mouse_mode: self.modes.mouse_mode,
            mouse_encoding: self.modes.mouse_encoding,
            use_lr_margins: self.margins.use_lr_margins,
            left_margin: self.margins.left_margin,
            right_margin: self.margins.right_margin,
            keyboard_flags: self.keyboard_state.keyboard_flags,
            modify_other_keys_mode: self.keyboard_state.modify_other_keys_mode,
            char_protected: self.modes.char_protected,
            bold_brightening: self.host.bold_brightening,
            scroll_region_top: self.margins.scroll_region_top,
            scroll_region_bottom: self.margins.scroll_region_bottom,
            tab_stops: self.tab_stops.clone(),
            pending_wrap: self.pending_wrap,
            estimated_size_bytes: 0,
        };
        snap.estimated_size_bytes = snap.estimate_size();
        snap
    }

    /// The table entries `grid`, `alt_grid` and the open link refer to.
    /// Links only the dropped scrollback used stay out.
    fn captured_links(
        &self,
        grid: &GridSnapshot,
        alt_grid: &GridSnapshot,
        open: u32,
    ) -> Vec<(u32, String)> {
        let table = &self.hyperlink_state.hyperlinks;
        if table.is_empty() {
            return Vec::new();
        }
        let mut used: std::collections::BTreeSet<u32> = [grid, alt_grid]
            .into_iter()
            .flat_map(|grid| grid.cells.iter().chain(&grid.scrollback_cells))
            .filter_map(|cell| cell.flags.hyperlink_id)
            .map(|id| id.get())
            .collect();
        used.insert(open);
        used.into_iter()
            .filter_map(|id| table.get(&id).map(|url| (id, url.clone())))
            .collect()
    }

    /// Restore the terminal state from a previously captured snapshot.
    pub fn restore_from_snapshot(&mut self, snap: TerminalSnapshot) {
        let mut snap = snap;
        // Install the border table first, so every cell's border id means
        // what it meant at capture. The file is not trusted
        // (`BorderStore::from_sets`): a rejected table leaves no borders
        // anywhere, and every id is mapped through the installed table, so
        // an out-of-range or duplicate-referencing id cannot dangle.
        let (store, remap) = BorderStore::from_sets(std::mem::take(&mut snap.border_sets))
            .unwrap_or_else(|_| (BorderStore::new(), Vec::new()));
        snap.grid.remap_border_ids(&remap);
        snap.alt_grid.remap_border_ids(&remap);
        // Link ids mean something only beside the table they came with, so
        // each cell is moved to the id this terminal gives its URI, and a
        // cell whose link is not in the table loses it.
        let links = self
            .hyperlink_state
            .replace(std::mem::take(&mut snap.hyperlinks));
        let link = |id: Option<NonZeroU32>| id.and_then(|id| links.get(&id.get()).copied());
        snap.grid.map_hyperlink_ids(link);
        snap.alt_grid.map_hyperlink_ids(link);
        snap.flags.hyperlink_id = link(snap.flags.hyperlink_id);
        snap.saved_flags.hyperlink_id = link(snap.saved_flags.hyperlink_id);
        if let Some(saved) = snap.alternate_saved.as_mut() {
            saved.flags.hyperlink_id = link(saved.flags.hyperlink_id);
        }
        // The filter drops the closing OSC 8, so no link may stay open under it.
        let open = link(NonZeroU32::new(snap.open_hyperlink_id));
        self.hyperlink_state.current_hyperlink_id =
            open.filter(|_| !self.security_state.disable_insecure_sequences);
        let border_id = remap.get(snap.border_id as usize).copied().unwrap_or(0);
        let saved_border_id = remap
            .get(snap.saved_border_id as usize)
            .copied()
            .unwrap_or(0);
        // The enablement switches are host configuration and survive the
        // restore; the table, the pen and the cells are what it replaces.
        self.borders.replace_store(store);
        self.attrs.border_id = border_id;
        self.saved_state = Default::default();
        self.saved_state[0].saved_border_id = saved_border_id;
        if let Some(saved) = snap.alternate_saved {
            let slot = &mut self.saved_state[1];
            slot.saved_cursor = Some(saved.cursor);
            slot.saved_fg = saved.fg;
            slot.saved_bg = saved.bg;
            slot.saved_underline_color = saved.underline_color;
            slot.saved_flags = saved.flags;
            slot.saved_border_id = remap.get(saved.border_id as usize).copied().unwrap_or(0);
            slot.saved_dec = saved.dec;
        }

        // Restored rows replace the screen wholesale; pending trigger
        // indices from before the restore point at different text (ARC-064).
        self.triggers.clear_pending();
        self.grid.restore_from_snapshot(&snap.grid);
        // The rows of the commands run here number the replaced buffer.
        self.command_history_state.forget_output_rows();
        self.alt_grid.restore_from_snapshot(&snap.alt_grid);
        self.restore_zone_state(snap.sealed_zone);
        self.alt_screen_active = snap.alt_screen_active;
        let screen = self.placement_buffer();
        self.graphics.graphics_store.set_active_buffer(screen);
        self.cursor = snap.cursor;
        self.alt_cursor = snap.alt_cursor;
        self.saved_state[0].saved_cursor = snap.saved_cursor;
        self.attrs.fg = snap.fg;
        self.attrs.bg = snap.bg;
        self.attrs.underline_color = snap.underline_color;
        self.attrs.flags = snap.flags;
        self.saved_state[0].saved_dec = snap.saved_dec;
        self.saved_state[0].saved_fg = snap.saved_fg;
        self.saved_state[0].saved_bg = snap.saved_bg;
        self.saved_state[0].saved_underline_color = snap.saved_underline_color;
        self.saved_state[0].saved_flags = snap.saved_flags;
        self.title_state.title = snap.title;
        let mut titles = snap.title_stack;
        titles.drain(..titles.len().saturating_sub(MAX_TITLE_STACK));
        self.title_state.title_stack = titles;
        self.modes.sixel_display_mode = snap.sixel_display_mode;
        self.modes.attribute_change_extent = snap.attribute_change_extent;
        self.modes.drop_target_reporting = snap.drop_target_reporting;
        self.modes.auto_wrap = snap.auto_wrap;
        self.modes.origin_mode = snap.origin_mode;
        self.modes.insert_mode = snap.insert_mode;
        self.modes.reverse_video = snap.reverse_video;
        self.modes.line_feed_new_line_mode = snap.line_feed_new_line_mode;
        self.modes.application_cursor = snap.application_cursor;
        self.modes.application_keypad = snap.application_keypad;
        self.modes.bracketed_paste = snap.bracketed_paste;
        self.modes.focus_tracking = snap.focus_tracking;
        self.modes.mouse_mode = snap.mouse_mode;
        self.modes.mouse_encoding = snap.mouse_encoding;
        self.margins.use_lr_margins = snap.use_lr_margins;
        self.margins.left_margin = snap.left_margin;
        self.margins.right_margin = snap.right_margin;
        self.keyboard_state.keyboard_flags = snap.keyboard_flags;
        self.keyboard_state.modify_other_keys_mode = snap.modify_other_keys_mode;
        self.modes.char_protected = snap.char_protected;
        self.host.bold_brightening = snap.bold_brightening;
        self.margins.scroll_region_top = snap.scroll_region_top;
        self.margins.scroll_region_bottom = snap.scroll_region_bottom;
        self.clamp_restored_margins();
        self.clamp_restored_cursors();
        self.tab_stops = snap.tab_stops;
        self.pending_wrap = snap.pending_wrap;
        self.charset_state.printed_in_last_column = false;
        self.charset_state.g0_charset = snap.charsets.g0;
        self.charset_state.g1_charset = snap.charsets.g1;
        self.charset_state.active_g = snap.charsets.active_g.min(1);
        // A viewer of a restored screen is sent the badge with it.
        self.sync_title_variable();
        self.badge_state.record_announced();
        // Input this terminal had in progress belongs to the replaced state.
        self.resume_unfinished_input(&snap.unfinished_input);
        // The snapshot is untrusted: REP must not print a control, and the
        // stack keeps only its newest entries.
        self.charset_state.rep_char = snap.rep_char.filter(|c| !c.is_control());
        let mut stack = snap.keyboard_stack;
        stack.drain(..stack.len().saturating_sub(MAX_KEYBOARD_STACK));
        self.keyboard_state.keyboard_stack = stack;
        let mut stack = snap.hidden_keyboard_stack;
        stack.drain(..stack.len().saturating_sub(MAX_KEYBOARD_STACK));
        self.keyboard_state.hidden_flags = snap.hidden_keyboard_flags;
        self.keyboard_state.hidden_stack = stack;

        // The whole screen just changed under any damage-driven renderer
        // (QA-150), and the snapshot's alt-screen flag may have made the
        // lower-generation grid visible (ARC-092).
        self.invalidate_visible_screen();
    }

    /// New zones must not take the id of a restored one, which would also
    /// move the cut to them. The ids and `sealed` come from an untrusted file.
    fn restore_zone_state(&mut self, sealed: Option<SealedZone>) {
        let zones = self.grid.zones().iter().chain(self.alt_grid.zones());
        if let Some(newest) = zones.map(|zone| zone.id).max() {
            self.events.reserve_zone_ids(newest);
        }
        let sealed = sealed.filter(|s| self.grid.zones().iter().any(|z| z.id == s.id));
        self.grid.set_sealed_zone(sealed.map(|s| s.id));
        // The id of the replaced state's closed zone means nothing here.
        self.shell_state.closed_zone_id = sealed.filter(|s| s.finished).map(|s| s.id);
    }

    /// Margins come from an untrusted state file: an inverted or off-screen
    /// pair becomes the whole axis.
    fn clamp_restored_margins(&mut self) {
        let last_row = self.grid.rows().saturating_sub(1);
        let last_col = self.grid.cols().saturating_sub(1);
        let m = &mut self.margins;
        if m.scroll_region_top > m.scroll_region_bottom || m.scroll_region_bottom > last_row {
            (m.scroll_region_top, m.scroll_region_bottom) = (0, last_row);
        }
        if m.left_margin > m.right_margin || m.right_margin > last_col {
            (m.left_margin, m.right_margin) = (0, last_col);
        }
    }

    /// Bound a restored snapshot's cursors: a resize counts the lines to
    /// scroll from the cursor's distance below the screen. The live cursors
    /// stay inside the grid. A saved one may legitimately lie below a
    /// shrunken screen, so it only gets the ceiling a screen size can have.
    fn clamp_restored_cursors(&mut self) {
        let last_row = self.grid.rows().saturating_sub(1);
        let last_col = self.grid.cols().saturating_sub(1);
        for cursor in [&mut self.cursor, &mut self.alt_cursor] {
            cursor.row = cursor.row.min(last_row);
            cursor.col = cursor.col.min(last_col);
        }
        let ceiling = usize::from(u16::MAX);
        for slot in &mut self.saved_state {
            if let Some(saved) = slot.saved_cursor.as_mut() {
                saved.row = saved.row.min(ceiling);
                saved.col = saved.col.min(ceiling);
            }
        }
    }

    /// Restore a snapshot under a process that did not produce it (a pane
    /// respawned after a daemon restart): the screen content and scrollback
    /// come back, but the state the old process set up for itself does not.
    /// A full-screen app's alternate screen and input modes would otherwise
    /// capture the new shell, whose output then never reaches the main
    /// screen's scrollback.
    pub fn restore_for_new_process(&mut self, snap: TerminalSnapshot) {
        let mut snap = snap;
        snap.open_hyperlink_id = 0;
        snap.charsets = CharsetSnapshot::default();
        snap.unfinished_input.clear();
        snap.rep_char = None;
        snap.keyboard_stack.clear();
        // Cleared before the return to the main screen, which would bring
        // them back.
        snap.hidden_keyboard_flags = 0;
        snap.hidden_keyboard_stack.clear();
        snap.title_stack.clear();
        snap.sixel_display_mode = false;
        snap.attribute_change_extent = AttributeChangeExtent::default();
        snap.drop_target_reporting = false;
        // A wrap pending on the main screen's last column is the saved line's:
        // without it the new process would print over its last character.
        let wrap = !snap.alt_screen_active
            && snap.pending_wrap
            && snap.cursor.col.saturating_add(1) == snap.grid.cols;
        self.restore_from_snapshot(snap);
        self.use_primary_screen();
        self.clear_alternate_screen();
        self.margins.scroll_region_top = 0;
        self.margins.scroll_region_bottom = self.grid.rows().saturating_sub(1);
        self.margins.use_lr_margins = false;
        self.modes.origin_mode = false;
        self.modes.insert_mode = false;
        self.modes.application_cursor = false;
        self.modes.application_keypad = false;
        self.modes.focus_tracking = false;
        self.modes.mouse_mode = crate::mouse::MouseMode::Off;
        self.modes.mouse_encoding = crate::mouse::MouseEncoding::Default;
        self.keyboard_state.keyboard_flags = 0;
        self.keyboard_state.modify_other_keys_mode = 0;
        self.cursor.visible = true;
        self.cursor.style = Default::default();
        self.pending_wrap = wrap;
        self.modes.auto_wrap = true;
        self.modes.line_feed_new_line_mode = false;
        self.modes.reverse_video = false;
        self.modes.bracketed_paste = false;
        self.modes.char_protected = false;
        self.attrs = Default::default();
        self.saved_state = Default::default();
        self.tab_stops = (0..self.grid.cols()).map(|col| col % 8 == 0).collect();

        // Same damage contract as the plain restore (QA-150), re-asserted
        // after the screen switch: the primary screen is what a renderer
        // now sees.
        self.invalidate_visible_screen();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cell::CellFlags;
    use crate::color::{Color, NamedColor};
    use crate::cursor::Cursor;

    fn make_grid_snapshot(cols: usize, rows: usize) -> GridSnapshot {
        GridSnapshot {
            cells: vec![Cell::default(); cols * rows],
            scrollback_cells: Vec::new(),
            scrollback_lines: 0,
            max_scrollback: 1000,
            cols,
            rows,
            wrapped: vec![false; rows],
            scrollback_wrapped: Vec::new(),
            zones: Vec::new(),
            total_lines_scrolled: 0,
        }
    }

    fn make_replay_snapshot(cols: usize, rows: usize) -> TerminalSnapshot {
        let grid = make_grid_snapshot(cols, rows);
        let alt_grid = make_grid_snapshot(cols, rows);

        let mut snap = TerminalSnapshot {
            timestamp: 1_700_000_000_000,
            cols,
            rows,
            grid,
            alt_grid,
            sealed_zone: None,
            alt_screen_active: false,
            cursor: Cursor::default(),
            alt_cursor: Cursor::default(),
            saved_cursor: None,
            hyperlinks: Vec::new(),
            open_hyperlink_id: 0,
            charsets: CharsetSnapshot::default(),
            rep_char: None,
            keyboard_stack: Vec::new(),
            hidden_keyboard_flags: 0,
            hidden_keyboard_stack: Vec::new(),
            unfinished_input: Vec::new(),
            border_sets: Vec::new(),
            border_id: 0,
            saved_border_id: 0,
            saved_dec: SavedDecState::default(),
            alternate_saved: None,
            fg: Color::Named(NamedColor::White),
            bg: Color::Named(NamedColor::Black),
            underline_color: None,
            flags: CellFlags::default(),
            saved_fg: Color::Named(NamedColor::White),
            saved_bg: Color::Named(NamedColor::Black),
            saved_underline_color: None,
            saved_flags: CellFlags::default(),
            title: String::new(),
            title_stack: Vec::new(),
            sixel_display_mode: false,
            attribute_change_extent: AttributeChangeExtent::Rectangle,
            drop_target_reporting: false,
            auto_wrap: true,
            origin_mode: false,
            insert_mode: false,
            reverse_video: false,
            line_feed_new_line_mode: false,
            application_cursor: false,
            application_keypad: false,
            bracketed_paste: false,
            focus_tracking: false,
            mouse_mode: MouseMode::Off,
            mouse_encoding: MouseEncoding::Default,
            use_lr_margins: false,
            left_margin: 0,
            right_margin: cols.saturating_sub(1),
            keyboard_flags: 0,
            modify_other_keys_mode: 0,
            char_protected: false,
            bold_brightening: true,
            scroll_region_top: 0,
            scroll_region_bottom: rows.saturating_sub(1),
            tab_stops: vec![false; cols],
            pending_wrap: false,
            estimated_size_bytes: 0,
        };
        snap.estimated_size_bytes = snap.estimate_size();
        snap
    }

    #[test]
    fn test_replay_snapshot_creation() {
        let snap = make_replay_snapshot(80, 24);
        assert_eq!(snap.cols, 80);
        assert_eq!(snap.rows, 24);
        assert_eq!(snap.grid.cells.len(), 80 * 24);
        assert_eq!(snap.alt_grid.cells.len(), 80 * 24);
        assert!(!snap.alt_screen_active);
        assert_eq!(snap.cursor, Cursor::default());
        assert_eq!(snap.fg, Color::Named(NamedColor::White));
        assert_eq!(snap.bg, Color::Named(NamedColor::Black));
    }

    /// r1-restart-03: a saved file is not trusted. A cursor row far outside
    /// the screen made the next resize loop once per row of the distance.
    #[test]
    fn restored_cursors_outside_the_screen_resize_at_once() {
        for xterm in [false, true] {
            for (cols, rows) in [(80, 24), (80, 10), (40, 30)] {
                let (done, finished) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    let wild = Cursor {
                        col: usize::MAX,
                        row: usize::MAX,
                        ..Cursor::default()
                    };
                    let mut snap = make_replay_snapshot(80, 24);
                    snap.cursor = wild;
                    snap.alt_cursor = wild;
                    snap.saved_cursor = Some(wild);
                    snap.alternate_saved = Some(SavedScreenState {
                        cursor: wild,
                        fg: snap.fg,
                        bg: snap.bg,
                        underline_color: None,
                        flags: CellFlags::default(),
                        border_id: 0,
                        dec: SavedDecState::default(),
                    });
                    let mut term = crate::terminal::Terminal::new(80, 24);
                    term.set_xterm_resize(xterm);
                    term.restore_from_snapshot(snap);
                    assert!(term.cursor.col < 80 && term.cursor.row < 24);
                    assert!(term.alt_cursor.col < 80 && term.alt_cursor.row < 24);
                    term.resize(cols, rows);
                    // The boot restore reads the cursor before it is bounded.
                    let mut snap = make_replay_snapshot(80, 24);
                    snap.cursor = wild;
                    snap.pending_wrap = true;
                    term.restore_for_new_process(snap);
                    done.send(()).unwrap();
                });
                finished
                    .recv_timeout(crate::test_time::TEST_DEADLINE)
                    .unwrap_or_else(|e| panic!("xterm={xterm} {cols}x{rows}: {e}"));
            }
        }
    }

    /// A saved cursor may lie below a shrunk screen: it restores as it was.
    #[test]
    fn restore_keeps_saved_cursors_below_the_screen() {
        let low = Cursor {
            col: 100,
            row: 50,
            ..Cursor::default()
        };
        let mut snap = make_replay_snapshot(80, 24);
        snap.saved_cursor = Some(low);
        let mut term = crate::terminal::Terminal::new(80, 24);
        term.restore_from_snapshot(snap);
        assert_eq!(term.capture_snapshot().saved_cursor, Some(low));
    }

    #[test]
    fn test_replay_snapshot_clone() {
        let snap = make_replay_snapshot(80, 24);
        let cloned = snap.clone();
        assert_eq!(cloned.cols, snap.cols);
        assert_eq!(cloned.rows, snap.rows);
        assert_eq!(cloned.timestamp, snap.timestamp);
        assert_eq!(cloned.grid.cells.len(), snap.grid.cells.len());
        assert_eq!(cloned.alt_grid.cells.len(), snap.alt_grid.cells.len());
        assert_eq!(cloned.cursor, snap.cursor);
        assert_eq!(cloned.fg, snap.fg);
        assert_eq!(cloned.bg, snap.bg);
    }

    #[test]
    fn test_replay_snapshot_size_estimation() {
        let snap = make_replay_snapshot(80, 24);
        let size = snap.estimate_size();
        // Should be at least the size of the cell data
        let min_cells = 80 * 24 * 2 * std::mem::size_of::<Cell>();
        assert!(
            size >= min_cells,
            "estimated size {size} should be >= cell data size {min_cells}"
        );
        assert_eq!(snap.estimated_size_bytes, size);
    }

    #[test]
    fn test_replay_snapshot_with_scrollback() {
        let mut grid = make_grid_snapshot(80, 24);
        grid.scrollback_cells = vec![Cell::default(); 80 * 100];
        grid.scrollback_lines = 100;

        let mut snap = make_replay_snapshot(80, 24);
        snap.grid = grid;
        snap.estimated_size_bytes = snap.estimate_size();

        // Scrollback should increase the estimated size
        let no_scrollback_snap = make_replay_snapshot(80, 24);
        assert!(
            snap.estimated_size_bytes > no_scrollback_snap.estimated_size_bytes,
            "snapshot with scrollback should be larger"
        );
    }

    #[test]
    fn test_replay_snapshot_with_colored_cells() {
        let mut snap = make_replay_snapshot(10, 5);
        // Set some cells to have non-default colors
        snap.grid.cells[0] = Cell::with_colors('A', Color::Rgb(255, 0, 0), Color::Rgb(0, 0, 255));
        snap.grid.cells[1] =
            Cell::with_colors('B', Color::Indexed(196), Color::Named(NamedColor::Green));

        let cloned = snap.clone();
        assert_eq!(cloned.grid.cells[0].c, 'A');
        assert_eq!(cloned.grid.cells[0].fg(), Color::Rgb(255, 0, 0));
        assert_eq!(cloned.grid.cells[0].bg(), Color::Rgb(0, 0, 255));
        assert_eq!(cloned.grid.cells[1].c, 'B');
        assert_eq!(cloned.grid.cells[1].fg(), Color::Indexed(196));
        assert_eq!(cloned.grid.cells[1].bg(), Color::Named(NamedColor::Green));
    }

    #[test]
    fn test_snapshot_round_trips_application_keypad() {
        let mut src = Terminal::new(80, 24);
        src.process(b"\x1b=");
        assert!(src.modes.application_keypad);

        let snap = src.capture_snapshot();
        assert!(snap.application_keypad);

        let mut dst = Terminal::new(80, 24);
        dst.restore_from_snapshot(snap);
        assert!(dst.modes.application_keypad);
    }

    #[test]
    fn test_grid_snapshot_creation() {
        let gs = make_grid_snapshot(120, 40);
        assert_eq!(gs.cols, 120);
        assert_eq!(gs.rows, 40);
        assert_eq!(gs.cells.len(), 120 * 40);
        assert_eq!(gs.wrapped.len(), 40);
        assert_eq!(gs.scrollback_cells.len(), 0);
        assert_eq!(gs.scrollback_lines, 0);
        assert_eq!(gs.max_scrollback, 1000);
        assert_eq!(gs.total_lines_scrolled, 0);
    }

    #[test]
    fn test_grid_snapshot_with_zones() {
        let mut gs = make_grid_snapshot(80, 24);
        gs.zones.push(Zone::new(
            1,
            crate::zone::ZoneType::Prompt,
            0,
            Some(1_700_000_000_000),
        ));
        gs.zones.push(Zone::new(
            2,
            crate::zone::ZoneType::Command,
            1,
            Some(1_700_000_000_001),
        ));
        assert_eq!(gs.zones.len(), 2);

        let cloned = gs.clone();
        assert_eq!(cloned.zones.len(), 2);
        assert_eq!(cloned.zones[0].id, 1);
        assert_eq!(cloned.zones[1].id, 2);
    }
}

/// Round-trip coverage for the `serde` feature's snapshot derives (par-mux.md
/// D3.1): a capture → serialize → deserialize → restore sequence must land in
/// exactly the state a direct restore produces.
#[cfg(all(test, feature = "serde"))]
mod serde_tests {
    use super::*;

    /// Serialize with the capture timestamp zeroed so two captures taken at
    /// different times still compare equal.
    fn normalized_json(snap: &TerminalSnapshot) -> String {
        let mut s = snap.clone();
        s.timestamp = 0;
        serde_json::to_string(&s).expect("snapshot must serialize")
    }

    #[test]
    fn test_snapshot_serde_round_trip_equals_direct_restore() {
        let mut term = Terminal::new(20, 6);
        // Colors, 256-color fg, curly underline, bold — Cell/Color/CellFlags leaves.
        term.process(b"\x1b[1;4:3;38;5;196mred curly\x1b[0m plain");
        // Explicit underline color (Option<Color>) and RGB background.
        term.process(b"\x1b[58;2;10;20;30;48;2;1;2;3mstyled\x1b[0m");
        // Title, mouse tracking + SGR encoding.
        term.process(b"\x1b]0;Replay Title\x07");
        term.process(b"\x1b[?1000h\x1b[?1006h");
        // OSC 133 semantic zones and an OSC 8 hyperlink (NonZeroU32 hyperlink_id).
        term.process(b"\x1b]133;A\x07$ \x1b]133;B\x07cargo build\x1b]133;C\x07");
        term.process(b"\x1b]8;id=3;https://example.com\x07link\x1b]8;;\x07");
        // Wide characters (WIDE_CHAR flag) and enough lines to populate scrollback.
        term.process("日本語 wide\r\n".as_bytes());
        for i in 0..12 {
            term.process(format!("scroll line {i}\r\n").as_bytes());
        }

        let snap = term.capture_snapshot();
        assert!(
            snap.grid.scrollback_cells.len() >= 20 * 6,
            "test setup must push real content into scrollback, got {} cells",
            snap.grid.scrollback_cells.len()
        );

        // Serialize → deserialize reproduces the snapshot exactly.
        let json = serde_json::to_string(&snap).expect("serialize");
        let revived: TerminalSnapshot = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(normalized_json(&snap), normalized_json(&revived));

        // Restoring through the revived snapshot equals a direct restore.
        let mut direct = Terminal::new(20, 6);
        direct.restore_from_snapshot(snap);
        let mut via_serde = Terminal::new(20, 6);
        via_serde.restore_from_snapshot(revived);
        assert_eq!(
            normalized_json(&direct.capture_snapshot()),
            normalized_json(&via_serde.capture_snapshot()),
            "restore via serde round-trip must equal direct restore"
        );
    }
}
