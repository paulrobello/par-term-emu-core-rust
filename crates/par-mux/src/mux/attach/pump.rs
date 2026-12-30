//! The passthrough `Session`'s pump lifecycle: the screen resync, the
//! status-state re-query, the poll loop, stdin draining, and the
//! one-shot reconnect.

use super::*;
use std::io::Write as _;

/// `colors` in place of the colors a terminal holds. Entries from 16 up stay
/// unless `colors` names them, since `HostModes` restores those: no bare
/// `OSC 104`.
fn replaced_colors(colors: &str) -> Vec<u8> {
    let entries: String = (0..16).map(|index| format!(";{index}")).collect();
    format!("\x1b]104{entries}\x07\x1b]110\x07\x1b]111\x07\x1b]112\x07{colors}").into_bytes()
}

/// What gives the host's main screen the pane's keyboard `stack` and `flags`
/// there. Where the client's `old` shadow held a state for that screen the
/// host has it, and pushing again would grow its stack on every redraw.
fn main_screen_keys(
    old: &par_term_emu_core::terminal::Terminal,
    stack: &[u16],
    flags: u16,
) -> String {
    let held = if old.is_alt_screen_active() {
        old.hidden_keyboard_state().is_some()
    } else {
        old.keyboard_flags() != 0 || !old.keyboard_stack().is_empty()
    };
    if held {
        return format!("\x1b[={flags}u");
    }
    let pushes = par_term_emu_core::terminal::keyboard_push_sequences(stack, flags);
    // A bottom entry of 0 stands for what the host already has.
    match pushes.strip_prefix("\x1b[=0u") {
        Some(rest) => rest.to_string(),
        None => pushes,
    }
}

impl Session {
    /// Resync the target pane's screen: the replay body goes to stdout
    /// verbatim (each reply line plus its newline — the draw's absolute
    /// CUP re-places the host cursor, so the write side's final newline
    /// is immaterial). The reply body — the daemon's screen-restore byte
    /// stream, ending with the pane's real cursor CUP — seeds the shadow
    /// emulator verbatim; its tracked cursor becomes the pane's truth the
    /// status draw re-places.
    pub(super) fn resync(&mut self) {
        self.resync_at_grid(conn::terminal_grid());
    }

    pub(super) fn resync_at_grid(&mut self, grid: (u16, u16)) {
        // The shown pane is the window's active pane daemon-side: the
        // seen rule views a window's active pane, and the size report
        // names the whole window. An explicit `-t %N` attach and the
        // reconnect land here without a prior select.
        let _ = self
            .conn
            .send_checked(&format!("select-pane -t {}", self.pane));
        self.redraw_at_grid(grid, false);
    }

    /// Size the shown pane for the host grid and draw it from the daemon's
    /// screen. Selects nothing, so a host resize does not take the active
    /// pane back from another client.
    pub(super) fn redraw_at_grid(&mut self, (cols, rows): (u16, u16), resized: bool) {
        // The grid this pane is sized and drawn for.
        self.drawn_size = Some((cols, rows));
        // A refused replay must not leave the previous pane's fence armed.
        self.output_fence = None;
        self.border_queries = Default::default();
        // Size report against the target pane's window, BEFORE the replay:
        // the handshake's target-less -C sizes only the newest session's
        // active window, and every switch re-enters here — a window
        // restored at another size never re-fit, and the pane's child ran
        // at the stale height (the manual-pass htop report; render mode's
        // switch path has always reported). rows-1: the status row stays
        // reserved below the content region — the same pane grid the
        // shadow emulator is sized to. `-T` declares the connection the
        // attach TUI, so `pane-info` names the pane passthrough shows.
        if rows >= 2 && cols >= 2 {
            let (pane_cols, pane_rows) = super::status_row::pane_grid(cols, rows);
            let _ = self.conn.send_checked(&format!(
                "refresh-client -t {} -C {}x{}{}",
                self.pane,
                pane_cols,
                pane_rows,
                self.conn.tui_declaration()
            ));
            // Another viewer can hold the window smaller than asked.
            self.pane_size = self.read_pane_size();
        }
        let reply = match self
            .conn
            .send_checked(&format!("refresh-client -t {}", self.pane))
        {
            Ok(reply) if reply.ok => reply,
            Ok(reply) => {
                let _ = std::io::stderr()
                    .write_all(format!("par-mux: {}\n", reply.body.join("\n")).as_bytes());
                return;
            }
            Err(err) => {
                let _ = std::io::stderr().write_all(format!("par-mux: {err}\n").as_bytes());
                return;
            }
        };
        // The restore stream ends with the pane's real cursor CUP, so the
        // shadow — which must track the PANE, not the host's post-write
        // drift — feeds it verbatim. A trailing newline appended here
        // parked the shadow one row below the prompt, and every status
        // draw's absolute placement with it (manual-pass cursor bug). The
        // host write below keeps its per-line newlines; the draw's
        // absolute CUP re-places the host cursor regardless.
        let bytes = reply.body.join("\n").into_bytes();
        // The replay describes a fresh terminal: the shadow starts one, and
        // the host is put back below. The old shadow saw what the host did,
        // so it says whether a pane moved the tab stops.
        let reset_tabs =
            self.reporting.take_left_tabs() || has_custom_tab_stops(self.emulator.terminal());
        let (shadow_cols, shadow_rows) = if rows >= 2 && cols >= 2 {
            self.pane_grid(cols, rows)
        } else {
            let (cols, rows) = self.emulator.terminal().size();
            (cols as u16, rows as u16)
        };
        let old = std::mem::replace(
            &mut self.emulator,
            render::PaneEmulator::shadow(shadow_cols, shadow_rows),
        );
        self.emulator.feed(&bytes);
        // The reply names the pane's keyboard state. A daemon that does not
        // say leaves what this client tracked.
        let keys = if let Some((flags, modify_other_keys)) = reply.keyboard {
            // The flags the old shadow holds are on the host already: set
            // those, and push where it holds none, so that the
            // application's pop still ends at none.
            let had = (
                old.terminal().keyboard_flags(),
                old.terminal().modify_other_keys_mode(),
            );
            let mut keys = if had.0 == 0 {
                reporting::pushed_flags(flags)
            } else {
                format!("\x1b[={flags};1u").into_bytes()
            };
            if modify_other_keys != 0 || had.1 != 0 {
                keys.extend_from_slice(format!("\x1b[>4;{modify_other_keys}m").as_bytes());
            }
            self.emulator.feed(&reporting::pushed_flags(flags));
            self.emulator
                .terminal_mut()
                .set_modify_other_keys_mode(modify_other_keys);
            keys
        } else {
            // A dead process's reporting was taken back at its exit.
            let keys = if resized && self.exited.is_none() {
                super::keyboard_restore(old.terminal(), self.emulator.terminal())
            } else {
                Vec::new()
            };
            // The host kept its own stack across the redraw; the shadow
            // starts one, so the application's pop finds the same there.
            if !keys.is_empty() {
                self.emulator
                    .feed(&reporting::pushed_flags(old.terminal().keyboard_flags()));
            }
            self.emulator.feed(&keys);
            keys
        };
        // The main screen's keyboard state, which leaving the alternate
        // screen brings back. A reply that names none leaves the pair the
        // old shadow holds.
        let hidden = reply.hidden_keyboard.clone().or_else(|| {
            // A dead process's reporting was taken back at its exit.
            let held = old.terminal().hidden_keyboard_state();
            let (stack, flags) = held.filter(|_| self.exited.is_none())?;
            Some((stack.to_vec(), flags))
        });
        let mut host_hidden = String::new();
        if let Some((stack, flags)) = hidden {
            if self.emulator.terminal().is_alt_screen_active() {
                self.emulator
                    .terminal_mut()
                    .set_hidden_keyboard_state(&stack, flags);
                host_hidden = main_screen_keys(old.terminal(), &stack, flags);
            }
        }
        // The host kept the pane's colors across the redraw.
        self.emulator.feed(&reporting::colors(old.terminal()));
        let returned = self
            .reporting
            .restore(self.emulator.terminal(), reply.keyboard.is_none());
        self.emulator.feed(&returned);
        // The daemon's word on the program's colors, set before this client
        // saw the pane or reset while it did not.
        let recolor = reply
            .colors
            .as_deref()
            .filter(|colors| *colors != self.emulator.terminal().program_color_sequences())
            .map(replaced_colors)
            .unwrap_or_default();
        self.emulator.feed(&recolor);
        self.note_host_tabs();
        // The reply's export-time generation fences the pane's feed (card
        // 01a20644); a reply without one (a pre-fence daemon) proves no
        // coverage, so the feed stays unfenced rather than trusting a
        // stale fence.
        self.output_fence = reply.generation;
        // Clear before the replay: a switch lands here too, and the new
        // pane's screen must not mix with the previous pane's leftovers
        // (rows the last pane never wrote). The guard cleared at attach;
        // this re-clears per pane-show. The reset rides along: a pane app's
        // DECSTBM reaches the host through passthrough bytes and outlives
        // the daemon that pane ran under — the clear alone leaves it set.
        HOST_SHARED.store(true, std::sync::atomic::Ordering::Relaxed);
        // A pane's history goes to the host once: every later show would
        // append another copy to the host's scrollback.
        let screen;
        let body = if self.history_shown.insert(self.pane.clone()) {
            &reply.body[..]
        } else {
            let whole = reply.body.join("\n");
            screen = [without_history(&whole).to_string()];
            &screen[..]
        };
        let mut replay = passthrough_replay(&[], cols, shadow_rows, reset_tabs);
        // The body enters the alternate screen: this goes to the main one.
        replay.extend_from_slice(host_hidden.as_bytes());
        let mut pane_bytes = body.join("\n").into_bytes();
        pane_bytes.extend_from_slice(&keys);
        // The replay can end inside a sequence the next output completes, so
        // it goes through the filter that output will.
        let target = self.filter_target();
        replay.extend_from_slice(&self.border_queries.feed(&pane_bytes, target).bytes);
        // The client's own, not the pane's: it can restore the host's title,
        // which the filter would drop.
        replay.extend_from_slice(&returned);
        replay.extend_from_slice(&recolor);
        // A redraw of the same pane comes inside the link its program has
        // open, which neither the replay nor the reset before it closes.
        if let Some(link) = super::status_row::open_link(old.terminal()) {
            const CLOSE: &[u8] = b"\x1b]8;;\x1b\\";
            replay.splice(0..0, CLOSE.iter().copied());
            replay.extend_from_slice(link.as_bytes());
            self.emulator.feed(link.as_bytes());
        }
        write_host(&replay);
    }

    /// Whether the daemon answered that it does not know the shown pane.
    fn pane_is_refused(&mut self) -> bool {
        self.conn
            .send_checked(&format!("pane-info -t {}", self.pane))
            .is_ok_and(|reply| !reply.ok)
    }

    fn read_pane_size(&mut self) -> Option<(u16, u16)> {
        let reply = self
            .conn
            .send_checked(&format!("pane-info -t {}", self.pane))
            .ok()
            .filter(|reply| reply.ok)?;
        let row = crate::mux::ipc::PaneInfoRow::parse(reply.body.first()?)?;
        let cells = |n: usize| u16::try_from(n).ok().filter(|&n| n > 0);
        Some((cells(row.size.0)?, cells(row.size.1)?))
    }

    /// A host resize: the pane's size follows, and its screen is drawn again
    /// from the daemon's.
    pub(super) fn follow_host_resize(&mut self, status_dirty: &mut StatusDirty) {
        let signalled = super::lifecycle::take_resize();
        let grid = conn::terminal_grid();
        if self
            .drawn_size
            .is_some_and(|size| signalled || size != grid)
        {
            self.redraw_at_grid(grid, true);
            status_dirty.mark();
        }
    }

    /// Draw the pane again when a layout change gave it another grid. A
    /// change that leaves the grid draws nothing.
    pub(super) fn follow_pane_size(&mut self) {
        if !std::mem::take(&mut self.layout_changed) {
            return;
        }
        let Some(size) = self.read_pane_size() else {
            // Another client killed the shown pane of a split, which no
            // exit announces: show what the window shows now.
            if self.exited.is_none() && self.pane_is_refused() {
                let window = self.window.clone();
                self.attach_window_active_pane(&window);
            }
            return;
        };
        let (cols, rows) = conn::terminal_grid();
        let before = self.pane_grid(cols, rows);
        self.pane_size = Some(size);
        if self.pane_grid(cols, rows) != before {
            self.redraw_at_grid((cols, rows), true);
        }
    }

    /// Record that a pane moved the host's tab stops.
    pub(super) fn note_host_tabs(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        if !HOST_TABS_CHANGED.load(Relaxed) && has_custom_tab_stops(self.emulator.terminal()) {
            HOST_TABS_CHANGED.store(true, Relaxed);
        }
    }

    /// Whether the replay already painted a chunk stamped `generation`:
    /// the daemon's sink dispatch can lag its grid apply, so a chunk
    /// stamped at or before the replay's export generation arrives after
    /// the reply while its bytes sit on the replayed screen. `None` on
    /// either side (a pre-fence daemon) feeds as always.
    pub(super) fn replay_covers(&self, generation: Option<u64>) -> bool {
        let (Some(generation), Some(fence)) = (generation, self.output_fence) else {
            return false;
        };
        let covered = generation <= fence;
        if covered {
            render::trace_input(format_args!(
                "drop pane {} (gen {generation} <= replay fence {fence})",
                self.pane
            ));
        }
        covered
    }

    /// Re-read the status-line state. Against a daemon advertising
    /// `client-snapshot v1`, one `client-snapshot -t <window>` round trip
    /// (the ENH-043 render-mode shape, card 01a1216d4780); any refusal —
    /// the feature missing, the tracked window unknown, transport
    /// failure, a stale window the daemon no longer knows — runs the
    /// legacy per-fact round, the spelling that also discovers `window`
    /// from pane-info. Returns true only when the daemon confirms that
    /// no sessions remain.
    pub(super) fn refresh_status(&mut self) -> bool {
        if !self.window.is_empty()
            && self.conn.has_command_feature("client-snapshot", "v1")
            && self.refresh_status_snapshot()
        {
            return false;
        }
        self.refresh_status_legacy()
    }

    /// The single-round-trip refresh. False when the daemon refused the
    /// snapshot (transport failure, unknown/stale tracked window, unknown
    /// version) — the caller falls back to the legacy round, which
    /// re-derives the tracked window. The pane's exit state is
    /// event-driven (`%pane-exited` / `%pane-respawned`); the snapshot
    /// body carries no exit fact.
    fn refresh_status_snapshot(&mut self) -> bool {
        let reply = match self.conn.send_checked_timeout(
            &format!("client-snapshot -t {}", self.window),
            super::status::STATUS_TIMEOUT,
        ) {
            Ok(reply) => reply,
            Err(_) => return false,
        };
        if !reply.ok {
            return false;
        }
        let mut body = reply.body.iter();
        if body.next().map(|l| l.trim_end()) != Some("snapshot 1") {
            return false;
        }
        self.session_id = None;
        self.session_name.clear();
        self.workspaces.clear();
        self.active_workspace = None;
        self.session_workspace = None;
        self.pane_title.clear();
        let mut agents = 0usize;
        for line in body {
            let Some((kind, rest)) = line.split_once(' ') else {
                continue;
            };
            match kind {
                "workspace" => {
                    let mut parts = rest.splitn(3, ' ');
                    let (Some(id), Some(marker)) = (parts.next(), parts.next()) else {
                        continue;
                    };
                    let name = parts.next().unwrap_or_default();
                    if marker == "*" {
                        self.active_workspace = Some(id.to_string());
                    }
                    self.workspaces.push((id.to_string(), name.to_string()));
                }
                "session" => {
                    let mut parts = rest.splitn(4, ' ');
                    let (Some(id), Some(marker)) = (parts.next(), parts.next()) else {
                        continue;
                    };
                    if marker == "*" {
                        // The owner session row's shape is
                        // `session $N * <ws> <name>`: the ws is the
                        // bracket target (the TUI audit's F1 — the
                        // displayed session's workspace, not the daemon's
                        // active one).
                        let ws = parts.next();
                        let name = parts.next().unwrap_or_default().to_string();
                        self.session_id = Some(id.to_string());
                        self.session_name = name;
                        self.session_workspace = ws.map(str::to_string);
                    }
                }
                "pane" => {
                    let (pane, title) = rest.split_once(' ').unwrap_or((rest, ""));
                    if pane == self.pane.as_str() {
                        self.pane_title = title.to_string();
                    }
                }
                "agent" => match rest.split_whitespace().next() {
                    Some(pane) if pane == self.pane.as_str() => agents += 1,
                    _ => {}
                },
                _ => {}
            }
        }
        self.agents = agents;
        true
    }

    /// The shown pane's window and exit state from `pane-info`. False when
    /// the daemon does not know the pane.
    pub(super) fn read_pane_info(&mut self) -> bool {
        let Some(reply) = self
            .conn
            .send_checked(&format!("pane-info -t {}", self.pane))
            .ok()
            .filter(|reply| reply.ok)
        else {
            return false;
        };
        if let Some(row) = reply
            .body
            .first()
            .and_then(|l| crate::mux::ipc::PaneInfoRow::parse(l))
        {
            self.window = row.window;
            self.exited = row.exited;
        }
        true
    }

    /// The legacy per-fact re-read: pane-info, the session owner scan,
    /// the workspace roster, pane-title, list-agents.
    fn refresh_status_legacy(&mut self) -> bool {
        self.read_pane_info();
        let name = std::mem::take(&mut self.session_name);
        let known = self.session_id.take().map(|id| (id, name));
        if let Ok(reply) = self.conn.send_checked("list-sessions") {
            if reply.ok {
                if reply.body.is_empty() {
                    return true;
                }
                for line in &reply.body {
                    let Some((sid, name)) = parse_session_line(line) else {
                        continue;
                    };
                    if let Ok(windows) = self.conn.send_checked(&format!("list-windows -t {sid}")) {
                        if windows
                            .body
                            .iter()
                            .any(|l| l.split_whitespace().next() == Some(self.window.as_str()))
                        {
                            self.session_id = Some(sid);
                            self.session_name = name;
                            break;
                        }
                        if !windows.ok {
                            break;
                        }
                    }
                }
                // No session owns a closed window: the view stays in the one
                // it was in while that is listed, so the window chords have
                // somewhere to start.
                if self.session_id.is_none() {
                    let listed = |(id, _): &(String, String)| {
                        reply
                            .body
                            .iter()
                            .filter_map(|l| parse_session_line(l))
                            .find(|(sid, _)| sid == id)
                    };
                    if let Some((sid, name)) = known.as_ref().and_then(listed) {
                        self.session_id = Some(sid);
                        self.session_name = name;
                    }
                }
            }
        }
        // The workspace roster for the status line's workspaces segment.
        // Ids sort as `+N` strings here; the daemon already lists in id
        // order, so the reply order IS id order.
        if let Ok(reply) = self.conn.send_checked("list-workspaces") {
            if reply.ok {
                let rows: Vec<(String, String, bool)> = reply
                    .body
                    .iter()
                    .filter_map(|l| parse_workspace_line(l))
                    .collect();
                self.workspaces = rows
                    .iter()
                    .map(|(id, name, _)| (id.clone(), name.clone()))
                    .collect();
                self.active_workspace = rows
                    .iter()
                    .find(|(_, _, active)| *active)
                    .map(|(id, _, _)| id.clone());
            }
        }
        if let Some(title) = self
            .conn
            .send_checked(&format!("pane-title -t {}", self.pane))
            .ok()
            .filter(|reply| reply.ok)
            .map(|reply| reply.body.join(" "))
        {
            self.pane_title = title;
        }
        self.agents = self
            .conn
            .send_checked("list-agents")
            .ok()
            .filter(|reply| reply.ok)
            .map(|reply| {
                reply
                    .body
                    .iter()
                    .filter(|l| l.split_whitespace().next() == Some(self.pane.as_str()))
                    .count()
            })
            .unwrap_or(0);
        false
    }

    /// The pump: forward daemon pushes to stdout, stdin bytes to the pane,
    /// route the prefix, keep the status row current.
    pub(super) fn pump(&mut self, probe: conn::HostProbe) -> PumpOutcome {
        let mut features = probe.cell_borders;
        self.report_border_features(features);
        let mut filter = super::input::BorderProbeInput {
            awaiting_da1: probe.awaiting_border_da1,
            until: probe
                .awaiting_border_da1
                .then(|| std::time::Instant::now() + super::REPLY_WAIT),
            ..Default::default()
        };
        let mut stdin = Stdin::new_with_primer(probe.primer);
        // The attach has just drawn for the size it read.
        super::lifecycle::take_resize();
        let outcome = self.pump_loop(&mut stdin, &mut filter, &mut features);
        // The status row's DECSTBM reservation must not outlive the
        // session: reset the scroll region and unhide whatever the pane
        // left hidden on EVERY exit path (detach, %exit, socket close).
        // Raw mode itself is the guard's business; these are the bytes the
        // client is responsible for.
        self.restore_region();
        outcome
    }

    /// Reset the host terminal state the session (or the pane app's own
    /// passthrough bytes) left borrowed, on every exit path.
    pub(super) fn restore_region(&self) {
        // Ended while stopped: the terminal is someone else's by now.
        if super::lifecycle::suspended() {
            return;
        }
        let reset = passthrough_exit_reset(
            conn::terminal_grid().0,
            has_custom_tab_stops(self.emulator.terminal()),
        );
        write_host(&reset);
    }

    /// Set the host up again and draw the pane as on a return to it: the
    /// screen from the daemon's, the reporting from the shadow's.
    pub(super) fn resume_after_stop(&mut self) {
        write_host(TITLE_SAVE);
        TITLE_SAVED.store(true, std::sync::atomic::Ordering::Relaxed);
        let (cols, rows) = self.emulator.terminal().size();
        let fresh = render::PaneEmulator::shadow(cols as u16, rows as u16);
        let shadow = std::mem::replace(&mut self.emulator, fresh);
        // The record outlives the shadow a resize replaced. A finished
        // process has none, and its shadow still names it.
        let title = match self.reporting.shown.title() {
            Some(title) => title.to_vec(),
            None if self.reporting.shown.untitled => Vec::new(),
            None => shadow.terminal().title().as_bytes().to_vec(),
        };
        let modes = std::mem::take(&mut self.reporting.shown);
        // A finished process gets nothing back.
        if self.exited.is_none() {
            self.reporting.returning = Some(reporting::Hidden {
                emulator: shadow,
                modes,
            });
        }
        self.redraw_at_grid(conn::terminal_grid(), false);
        if !title.is_empty() {
            write_host(&[b"\x1b]2;".as_slice(), &title, b"\x07"].concat());
        }
    }

    /// Probe replies that missed the launch deadline.
    fn report_late_host_replies(&mut self, filter: &mut super::input::BorderProbeInput) {
        let (background, cell_pixels) = (filter.background.take(), filter.cell_pixels.take());
        if background.is_none() && cell_pixels.is_none() {
            return;
        }
        self.conn.report_host(background, cell_pixels);
        // The cell size went with the host grid: the pane's own follows.
        if cell_pixels.is_some() {
            self.redraw_at_grid(conn::terminal_grid(), true);
            self.draw_status();
        }
    }

    fn report_border_features(
        &mut self,
        features: Option<par_term_emu_core::cell_borders::CellBorderFeatures>,
    ) {
        if self
            .conn
            .has_command_feature("set-client-cell-borders", "features")
        {
            let _ = self
                .conn
                .send_forget(&super::render::cell_borders::report_command(
                    &self.pane, features,
                ));
        }
    }

    fn pump_loop(
        &mut self,
        stdin: &mut Stdin,
        filter: &mut super::input::BorderProbeInput,
        features: &mut Option<par_term_emu_core::cell_borders::CellBorderFeatures>,
    ) -> PumpOutcome {
        let mut status_dirty = StatusDirty::dirty();
        // Periodic status redraw (~0.5 s): a full-screen pane app can wipe
        // the reserved bottom row or reset the host's scroll margins (the
        // manual-pass htop report) — one small absolute-CUP run restores
        // the bar without tracking the app's terminal writes.
        const STATUS_REDRAW_POLLS: u32 = 32;
        let mut status_polls = 0u32;
        loop {
            if super::lifecycle::pending_signal().is_some() {
                return PumpOutcome::Detached;
            }
            if super::lifecycle::take_stop() {
                use super::lifecycle::Stopped;
                match super::lifecycle::stop(super::TerminalGuard::give_back_host) {
                    Stopped::SetUp => {
                        if !super::TerminalGuard::resume() {
                            return PumpOutcome::Detached;
                        }
                        // The redraw covers a resize made while stopped.
                        super::lifecycle::take_resize();
                        self.resume_after_stop();
                        self.report_border_features(*features);
                        status_dirty.mark();
                    }
                    Stopped::CarryOn => {}
                    Stopped::End => return PumpOutcome::Detached,
                }
            }
            // 1. Drain daemon pushes, for one poll at most: the host writes
            //    block, and a pane that prints faster than the host takes it
            //    must not keep stdin and the signals waiting.
            let drain_until = std::time::Instant::now() + POLL;
            while std::time::Instant::now() < drain_until {
                match self.conn.try_recv() {
                    Ok(event) => {
                        if !self.handle_event(&event, &mut status_dirty) {
                            return PumpOutcome::DaemonExited;
                        }
                    }
                    Err(crossbeam_channel::TryRecvError::Empty) => break,
                    Err(crossbeam_channel::TryRecvError::Disconnected) => {
                        // Socket closed: %exit delivered, eviction, or
                        // process death. One reconnect-and-requery; a
                        // client that cannot reattach reports the close.
                        let (prefix, pending) = (self.prefix, self.prefix_pending);
                        let mut interrupted = || {
                            super::lifecycle::pending_signal().is_some()
                                || stdin.ends_while_waiting(prefix, pending)
                        };
                        if let Err(ended) = self.reconnect(&mut interrupted) {
                            return ended;
                        }
                        self.report_border_features(*features);
                        break;
                    }
                }
            }

            // 2. Drain stdin (prefix routing, chunked forward). A flip of
            //    the prefix-armed state marks the status dirty so the
            //    row's cue paints immediately, not on the next periodic
            //    redraw.
            let prefix_before = self.prefix_pending;
            let previous_pane = self.pane.clone();
            if self.pump_stdin(stdin, filter, features) {
                return PumpOutcome::Detached;
            }
            let held = filter.expire(std::time::Instant::now());
            if !held.is_empty() && self.route_bytes(&held) {
                return PumpOutcome::Detached;
            }
            self.flush_expired_keys(std::time::Instant::now());
            if self.pane != previous_pane {
                self.report_border_features(*features);
            }
            if self.prefix_pending != prefix_before {
                status_dirty.mark();
            }

            // 3. Status line redraw when something marked it dirty — or
            //    the host grid changed since the last draw (a resize, or
            //    ConPTY's geometry settling late). A reload's flash cue
            //    rides this path (route_bytes set it) and clears after
            //    about a second of polls, so the next normal redraw
            //    restores the plain status line.
            self.follow_host_resize(&mut status_dirty);
            self.follow_pane_size();
            if status_dirty.needs_redraw() || self.size_changed() || self.flash.is_some() {
                self.age_flash();
                status_dirty.clear();
                status_polls = 0;
                if self.refresh_status() {
                    return PumpOutcome::SessionEnded;
                }
                self.draw_status();
            } else {
                status_polls += 1;
                if status_polls >= STATUS_REDRAW_POLLS {
                    status_polls = 0;
                    self.draw_status();
                }
            }

            // 4. Wait for the next push — and HANDLE it: an event that
            //    arrived during the wait is consumed here, and discarding
            //    it would drop the pane's %output bytes. Route it through
            //    the same handler; a Disconnected surfaces on the next
            //    pass's drain.
            if let Ok(event) = self.conn.recv_timeout(POLL) {
                if !self.handle_event(&event, &mut status_dirty) {
                    return PumpOutcome::DaemonExited;
                }
            }
        }
    }

    /// One reconnect-and-requery after a connection loss: re-handshake on
    /// the same socket, verify the pane still exists (a held pane keeps
    /// its id, a gone one is left for where the exit cascade lands), and
    /// resync. `Err` is how the pump ends: nothing is left to show, the
    /// daemon is really gone or too busy to take the connection, or
    /// `interrupted` ended the wait, which is a detach.
    pub(super) fn reconnect(
        &mut self,
        interrupted: &mut dyn FnMut() -> bool,
    ) -> Result<(), PumpOutcome> {
        // A respawn may have gone unseen while the connection was down.
        self.dead_reset = false;
        self.reporting.clear();
        let mut conn =
            conn::AttachConn::reconnect(&self.socket_path, interrupted).map_err(|err| match err
                .kind()
            {
                std::io::ErrorKind::Interrupted => PumpOutcome::Detached,
                _ if crate::mux::client::is_not_taken(&err) => PumpOutcome::DaemonBusy,
                _ => PumpOutcome::ConnectionClosed,
            })?;
        conn.report_host_as(&self.conn);
        self.conn = conn;
        let _replay = self.conn.drain_pending_events();
        // The exit state too: it may have changed while disconnected.
        if self.read_pane_info() {
            self.resync();
            self.refresh_status();
            self.draw_status();
            Ok(())
        } else {
            self.land_on_survivor()
        }
    }

    /// The shown pane went while the connection was down: show the marked
    /// pane where the exit cascade lands.
    fn land_on_survivor(&mut self) -> Result<(), PumpOutcome> {
        let lost = |_| PumpOutcome::ConnectionClosed;
        let window = super::targets::cascade_landing(
            &mut self.conn,
            self.session_id.as_deref(),
            self.session_workspace.as_deref(),
        )
        .map_err(lost)?;
        let Some(window) = window else {
            // A lost connection answers nothing too.
            self.conn.send_checked("list-sessions").map_err(lost)?;
            return Err(PumpOutcome::SessionEnded);
        };
        let panes = self
            .conn
            .send_checked(&format!("list-panes -t {window}"))
            .map_err(lost)?;
        let pane = super::targets::marked_pane(&panes.body, &window)
            .map_err(|_| PumpOutcome::ConnectionClosed)?;
        self.window = window;
        // Nothing of the gone pane is kept for a return to it.
        self.exited = Some(None);
        self.switch_to_pane(&pane);
        Ok(())
    }

    /// Read available stdin bytes and route them. Returns true on detach
    /// or stdin EOF.
    fn pump_stdin(
        &mut self,
        stdin: &mut Stdin,
        filter: &mut super::input::BorderProbeInput,
        features: &mut Option<par_term_emu_core::cell_borders::CellBorderFeatures>,
    ) -> bool {
        loop {
            match stdin.read_available() {
                None => return false,
                Some(Ok(bytes)) if bytes.is_empty() => {
                    self.flush_keys();
                    return true; // EOF
                }
                Some(Ok(bytes)) => {
                    let bytes = filter.feed(&bytes);
                    if let Some(report) = filter.report.take() {
                        *features = Some(report);
                        self.report_border_features(*features);
                    }
                    self.report_late_host_replies(filter);
                    if self.route_bytes(&bytes) {
                        return true;
                    }
                }
                Some(Err(err)) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    // A nonblocking host terminal's idle signal is not a
                    // detach (card 01a11d9687d4); the reader retries it,
                    // this arm keeps a stray one from detaching too.
                    return false;
                }
                Some(Err(_)) => return true,
            }
        }
    }
}
