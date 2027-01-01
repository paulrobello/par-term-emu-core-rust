//! Layout and geometry operations: splits, selection, zoom, pane and window
//! moves, resizes, client metrics, and the `mutate_layout` choke point
//! every layout-shape edit goes through (ARC-090).

use super::{ClientView, FocusSource, MuxTree, MuxWindow, SeenFocus, SplitSpawn};
use crate::mux::ids::{PaneId, SessionId, WindowId, WorkspaceId};
use crate::mux::layout::{
    LayoutPreset, LayoutTree, PaneChrome, ResizeDirection, SplitDirection, MAX_LAYOUT_DEPTH,
};
use crate::mux::pane::{MuxError, MuxPane};
use par_term_emu_core::color::Color;
use std::path::Path;

impl MuxTree {
    /// Split `target`'s area in two and spawn a new pane in the other half.
    ///
    /// tmux's `split-window`: the new pane divides the target's extent along
    /// `direction`, receiving `new_share` of it (the `-p` percentage), and
    /// becomes the window's active pane. Afterwards every pane terminal in
    /// the window is resized to the new geometry — the layout is the source
    /// of truth for pane extents, and the terminals follow it.
    pub fn split_pane(
        &mut self,
        target: PaneId,
        direction: SplitDirection,
        new_share: f32,
        command: Option<&str>,
    ) -> Result<PaneId, MuxError> {
        self.split_pane_in_window(target, direction, new_share, command, None)
            .map(|(pane_id, _)| pane_id)
    }

    /// [`Self::split_pane`] also reporting the window the new pane landed
    /// in — the dispatcher's form, so its `%layout-change` broadcast names
    /// the window without re-deriving it after the fact. `cwd` is the
    /// `split-window -c` start directory; `None` keeps the factory-wide
    /// default and the caller owns the gone-directory degrade.
    ///
    /// One-shot form of the two-phase flow for callers that already hold
    /// the tree exclusively.
    pub fn split_pane_in_window(
        &mut self,
        target: PaneId,
        direction: SplitDirection,
        new_share: f32,
        command: Option<&str>,
        cwd: Option<&Path>,
    ) -> Result<(PaneId, WindowId), MuxError> {
        let plan = self.begin_split(target, direction, new_share, cwd, false)?;
        let pane = self.spawn_from(
            &plan.pane_id,
            plan.cols,
            plan.rows,
            command,
            &plan.context(),
        );
        self.complete_split(plan, pane?)
    }

    /// Phase 1 of `split-window`: resolve the target's window, snapshot its
    /// geometry and session environment, reserve the pane id.
    pub fn begin_split(
        &mut self,
        target: PaneId,
        direction: SplitDirection,
        new_share: f32,
        cwd: Option<&Path>,
        before: bool,
    ) -> Result<SplitSpawn, MuxError> {
        let window_id = self
            .window_of_pane(target)
            .ok_or(MuxError::NoSuchPane(target))?;
        // Before anything spawns, so a refused split orphans no process.
        self.check_split_depth(window_id, target, None)?;
        let (cols, rows) = {
            let window = self.windows.get(&window_id).expect("just found");
            (window.cols, window.rows)
        };
        let pane_id = self.ids.next_pane();
        let session = self
            .session_of_window(window_id)
            .and_then(|id| self.sessions.get(&id));
        Ok(SplitSpawn {
            pane_id,
            window_id,
            target,
            direction,
            new_share,
            before,
            detached: false,
            cols,
            rows,
            session: session.map(|s| (s.id, s.name.clone())),
            env: session.map(|s| s.env.clone()),
            cwd: cwd.map(Path::to_owned),
        })
    }

    /// Phase 3 of `split-window`: insert the pane and re-shape the layout.
    /// The target pane (or its window) may be gone after the unlocked
    /// spawn; the pane is killed and the error reported rather than leaking
    /// a live PTY.
    pub fn complete_split(
        &mut self,
        plan: SplitSpawn,
        pane: MuxPane,
    ) -> Result<(PaneId, WindowId), MuxError> {
        let SplitSpawn {
            pane_id,
            window_id,
            target,
            direction,
            new_share,
            before,
            detached,
            cols: _,
            rows: _,
            session: _,
            env: _,
            cwd: _,
        } = plan;
        // `LayoutTree::split_pane`'s ratio is the fraction kept by `first`
        // (the target), while the command speaks in the NEW pane's share.
        // `-b` instead puts the NEW pane in `first`: split at the new
        // pane's share and swap the two leaves, which lands the new pane
        // left/above with exactly its `-p` share.
        // The target (or its window) may be gone: validate before the
        // insert so a failure leaves the tree untouched.
        if self.window_of_pane(target) != Some(window_id) {
            self.kills.kill(pane);
            return Err(MuxError::NoSuchPane(target));
        }
        // Another split may have deepened the target since the plan.
        if let Err(err) = self.check_split_depth(window_id, target, None) {
            self.kills.kill(pane);
            return Err(err);
        }
        self.panes.insert(pane_id, pane);
        // Through the choke point: it ends the zoom that would hide the
        // new pane, indexes the new pane (ARC-096), and re-fits every
        // terminal to the new geometry.
        self.mutate_layout(window_id, |window| {
            let placed = if before {
                window
                    .layout
                    .split_pane(target, pane_id, direction, new_share)
                    .and_then(|_| window.layout.swap_pane(target, pane_id))
            } else {
                window
                    .layout
                    .split_pane(target, pane_id, direction, 1.0 - new_share)
            };
            placed.expect("the target is a leaf of this window, checked above");
            if !detached {
                window.active = pane_id;
            }
            Ok(())
        })?;
        Ok((pane_id, window_id))
    }

    /// Refuse a split at `target` that would push its window's layout past
    /// [`MAX_LAYOUT_DEPTH`]; `leaving` is a pane removed first.
    fn check_split_depth(
        &self,
        window_id: WindowId,
        target: PaneId,
        leaving: Option<PaneId>,
    ) -> Result<(), MuxError> {
        let Some(window) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let mut layout = window.layout.clone();
        if let Some(pane) = leaving {
            let _ = layout.remove_pane(pane);
        }
        match layout.leaf_depth(target) {
            Some(depth) if depth >= MAX_LAYOUT_DEPTH => Err(MuxError::LayoutTooDeep(target)),
            _ => Ok(()),
        }
    }

    /// Make `pane` its window's active pane, returning the window — the
    /// dispatcher's `%layout-change` target.
    pub fn select_pane(&mut self, pane: PaneId) -> Result<WindowId, MuxError> {
        let window_id = self
            .window_of_pane(pane)
            .ok_or(MuxError::NoSuchPane(pane))?;
        let mut unzoomed = false;
        {
            let window = self
                .windows
                .get_mut(&window_id)
                .expect("window_of_pane only returns live windows");
            window.active = pane;
            // Selecting another pane reveals the layout — tmux unzooms on
            // the switch; selecting the zoomed pane itself keeps the zoom.
            if window.zoomed.is_some_and(|z| z != pane) {
                window.zoomed = None;
                unzoomed = true;
            }
        }
        if unzoomed {
            self.sync_pane_sizes(window_id);
        }
        Ok(window_id)
    }

    /// Swap two panes' positions within their window, returning it — the
    /// dispatcher's `%layout-change` target.
    ///
    /// tmux's `swap-pane` exchanges panes inside one window; panes in
    /// different windows have no shared split structure to trade places in.
    /// Both terminals are resized to their traded geometry.
    pub fn swap_panes(&mut self, target: PaneId, source: PaneId) -> Result<WindowId, MuxError> {
        let window_id = self
            .window_of_pane(target)
            .ok_or(MuxError::NoSuchPane(target))?;
        if self.window_of_pane(source).is_none() {
            return Err(MuxError::NoSuchPane(source));
        }
        self.mutate_layout(window_id, |window| {
            if !window.layout.pane_ids().contains(&source) {
                return Err(MuxError::PanesInDifferentWindows(target, source));
            }
            window
                .layout
                .swap_pane(target, source)
                .map_err(|_| MuxError::PanesInDifferentWindows(target, source))?;
            Ok(window_id)
        })
    }

    /// Rebuild `window`'s layout as `preset` over its panes in their
    /// current order, returning the window — the dispatcher's
    /// `%layout-change` target.
    pub fn apply_layout_preset(
        &mut self,
        window: WindowId,
        preset: LayoutPreset,
    ) -> Result<WindowId, MuxError> {
        self.mutate_layout(window, |w| {
            let panes = w.layout.pane_ids();
            w.layout = LayoutTree::for_preset(&panes, preset);
            Ok(())
        })?;
        Ok(window)
    }

    /// Toggle `pane`'s zoom (`resize-pane -Z`): zooming resizes its
    /// terminal and PTY to the full window grid (less the window's declared
    /// chrome); unzooming re-fits every
    /// pane to the layout, which the zoom never edited — the exact prior
    /// geometry. Zooming a different pane moves the zoom to it. The Ok
    /// payload is the pane's window — the dispatcher's `%layout-change`
    /// target.
    pub fn zoom_pane(&mut self, pane: PaneId) -> Result<WindowId, MuxError> {
        let window_id = self
            .window_of_pane(pane)
            .ok_or(MuxError::NoSuchPane(pane))?;
        {
            let window = self
                .windows
                .get_mut(&window_id)
                .expect("window_of_pane only returns live windows");
            window.zoomed = if window.zoomed == Some(pane) {
                None
            } else {
                Some(pane)
            };
        }
        self.sync_pane_sizes(window_id);
        Ok(window_id)
    }

    /// `break-pane -s %N`: move `pane` out of its window into a new
    /// window appended to the same session, which becomes the session's
    /// active window (tmux's behavior). The pane's process, terminal,
    /// and title all move with it — the move is pure layout surgery, so
    /// nothing is re-spawned. The new window inherits the source
    /// window's grid size, and the pane's terminal is re-fitted to that
    /// full extent. The source window closes when the pane was its last
    /// one; the session cannot die that way — the new window is
    /// inserted before the source is dropped, so the cascade in
    /// `Self::drop_empty_window` never finds an empty session. The Ok
    /// payload is `(new window, source window, whether the source
    /// window closed)`.
    pub fn break_pane(
        &mut self,
        pane: PaneId,
        name: &str,
    ) -> Result<(WindowId, WindowId, bool), MuxError> {
        let source_window = self
            .window_of_pane(pane)
            .ok_or(MuxError::NoSuchPane(pane))?;
        let session_id = self
            .session_of_window(source_window)
            .ok_or(MuxError::NoSuchWindow(source_window))?;
        let (cols, rows) = {
            let window = self
                .windows
                .get(&source_window)
                .expect("window_of_pane only returns live windows");
            (window.cols, window.rows)
        };
        let only_pane = self
            .windows
            .get(&source_window)
            .expect("window_of_pane only returns live windows")
            .layout
            == LayoutTree::leaf(pane);

        // The new window exists before the pane leaves the source, so an
        // only-pane break never leaves the session windowless. Inserting
        // it re-homes the pane's index entry first; the source's removal
        // below then leaves that entry alone.
        let window_id = self.ids.next_window();
        self.insert_window(
            session_id,
            MuxWindow {
                id: window_id,
                name: crate::mux::strip_controls(name).into_owned(),
                layout: LayoutTree::leaf(pane),
                active: pane,
                cols,
                rows,
                zoomed: None,
                chrome: Default::default(),
            },
        );
        {
            let session = self
                .sessions
                .get_mut(&session_id)
                .expect("checked directly above");
            session.active = session.windows.len() - 1;
        }

        let source_closed = if only_pane {
            self.drop_empty_window(source_window);
            true
        } else {
            self.mutate_layout(source_window, |window| {
                window.layout.remove_pane(pane).expect("not the only pane");
                if window.active == pane {
                    window.active = window.layout.pane_ids()[0];
                }
                Ok(())
            })?;
            false
        };
        // A fresh, unzoomed window around the pane — a fit, not a mutation.
        self.sync_pane_sizes(window_id);
        Ok((window_id, source_window, source_closed))
    }

    /// `join-pane -s %N -t %M`: move `source` next to `target` — into
    /// `target`'s window when the panes live in different ones, the
    /// `split-window` arrangement rule (`-h` beside, `-v`/default
    /// below) and `-p` share applied to the moved pane. The moved pane
    /// becomes the destination window's active pane, like a split's new
    /// pane does. The source window closes when the pane was its last
    /// one — and that cascade CAN reach the session (the destination
    /// belongs to whichever window `target` lives in, so nothing
    /// backstops the source's session). The Ok payload is
    /// `(destination window, source window, whether the source window
    /// closed, the session removed by the cascade)`.
    pub fn join_pane(
        &mut self,
        source: PaneId,
        target: PaneId,
        direction: SplitDirection,
        new_share: f32,
    ) -> Result<(WindowId, WindowId, bool, Option<SessionId>), MuxError> {
        let source_window = self
            .window_of_pane(source)
            .ok_or(MuxError::NoSuchPane(source))?;
        if source == target {
            return Err(MuxError::SamePane(source));
        }
        let target_window = self
            .window_of_pane(target)
            .ok_or(MuxError::NoSuchPane(target))?;
        let only_pane = self
            .windows
            .get(&source_window)
            .expect("window_of_pane only returns live windows")
            .layout
            == LayoutTree::leaf(source);
        // Refused before anything moves; `source` leaving the same window
        // can make the target shallower.
        let leaving = (source_window == target_window).then_some(source);
        self.check_split_depth(target_window, target, leaving)?;
        let remove_source = |window: &mut MuxWindow| {
            window
                .layout
                .remove_pane(source)
                .expect("not the only pane");
            if window.active == source {
                window.active = window.layout.pane_ids()[0];
            }
        };
        let place_source = |window: &mut MuxWindow| {
            window
                .layout
                .split_pane(target, source, direction, new_share)
                .expect("target pane exists in its own window");
            window.active = source;
        };

        if source_window == target_window {
            if only_pane {
                // The target lives in the same single-pane window, so it
                // is the source itself — rejected above. Unreachable.
                return Err(MuxError::SamePane(source));
            }
            // One mutation, so no pane re-fits to the transient layout
            // between the removal and the re-split.
            self.mutate_layout(target_window, |window| {
                remove_source(window);
                place_source(window);
                Ok(())
            })?;
            return Ok((target_window, source_window, false, None));
        }

        let mut removed_session = None;
        if only_pane {
            removed_session = self.drop_empty_window(source_window);
        } else {
            self.mutate_layout(source_window, |window| {
                remove_source(window);
                Ok(())
            })?;
        }
        self.mutate_layout(target_window, |window| {
            place_source(window);
            Ok(())
        })?;
        Ok((target_window, source_window, only_pane, removed_session))
    }

    /// `move-window -s @N -t <index>`: move `window_id` to `index` in
    /// its session's window list, clamping out-of-range positions to
    /// the ends. The active window is tracked by identity, not
    /// position — the window that was active stays active after the
    /// list moves.
    pub fn move_window(&mut self, window_id: WindowId, index: usize) -> Result<(), MuxError> {
        let session = self
            .session_of_window(window_id)
            .and_then(|id| self.sessions.get_mut(&id))
            .ok_or(MuxError::NoSuchWindow(window_id))?;
        let active_window = session.windows.get(session.active).copied();
        let pos = session
            .windows
            .iter()
            .position(|w| *w == window_id)
            .expect("the index names this window's session");
        session.windows.remove(pos);
        let insert_at = index.min(session.windows.len());
        session.windows.insert(insert_at, window_id);
        if let Some(active) = active_window {
            session.active = session
                .windows
                .iter()
                .position(|w| *w == active)
                .expect("the active window is in the list");
        }
        Ok(())
    }

    /// `swap-window -s @A -t @B`: exchange the two windows' positions in
    /// their session's window list. Same session only — a swap across
    /// sessions changes window ownership, a different operation than a
    /// reorder. The active window is tracked by identity, not position.
    pub fn swap_windows(&mut self, a: WindowId, b: WindowId) -> Result<(), MuxError> {
        for id in [a, b] {
            if !self.windows.contains_key(&id) {
                return Err(MuxError::NoSuchWindow(id));
            }
        }
        if a == b {
            return Ok(());
        }
        let session_id = match (self.session_of_window(a), self.session_of_window(b)) {
            (Some(sa), Some(sb)) if sa == sb => sa,
            _ => return Err(MuxError::WindowsInDifferentSessions(a, b)),
        };
        let session = self
            .sessions
            .get_mut(&session_id)
            .ok_or(MuxError::WindowsInDifferentSessions(a, b))?;
        let active_window = session.windows.get(session.active).copied();
        let pos_a = session
            .windows
            .iter()
            .position(|w| *w == a)
            .expect("the index names this window's session");
        let pos_b = session
            .windows
            .iter()
            .position(|w| *w == b)
            .expect("the index names this window's session");
        session.windows.swap(pos_a, pos_b);
        if let Some(active) = active_window {
            session.active = session
                .windows
                .iter()
                .position(|w| *w == active)
                .expect("the active window is in the list");
        }
        Ok(())
    }

    /// Grow `pane` by `cells` through the divider on the pressed side
    /// (tmux's `-L`/`-R`/`-U`/`-D`: resize left = the pane's LEFT border
    /// moves left = the pane grows; every direction grows), and the panes
    /// touching that boundary absorb the whole delta — panes beyond it
    /// never move, whatever split nesting the boundary's sides carry (the
    /// manual-pass wrong-divider report: the old nearest-ancestor walk
    /// moved a different split's divider in right-leaning trees). A pane
    /// spanning the pressed side grows through its OPPOSITE divider
    /// instead (the T4.C edge rule); only a pane with no divider at all
    /// on the axis is an error, not a no-op. Pane terminals are resized
    /// to the new geometry. The Ok payload is the pane's window — the
    /// dispatcher's `%layout-change` target.
    pub fn resize_pane(
        &mut self,
        pane: PaneId,
        direction: ResizeDirection,
        cells: u32,
    ) -> Result<WindowId, MuxError> {
        let window_id = self
            .window_of_pane(pane)
            .ok_or(MuxError::NoSuchPane(pane))?;
        self.mutate_layout(window_id, |window| {
            let rects = window
                .layout
                .geometry(0, 0, window.cols as usize, window.rows as usize);
            let Some(rect) = rects.iter().find(|g| g.pane == pane) else {
                return Err(MuxError::NoSuchPane(pane));
            };
            let (axis, target_in_first, extent_new, extent_old) = match direction {
                ResizeDirection::Left => (
                    SplitDirection::Vertical,
                    false,
                    (rect.width + cells as usize).min(window.cols as usize),
                    rect.width,
                ),
                ResizeDirection::Right => (
                    SplitDirection::Vertical,
                    true,
                    (rect.width + cells as usize).min(window.cols as usize),
                    rect.width,
                ),
                ResizeDirection::Up => (
                    SplitDirection::Horizontal,
                    false,
                    (rect.height + cells as usize).min(window.rows as usize),
                    rect.height,
                ),
                ResizeDirection::Down => (
                    SplitDirection::Horizontal,
                    true,
                    (rect.height + cells as usize).min(window.rows as usize),
                    rect.height,
                ),
            };
            // The pressed flag picks the boundary (the pane's edge on that
            // side) and which way it moves; the toward walk moves only
            // that boundary, and the panes touching it absorb the delta.
            let delta = (extent_new as i64 - extent_old as i64) as i32;
            let axis_extent = match axis {
                SplitDirection::Vertical => window.cols as usize,
                SplitDirection::Horizontal => window.rows as usize,
            };
            let mut next = window.layout.clone();
            // The pressed side's divider first; a pane spanning the pressed
            // side (its edge there is the window's) grows through its
            // OPPOSITE divider instead — the T4.C rule the second-pane
            // resize test pins, tmux's edge fallback.
            let walked =
                next.set_leaf_extent_toward(pane, axis, delta, axis_extent, target_in_first);
            let walked = match walked {
                Ok(crate::mux::layout::ExtentOutcome::SpansAxis) => {
                    next.set_leaf_extent_toward(pane, axis, delta, axis_extent, !target_in_first)
                }
                other => other,
            };
            match walked {
                Ok(crate::mux::layout::ExtentOutcome::Adjusted) => {}
                Ok(crate::mux::layout::ExtentOutcome::SpansAxis) => {
                    return Err(MuxError::PaneNotResizable(pane));
                }
                Err(_) => return Err(MuxError::NoSuchPane(pane)),
            }
            window.layout = next;
            Ok(window_id)
        })
    }

    /// Set `pane`'s absolute width and/or height (tmux's `resize-pane -x`/
    /// `-y`), moving the pane's innermost enclosing split of the matching
    /// orientation — the renderer-driven form par-term sends.
    ///
    /// Either bound may be `None` (only the given axis is set). A pane with
    /// no enclosing split along a requested axis — one that already spans
    /// the window there — is an error, not a no-op: there is no divider to
    /// move. All-or-nothing: when either requested axis fails, neither is
    /// applied. Pane terminals are resized to the new geometry. The Ok
    /// payload is the pane's window — the dispatcher's `%layout-change`
    /// target.
    pub fn resize_pane_absolute(
        &mut self,
        pane: PaneId,
        cols: Option<u16>,
        rows: Option<u16>,
    ) -> Result<WindowId, MuxError> {
        let window_id = self
            .window_of_pane(pane)
            .ok_or(MuxError::NoSuchPane(pane))?;
        self.mutate_layout(window_id, |window| {
            let mut next = window.layout.clone();
            Self::set_leaf_extents(
                &mut next,
                pane,
                cols,
                rows,
                window.cols as usize,
                window.rows as usize,
            )?;
            window.layout = next;
            Ok(window_id)
        })
    }

    /// Set `pane`'s extent along one or both axes by walking its
    /// enclosing splits — the shared body of `resize-pane`'s relative and
    /// absolute forms. `None` skips that axis. Targets arrive pre-clamped
    /// to the window extent; the walk maps a pane that spans the axis (no
    /// divider to move) to `PaneNotResizable` and an absent pane to
    /// `NoSuchPane`.
    fn set_leaf_extents(
        layout: &mut crate::mux::layout::LayoutTree,
        pane: PaneId,
        cols: Option<u16>,
        rows: Option<u16>,
        window_cols: usize,
        window_rows: usize,
    ) -> Result<(), MuxError> {
        let bounds = [
            (cols, SplitDirection::Vertical, window_cols),
            (rows, SplitDirection::Horizontal, window_rows),
        ];
        for (bound, axis, extent) in bounds {
            let Some(cells) = bound else { continue };
            match layout.set_leaf_extent(pane, axis, cells, extent) {
                Ok(crate::mux::layout::ExtentOutcome::Adjusted) => {}
                Ok(crate::mux::layout::ExtentOutcome::SpansAxis) => {
                    return Err(MuxError::PaneNotResizable(pane));
                }
                Err(_) => return Err(MuxError::NoSuchPane(pane)),
            }
        }
        Ok(())
    }

    /// Set a window's extent and re-fit every pane terminal to the
    /// re-divided geometry.
    ///
    /// The landing point of the window-size policy (par-mux.md Phase 4
    /// T4.C): the identity-less `refresh-client -C WxH` resizes directly,
    /// and the per-connection path lands here with the viewers' minimum.
    pub fn resize_window(
        &mut self,
        window_id: WindowId,
        cols: u16,
        rows: u16,
    ) -> Result<(), MuxError> {
        let window = self
            .windows
            .get_mut(&window_id)
            .ok_or(MuxError::NoSuchWindow(window_id))?;
        window.cols = cols;
        window.rows = rows;
        self.sync_pane_sizes(window_id);
        Ok(())
    }

    /// [`Self::resize_window`] that also sets the window's reserved per-pane
    /// chrome — the identity-less (embedder/test) `refresh-client -C … -I`
    /// path, where no [`ClientView`] merge applies.
    pub fn resize_window_with_chrome(
        &mut self,
        window_id: WindowId,
        cols: u16,
        rows: u16,
        chrome: PaneChrome,
    ) -> Result<(), MuxError> {
        self.windows
            .get_mut(&window_id)
            .ok_or(MuxError::NoSuchWindow(window_id))?
            .chrome = chrome;
        self.resize_window(window_id, cols, rows)
    }

    /// Record the client's per-cell pixel size and re-fit every pane to it.
    ///
    /// `refresh-client -p WxH`'s landing point: the cell size is the one
    /// renderer metric every pane shares (grid extents differ per pane, the
    /// font does not), so it is held daemon-wide and every pane's terminal,
    /// PTY `TIOCGWINSZ`, and image cell-span math re-derive from it (the
    /// cell-pixel resize `sync_pane_sizes` drives per pane). Latest report
    /// wins, matching the `-C` grid-size policy.
    pub fn set_client_cell_pixels(&mut self, cell_w: u16, cell_h: u16) {
        self.client_cell_pixels = Some((cell_w, cell_h));
        let window_ids: Vec<WindowId> = self.windows.keys().copied().collect();
        for window_id in window_ids {
            self.sync_pane_sizes(window_id);
        }
    }

    /// Record `client_id`'s sizing contribution — the grid it reported via
    /// `refresh-client -C` and the window it is displaying — and re-fit the
    /// windows the smallest-attached-client rule governs.
    ///
    /// Returns the windows whose extent actually changed (a grow or shrink
    /// under the new minimum), so the caller broadcasts `%layout-change`
    /// only for those. Extents are clamped positive: a sub-minimum report
    /// that would make the window 0 wide/tall cannot land.
    pub fn set_client_view(
        &mut self,
        client_id: u64,
        window: WindowId,
        cols: u16,
        rows: u16,
        chrome: PaneChrome,
    ) -> Vec<WindowId> {
        let view = ClientView {
            window,
            sized_for: window,
            cols: cols.max(1),
            rows: rows.max(1),
            chrome,
        };
        let (previous_window, updated) = match self.client_views.get(&client_id) {
            Some(previous) => (Some(previous.window), *previous == view),
            None => (None, false),
        };
        // IMP-005: the window's viewer count is about to go 0 -> 1 — no
        // view names it yet (a switching client's old view names the other
        // window) — so remember the resting extent a last-viewer exit
        // restores.
        if !self.client_views.values().any(|view| view.window == window) {
            self.note_pre_viewer_extent(window);
        }
        self.client_views.insert(client_id, view);
        if updated {
            return Vec::new();
        }
        // Only the windows the change can move: the displayed one and, when
        // the view switched windows, the one it left.
        let mut candidates = vec![window];
        if let Some(previous_window) = previous_window {
            if previous_window != window {
                candidates.push(previous_window);
            }
        }
        self.refit_reported_windows(&candidates)
    }

    /// Place `client_id`'s seen focus on `window` when `source` outranks
    /// what placed the current one. A selection always lands. A targeted
    /// report lands unless the client's own selection put the focus on
    /// another live window — a report still in flight from before the
    /// switch is stale. A target-less report only fills an empty (or
    /// target-less) focus. A focus on a window that no longer exists
    /// yields to anything.
    pub(crate) fn set_client_focus(
        &mut self,
        client_id: u64,
        window: WindowId,
        source: FocusSource,
    ) {
        let lands = match self.client_focus.get(&client_id) {
            None => true,
            Some(current) if !self.windows.contains_key(&current.window) => true,
            Some(current) => match source {
                FocusSource::Selection => true,
                FocusSource::Report => {
                    current.source != FocusSource::Selection || current.window == window
                }
                FocusSource::Fallback => current.source == FocusSource::Fallback,
            },
        };
        if !lands {
            return;
        }
        let source = match self.client_focus.get(&client_id) {
            // An acknowledging report keeps the selection's pin.
            Some(current)
                if current.window == window && current.source == FocusSource::Selection =>
            {
                FocusSource::Selection
            }
            _ => source,
        };
        self.client_focus
            .insert(client_id, SeenFocus { window, source });
    }

    /// A shared-selection follow moved `client_id`'s view to `window`:
    /// the focus moves with it, past any pin, but only at report rank —
    /// a client that does not follow (passthrough) re-places it with its
    /// next report of what it actually shows.
    fn follow_client_focus(&mut self, client_id: u64, window: WindowId) {
        self.client_focus.insert(
            client_id,
            SeenFocus {
                window,
                source: FocusSource::Report,
            },
        );
    }

    /// The window `client_id` shows for the seen rule: its focus, else
    /// (no focus yet, or its window died) the window its size report
    /// names.
    pub(crate) fn client_focus_window(&self, client_id: u64) -> Option<WindowId> {
        self.client_focus
            .get(&client_id)
            .map(|focus| focus.window)
            .filter(|window| self.windows.contains_key(window))
            .or_else(|| self.client_views.get(&client_id).map(|view| view.window))
    }

    /// Window-scoped viewer identities and independent minimum-size owners.
    /// Ties use the lowest connection id so unchanged minima stay deterministic.
    pub(crate) fn viewer_status_tokens(&self, window: WindowId) -> String {
        let mut views: Vec<_> = self
            .client_views
            .iter()
            .filter(|(_, view)| view.window == window)
            .collect();
        views.sort_by_key(|(id, _)| **id);
        let sizing = || {
            views
                .iter()
                .filter(|(id, view)| self.sizes_window(**id, view))
        };
        let col = sizing().min_by_key(|(id, view)| (view.cols, **id));
        let row = sizing().min_by_key(|(id, view)| (view.rows, **id));
        let identity = |id: u64| {
            format!(
                "{}:{id}",
                if self.streaming_mirrors.contains_key(&id) {
                    "stream"
                } else {
                    "attach"
                }
            )
        };
        let cols = col
            .map(|(id, _)| identity(**id))
            .unwrap_or_else(|| "-".into());
        let rows = row
            .map(|(id, _)| identity(**id))
            .unwrap_or_else(|| "-".into());
        let viewers = views
            .iter()
            .filter(|(id, _)| !self.streaming_mirrors.contains_key(id))
            .map(|(id, _)| identity(**id))
            .collect::<Vec<_>>()
            .join(",");
        format!("constraint_cols={cols} constraint_rows={rows} viewers={viewers}")
    }

    /// Whether `view`'s size constrains the window it displays. An attach
    /// TUI measures its report for one window (the session strip's row
    /// differs by workspace) and reports again on every follow, so applying
    /// the old size to the new window resizes that window twice. Other
    /// clients may never report again, so their size follows them.
    fn sizes_window(&self, client_id: u64, view: &ClientView) -> bool {
        view.sized_for == view.window || !self.attach_tuis.contains(&client_id)
    }

    /// The pane a plain viewer shows: the zoomed pane of its focused
    /// window, else that window's active pane.
    fn viewed_pane(&self, client_id: u64) -> Option<PaneId> {
        let window = self.window(self.client_focus_window(client_id)?)?;
        Some(window.zoomed.unwrap_or(window.active))
    }

    /// How many clients currently view each pane — the seen rule's slot. A
    /// plain viewer counts toward the zoomed pane of its focused window,
    /// else that window's active pane; a streaming mirror toward the one
    /// pane it mirrors, whichever window its size report sized. The
    /// per-pane complement of the window-scoped
    /// [`Self::viewer_status_tokens`].
    pub(crate) fn viewer_counts(&self) -> std::collections::HashMap<PaneId, usize> {
        let mut counts: std::collections::HashMap<PaneId, usize> = std::collections::HashMap::new();
        for client_id in self.client_views.keys() {
            let pane = match self.streaming_mirrors.get(client_id) {
                Some(pane) => Some(*pane),
                None => self.viewed_pane(*client_id),
            };
            if let Some(pane) = pane {
                *counts.entry(pane).or_default() += 1;
            }
        }
        counts
    }

    /// How many attach TUIs ([`Self::declare_attach_tui`]) show `pane`:
    /// the slot [`Self::viewer_counts`] reads, restricted to the
    /// connections that declared themselves.
    pub(crate) fn tui_viewer_count(&self, pane: PaneId) -> usize {
        self.attach_tuis
            .iter()
            .filter(|client_id| self.viewed_pane(**client_id) == Some(pane))
            .count()
    }

    /// Record that `client_id` declared itself the attach TUI
    /// (`refresh-client -T`), until it disconnects.
    pub(crate) fn declare_attach_tui(&mut self, client_id: u64) {
        self.attach_tuis.insert(client_id);
    }

    /// Drop `client_id`'s sizing contribution and re-fit the window it was
    /// displaying — the disconnect path: with the constraining report gone
    /// the window may grow to the remaining viewers' minimum.
    pub fn clear_client_view(&mut self, client_id: u64) -> Vec<WindowId> {
        self.set_client_cell_borders(client_id, None);
        self.client_graphics_off.remove(&client_id);
        self.client_focus.remove(&client_id);
        self.streaming_mirrors.remove(&client_id);
        self.attach_tuis.remove(&client_id);
        let removed = self.client_views.remove(&client_id);
        self.refresh_client_graphics();
        let Some(removed) = removed else {
            return Vec::new();
        };
        self.refit_reported_windows(&[removed.window])
    }

    /// Point every tracked client view displaying a window of `session_id`
    /// at `window_id` — the shared-selection follow for a tab switch: all
    /// render clients attached to the session display its (new) active
    /// window. A streaming mirror shows the one pane it named, so its view
    /// stays (`move_mirror_view`). Returns the windows whose extent changed
    /// under the moved contributions.
    pub fn follow_session_window(
        &mut self,
        session_id: SessionId,
        window: WindowId,
    ) -> Vec<WindowId> {
        // The windows the moved viewers leave (each re-fits to the minimum
        // of whoever is still attached, if anyone) plus the target.
        let mut candidates = vec![window];
        let ids: Vec<u64> = self
            .client_views
            .iter()
            .filter(|(id, view)| {
                !self.streaming_mirrors.contains_key(id) && {
                    self.window(view.window)
                        .is_some_and(|w| self.session_of_window(w.id) == Some(session_id))
                        && view.window != window
                }
            })
            .map(|(id, view)| {
                candidates.push(view.window);
                *id
            })
            .collect();
        // IMP-005: capture the target's resting extent before the first
        // moved viewer lands on it (the moved views still name their old
        // windows here, so this is the true 0 -> 1 check).
        if !self.client_views.values().any(|view| view.window == window) {
            self.note_pre_viewer_extent(window);
        }
        for id in ids {
            if let Some(view) = self.client_views.get_mut(&id) {
                view.window = window;
            }
            self.follow_client_focus(id, window);
        }
        self.refit_reported_windows(&candidates)
    }

    /// Point every tracked client view displaying a window of
    /// `workspace_id`'s sessions at `window` — the shared-selection follow
    /// for a workspace switch, streaming mirrors excepted. Returns the windows
    /// whose extent changed, the ones the viewers left included.
    pub fn follow_workspace_views(
        &mut self,
        workspace_id: WorkspaceId,
        window: WindowId,
    ) -> Vec<WindowId> {
        let session_ids: Vec<SessionId> = self
            .workspace(workspace_id)
            .map(|ws| ws.sessions.clone())
            .unwrap_or_default();
        let mut candidates = vec![window];
        let ids: Vec<u64> = self
            .client_views
            .iter()
            .filter(|(id, view)| {
                !self.streaming_mirrors.contains_key(id)
                    && view.window != window
                    && self
                        .session_of_window(view.window)
                        .is_some_and(|s| session_ids.contains(&s))
            })
            .map(|(id, view)| {
                candidates.push(view.window);
                *id
            })
            .collect();
        for id in ids {
            self.set_client_view_keep_size(id, window);
        }
        self.refit_reported_windows(&candidates)
    }

    /// Record that `client_id` is a streaming mirror of `pane` and move its
    /// size report there ([`Self::move_mirror_view`]).
    pub(crate) fn attach_streaming_mirror(
        &mut self,
        client_id: u64,
        pane: PaneId,
    ) -> Vec<WindowId> {
        self.streaming_mirrors.insert(client_id, pane);
        self.refresh_client_graphics();
        self.move_mirror_view(client_id, pane)
    }

    /// Move a streaming mirror's size report to the window of `pane`, the
    /// pane it names, keeping its size. Returns the windows whose extent
    /// changed. A connection with no report, or one already on that window,
    /// changes nothing: the mirror names its pane once a second.
    pub(crate) fn move_mirror_view(&mut self, client_id: u64, pane: PaneId) -> Vec<WindowId> {
        let (Some(window), Some(left)) = (
            self.window_of_pane(pane),
            self.client_views.get(&client_id).map(|view| view.window),
        ) else {
            return Vec::new();
        };
        if left == window {
            return Vec::new();
        }
        self.set_client_view_keep_size(client_id, window);
        self.refit_reported_windows(&[window, left])
    }

    /// Move one client's view pointer without re-deriving extents from its
    /// stored report (the follow paths size the target window from ALL
    /// moved contributions at once, not client by client).
    fn set_client_view_keep_size(&mut self, client_id: u64, window: WindowId) {
        if !self.client_views.values().any(|view| view.window == window) {
            self.note_pre_viewer_extent(window);
        }
        match self.client_views.get_mut(&client_id) {
            Some(view) => {
                view.window = window;
            }
            None => return,
        }
        self.follow_client_focus(client_id, window);
    }

    /// Record `window`'s current extent the moment its viewer count is
    /// about to go 0 -> 1: the extent a last-viewer exit restores
    /// (IMP-005). Callers check that no client view names the window yet.
    fn note_pre_viewer_extent(&mut self, window: WindowId) {
        if let Some(win) = self.windows.get(&window) {
            self.pre_viewer_extents
                .entry(window)
                .or_insert((win.cols, win.rows, win.chrome));
        }
    }

    /// Re-fit every window a client view names, for a tree that took over
    /// the views of another one (`load-layout`): the extent each window has
    /// now is what its last viewer leaving restores. Returns the windows
    /// whose extent changed.
    pub(crate) fn refit_viewed_windows(&mut self) -> Vec<WindowId> {
        let mut viewed: Vec<WindowId> = self.client_views.values().map(|v| v.window).collect();
        viewed.sort_unstable_by_key(|w| w.0);
        viewed.dedup();
        for window in &viewed {
            self.note_pre_viewer_extent(*window);
        }
        self.refit_reported_windows(&viewed)
    }

    /// Re-fit every window in `candidates` to the componentwise minimum of
    /// its viewers' reported sizes and the merge of their declared chrome
    /// (tmux `window-size smallest`, per window): every viewer sees the
    /// whole window, and a larger viewer pads the space past it. Only the
    /// views [`Self::sizes_window`] accepts take part. A window
    /// with no viewers is left at its current extent and chrome (it re-fits
    /// when next displayed); a window whose minimum and chrome equal its
    /// current ones is left alone — the idempotence that keeps repeated
    /// identical reports and the follow moves from looping. A chrome-only
    /// change (a border toggle at an unchanged host size) re-fits too: the
    /// pane PTYs shrink or grow by the ring.
    fn refit_reported_windows(&mut self, candidates: &[WindowId]) -> Vec<WindowId> {
        // Every caller got here by adding, moving or dropping a client view.
        self.refresh_client_graphics();
        let mut resized = Vec::new();
        for window_id in candidates {
            let mut cols: Option<u16> = None;
            let mut rows: Option<u16> = None;
            let mut chrome = PaneChrome::default();
            let mut viewed = false;
            for (client_id, view) in &self.client_views {
                if view.window != *window_id {
                    continue;
                }
                viewed = true;
                if self.sizes_window(*client_id, view) {
                    cols = Some(cols.map_or(view.cols, |c: u16| c.min(view.cols)));
                    rows = Some(rows.map_or(view.rows, |r: u16| r.min(view.rows)));
                    chrome = chrome.merge(view.chrome);
                }
            }
            let (Some(cols), Some(rows)) = (cols, rows) else {
                // IMP-005: the viewer set emptied — the last viewer
                // withdrew, or a follow moved every viewer off. Restore the
                // extent the window had before any viewer constrained it, so
                // a transient controller's `--size` cannot pin a window
                // nobody displays. A window never viewed keeps the
                // leave-as-is rule (it re-fits when next displayed). Viewers
                // that have yet to report leave it as it is too.
                if viewed {
                    continue;
                }
                if let Some((cols, rows, chrome)) = self.pre_viewer_extents.remove(window_id) {
                    let changed = self.window(*window_id).is_some_and(|win| {
                        win.cols != cols || win.rows != rows || win.chrome != chrome
                    });
                    if changed {
                        if let Some(window) = self.windows.get_mut(window_id) {
                            window.chrome = chrome;
                        }
                        let _ = self.resize_window(*window_id, cols, rows);
                        resized.push(*window_id);
                    }
                }
                continue;
            };
            let changed = self
                .window(*window_id)
                .map(|win| win.cols != cols || win.rows != rows || win.chrome != chrome)
                .unwrap_or(false);
            if changed {
                if let Some(window) = self.windows.get_mut(window_id) {
                    window.chrome = chrome;
                }
                let _ = self.resize_window(*window_id, cols, rows);
                resized.push(*window_id);
            }
        }
        resized
    }

    /// Record the client's theme colors and apply them to every pane
    /// terminal — the OSC 10/11 answer path. Each half is set only when
    /// reported; panes created later inherit at insert. Never persisted.
    pub fn set_client_colors(&mut self, fg: Option<Color>, bg: Option<Color>) {
        if fg.is_some() {
            self.client_fg = fg;
        }
        if bg.is_some() {
            self.client_bg = bg;
        }
        let fg = self.client_fg;
        let bg = self.client_bg;
        for pane in self.panes.values_mut() {
            pane.with_terminal_mut(|term| {
                term.set_host_default_colors(fg, bg);
            });
        }
    }

    fn cell_border_features(
        &self,
        session: SessionId,
    ) -> Option<par_term_emu_core::cell_borders::CellBorderFeatures> {
        self.client_cell_borders
            .values()
            .filter_map(|&(id, f)| (id == session).then_some(f))
            .reduce(|a, b| a & b)
    }

    pub(crate) fn set_client_cell_borders(
        &mut self,
        id: u64,
        report: Option<(
            SessionId,
            par_term_emu_core::cell_borders::CellBorderFeatures,
        )>,
    ) {
        let old = match report {
            Some(report) => self.client_cell_borders.insert(id, report),
            None => self.client_cell_borders.remove(&id),
        };
        if old == report {
            return;
        }
        for session in [
            old.map(|r| r.0)
                .filter(|id| Some(*id) != report.map(|r| r.0)),
            report.map(|r| r.0),
        ]
        .into_iter()
        .flatten()
        {
            let features = self.cell_border_features(session);
            if let Some(session) = self.sessions.get(&session) {
                for pane in session
                    .windows
                    .iter()
                    .filter_map(|id| self.windows.get(id))
                    .flat_map(MuxWindow::panes)
                    .filter_map(|id| self.panes.get(&id))
                {
                    pane.with_terminal_mut(|term| term.set_cell_border_features(features));
                }
            }
        }
    }

    /// Record `client_id`'s inline-graphics preference for one session, or
    /// withdraw it (`None`). Only `off` is stored: a connection that reports
    /// `on` counts the same as one that reports nothing.
    pub(crate) fn set_client_graphics(
        &mut self,
        client_id: u64,
        report: Option<(SessionId, bool)>,
    ) {
        match report {
            Some((session, false)) => self.client_graphics_off.insert(client_id, session),
            _ => self.client_graphics_off.remove(&client_id),
        };
        self.refresh_client_graphics();
    }

    /// Re-derive which sessions have inline graphics off and switch the pane
    /// terminals of those that changed. A session is off when at least one
    /// connection is attached to it (a view of one of its windows, or a
    /// mirror of one of its panes) and every attached connection reported
    /// `off` for it.
    pub(super) fn refresh_client_graphics(&mut self) {
        if self.client_graphics_off.is_empty() && self.graphics_off_sessions.is_empty() {
            return;
        }
        let viewed = self
            .client_views
            .iter()
            .filter_map(|(id, view)| Some((*id, self.session_of_window(view.window)?)));
        let mirrored = self.streaming_mirrors.iter().filter_map(|(id, pane)| {
            Some((*id, self.session_of_window(self.window_of_pane(*pane)?)?))
        });
        let attached: Vec<(u64, SessionId)> = viewed.chain(mirrored).collect();
        let mut off: std::collections::HashSet<SessionId> =
            attached.iter().map(|&(_, session)| session).collect();
        for (client_id, session) in &attached {
            if self.client_graphics_off.get(client_id) != Some(session) {
                off.remove(session);
            }
        }
        for session_id in off.symmetric_difference(&self.graphics_off_sessions) {
            let enabled = !off.contains(session_id);
            if let Some(session) = self.sessions.get(session_id) {
                for pane in session
                    .windows
                    .iter()
                    .filter_map(|id| self.windows.get(id))
                    .flat_map(MuxWindow::panes)
                    .filter_map(|id| self.panes.get(&id))
                {
                    pane.with_terminal_mut(|term| term.set_graphics_enabled(enabled));
                }
            }
        }
        self.graphics_off_sessions = off;
    }

    /// Give a pane entering `session` the client state that session holds.
    pub(super) fn configure_pane_client_state(&self, pane: &MuxPane, session: Option<SessionId>) {
        let graphics = !session.is_some_and(|id| self.graphics_off_sessions.contains(&id));
        pane.with_terminal_mut(|term| {
            term.set_graphics_enabled(graphics);
            term.set_cell_borders(true);
            term.set_cell_border_features(session.and_then(|id| self.cell_border_features(id)));
        });
    }

    /// Apply the recorded cell pixel size to one just-inserted pane — the
    /// creation paths that build the window around the pane and never
    /// re-fit through [`Self::sync_pane_sizes`]. A no-op until a client
    /// has reported, so fresh daemons spawn with the construction default.
    pub(super) fn apply_cell_pixels(&mut self, pane_id: PaneId, cols: u16, rows: u16) {
        if let Some((cell_w, cell_h)) = self.client_cell_pixels {
            if let Some(pane) = self.panes.get_mut(&pane_id) {
                let (resized, batch) =
                    pane.resize_with_cell_pixels_deferred(cols, rows, cell_w, cell_h);
                if let Err(err) = resized {
                    if !pane.dead() {
                        log::warn!(
                            "par-mux: resize of pane {pane_id} to {cols}x{rows} failed: {err}"
                        );
                    }
                }
                self.defer_observer_batch(batch);
            }
        }
        let (fg, bg) = (self.client_fg, self.client_bg);
        if fg.is_some() || bg.is_some() {
            if let Some(pane) = self.panes.get(&pane_id) {
                pane.with_terminal_mut(|term| {
                    term.set_host_default_colors(fg, bg);
                });
            }
        }
    }

    /// The single entry for layout-shape mutations (ARC-090): run `f` on
    /// the window, then end any zoom and re-fit every pane terminal. On
    /// `Err` the window must be untouched, so the zoom and sizes stay as
    /// they were — `f` validates before it edits.
    ///
    /// `f` holds `&mut MuxWindow` borrowed from the tree, so it cannot call
    /// other tree methods; resolve lookups such as `window_of_pane` first.
    ///
    /// The pane → window index is maintained here (ARC-096): panes the
    /// edit added map to this window, and panes it removed are dropped
    /// unless they already map elsewhere (a move re-homes the pane in its
    /// destination first).
    pub(super) fn mutate_layout<R>(
        &mut self,
        window_id: WindowId,
        f: impl FnOnce(&mut MuxWindow) -> Result<R, MuxError>,
    ) -> Result<R, MuxError> {
        let window = self
            .windows
            .get_mut(&window_id)
            .ok_or(MuxError::NoSuchWindow(window_id))?;
        let before = window.panes();
        let out = f(window)?;
        let after = window.panes();
        self.reindex_window_panes(window_id, &before, &after);
        self.end_layout_mutation(window_id);
        #[cfg(test)]
        self.assert_indexes_consistent();
        Ok(out)
    }

    /// Bring the pane → window index in line with one window's pane set
    /// changing from `before` to `after`.
    fn reindex_window_panes(&mut self, window_id: WindowId, before: &[PaneId], after: &[PaneId]) {
        for pane in before {
            if !after.contains(pane) && self.pane_window.get(pane) == Some(&window_id) {
                self.pane_window.remove(pane);
            }
        }
        let session = self.session_of_window(window_id);
        for pane in after {
            if self.pane_window.insert(*pane, window_id) != Some(window_id) {
                if let Some(pane) = self.panes.get(pane) {
                    self.configure_pane_client_state(pane, session);
                }
            }
        }
    }

    /// The post-step of [`Self::mutate_layout`] alone, for a mutation
    /// already applied outside a closure (the kill cascade's removal).
    fn end_layout_mutation(&mut self, window_id: WindowId) {
        if let Some(window) = self.windows.get_mut(&window_id) {
            window.zoomed = None;
        }
        self.sync_pane_sizes(window_id);
        // A mirrored pane may have left its session with this edit.
        self.refresh_client_graphics();
    }

    /// Resize every pane terminal (and PTY) in `window_id` to the window's
    /// current layout geometry — the step every extent-affecting mutation
    /// ends with, so the terminals `capture-pane` reads and clients render
    /// agree with the layout string the server broadcasts.
    ///
    /// A pane whose PTY cannot be resized (its child is gone) does not fail
    /// the structural mutation around it — the same best-effort treatment
    /// [`Self::kill_pane`] gives pane teardown. The terminal itself, which
    /// is what capture and rendering read, always resizes.
    ///
    /// Each PTY is the pane's rect less the window's declared chrome
    /// ([`PaneChrome::pty_size_beside`]) — the reserve-border-lines model: the
    /// render client paints the content inset by the same chrome, so the
    /// pane's last row and column are never cropped under its border ring.
    pub(crate) fn sync_pane_sizes(&mut self, window_id: WindowId) {
        let Some(window) = self.windows.get(&window_id) else {
            return;
        };
        let zoomed = window.zoomed;
        let chrome = window.chrome;
        let (window_cols, window_rows) = (window.cols as usize, window.rows as usize);
        let geometry = window
            .layout
            .geometry(0, 0, window.cols as usize, window.rows as usize);
        for pane_geometry in geometry {
            if let Some(pane) = self.panes.get_mut(&pane_geometry.pane) {
                // A reported cell pixel size rides every re-fit, so grid
                // changes keep XTWINOPS/TIOCGWINSZ/image-span math correct
                // instead of reverting to the construction default. A
                // zoomed pane takes the full window grid (less the chrome) instead of its
                // layout cell.
                // A zoomed pane has no neighbour: no divider is painted on it.
                let (rect_width, rect_height, right, below) = if zoomed == Some(pane_geometry.pane)
                {
                    (window_cols, window_rows, false, false)
                } else {
                    (
                        pane_geometry.width,
                        pane_geometry.height,
                        pane_geometry.x + pane_geometry.width < window_cols,
                        pane_geometry.y + pane_geometry.height < window_rows,
                    )
                };
                let (width, height) = chrome.pty_size_beside(
                    u16::try_from(rect_width).unwrap_or(u16::MAX),
                    u16::try_from(rect_height).unwrap_or(u16::MAX),
                    right,
                    below,
                );
                let (resized, batch) = match self.client_cell_pixels {
                    Some((cell_w, cell_h)) => {
                        pane.resize_with_cell_pixels_deferred(width, height, cell_w, cell_h)
                    }
                    None => pane.resize_deferred(width, height),
                };
                // Best-effort (see above), but visible. A held-dead pane's
                // PTY resize outcome is irrelevant, so it stays quiet.
                if let Err(err) = resized {
                    if !pane.dead() {
                        log::warn!(
                            "par-mux: resize of pane {} to {width}x{height} failed: {err}",
                            pane_geometry.pane
                        );
                    }
                }
                // Delivered after the tree lock drops (see
                // `pending_observer_batches`).
                self.defer_observer_batch(batch);
            }
        }
    }

    /// Make `window_id` its session's active window.
    ///
    /// The session is derived from the window itself — a client targets
    /// `@window_id` directly, the way `select-pane -t %pane_id` already does.
    pub fn select_window(&mut self, window_id: WindowId) -> Result<(), MuxError> {
        if !self.windows.contains_key(&window_id) {
            return Err(MuxError::NoSuchWindow(window_id));
        }
        let session = self
            .session_of_window(window_id)
            .and_then(|id| self.sessions.get_mut(&id))
            .ok_or(MuxError::NoSuchWindow(window_id))?;
        let index = session
            .windows
            .iter()
            .position(|w| *w == window_id)
            .expect("the index names this window's session");
        session.active = index;
        Ok(())
    }
}
