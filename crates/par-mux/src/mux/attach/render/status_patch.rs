//! `handle_event`'s payload-patch arms: events that carry their own fact
//! patch the cached status state in place instead of re-querying.

use super::WindowSession;

impl WindowSession {
    /// A pane's title changed.
    pub(super) fn on_pane_title_changed(&mut self, pane_id: &str, title: &str) {
        let Some(pane) = pane_id
            .strip_prefix('%')
            .and_then(|p| p.parse::<u32>().ok())
        else {
            return;
        };
        let title = title.trim();
        if title.is_empty() {
            // A cleared user title falls back to the program's OSC
            // title, which the payload does not carry: re-query
            // that pane on the next refresh.
            self.renderer.invalidate_title(pane);
            self.status_inflight.dirty = true;
            return;
        }
        // The payload IS the new effective title (a user title
        // wins over OSC): patch it without a query (ENH-043).
        if self.renderer.layout().iter().any(|r| r.pane == pane) {
            self.renderer.set_user_title(pane, title);
        }
        if self.renderer.focused() == Some(pane) {
            self.status.set_pane_title(title);
            self.draw_status_row();
        }
    }

    /// A pane's own border color changed (`%pane-border-color`; an empty
    /// color means cleared). The payload IS the new fact, so the pane
    /// paints it without a query, and the cached snapshot rows carry it
    /// until the next snapshot replaces them. A palette previewing this
    /// pane keeps its preview until it closes.
    pub(super) fn on_pane_border_color(&mut self, pane_id: &str, color: &str) {
        let Some(pane) = pane_id
            .strip_prefix('%')
            .and_then(|p| p.parse::<u32>().ok())
        else {
            return;
        };
        if !self.renderer.layout().iter().any(|r| r.pane == pane) {
            return;
        }
        let color = color.trim();
        let rgb = (!color.is_empty())
            .then(|| super::colors::rgb_of(color))
            .flatten();
        let stored = rgb.is_some().then(|| color.to_ascii_lowercase());
        self.status.patch_pane_color(pane, stored);
        if self.palette_holds_pane_color(pane, rgb) {
            return;
        }
        self.renderer.set_pane_color(pane, rgb);
    }

    /// An agent's state changed (`state` is `Some`) or it was released
    /// (`None`): patch the cached roster and rebuild the side panel's
    /// agents section from it, with no re-query (ENH-043). The status row
    /// shows no agents.
    pub(super) fn on_agent_changed(
        &mut self,
        pane_id: &str,
        agent: &str,
        state: Option<&str>,
        ws: &str,
        msg: &str,
    ) {
        // The notification compares against the push stream's previous
        // state, not the roster a refresh may already have moved.
        if let Some(pane) = pane_id
            .strip_prefix('%')
            .and_then(|p| p.parse::<u32>().ok())
        {
            // A push handled while the seed's snapshot is in flight
            // joins the seed's raced set: the sync path drained its
            // pre-refresh pushes and the adoption left them out of the
            // baseline; the async seed's adoption must too, or the
            // snapshot's entry suppresses an identical rebroadcast on a
            // record the push stream never made.
            self.status_inflight.note_seed_race(pane);
            let previous = self.record_pushed_state(pane, state);
            if let Some(state) = state {
                self.notify_agent_state(pane, agent, previous.as_deref(), state, ws, msg);
            }
        }
        let patched = self.status.patch_agent(pane_id, agent, state, ws, msg);
        if state.is_some() && patched {
            self.status_inflight.dirty = true;
        }
        self.rebuild_agent_section();
        self.draw_strips();
        self.draw_status_row();
    }

    /// A pane's process exited and the daemon holds it (`%pane-exited`,
    /// live or from the registration replay): remember the code for the
    /// exit cue and the respawn chord. Only the shown window's panes
    /// change the status row.
    pub(super) fn on_pane_exited(&mut self, pane_id: &str, exit_code: Option<i32>) {
        let Some(pane) = pane_id
            .strip_prefix('%')
            .and_then(|p| p.parse::<u32>().ok())
        else {
            return;
        };
        self.held.insert(pane, exit_code);
        if self.renderer.layout().iter().any(|r| r.pane == pane) {
            // Discoverability (the TUI audit's F4): under the default
            // auto-remove the held exit cue never gets to show — the
            // reaper strips the pane moments later — so the death itself
            // announces the respawn affordance and its opt-in. The flash
            // spells the live chords like the held cue does.
            let code = exit_code
                .map(|c| c.to_string())
                .unwrap_or_else(|| "?".to_string());
            let chord = format!(
                "{} {}",
                crate::mux::attach::panels::spell_key(self.chords.input_route.prefix),
                crate::mux::config::spell_chord(&self.chords.management.respawn)
            );
            self.chrome.flash(format!(
                "pane %{pane} exited ({code}) — {chord} respawns when [daemon] remain-on-exit holds the pane"
            ));
            self.draw_status_row();
        }
    }

    /// A held pane was restarted (`%pane-respawned`): drop its exit cue
    /// and park the emulator reset + replay for the pump (the replay
    /// needs the connection).
    pub(super) fn on_pane_respawned(&mut self, pane_id: &str) {
        let Some(pane) = pane_id
            .strip_prefix('%')
            .and_then(|p| p.parse::<u32>().ok())
        else {
            return;
        };
        self.held.remove(&pane);
        // A respawned pane runs a fresh terminal with a fresh generation
        // chain — its old replay fence describes a screen that no longer
        // exists (card 01a205ba).
        self.output_fences.remove(&pane);
        if self.renderer.layout().iter().any(|r| r.pane == pane) {
            if !self.pending.respawned.contains(&pane) {
                self.pending.respawned.push(pane);
            }
            self.draw_status_row();
        }
    }

    /// The status row's exit cue for the shown window: the focused pane's
    /// when it is held, else the first held pane in layout order —
    /// `exited N — <prefix> <respawn> respawns` (passthrough's wording).
    pub(super) fn exit_cue(&self) -> Option<String> {
        let focused = self.renderer.focused();
        let held = focused
            .filter(|pane| self.held.contains_key(pane))
            .or_else(|| {
                self.renderer
                    .layout()
                    .iter()
                    .map(|r| r.pane)
                    .find(|pane| self.held.contains_key(pane))
            })?;
        let code = match self.held.get(&held).copied().flatten() {
            Some(code) => code.to_string(),
            None => "?".to_string(),
        };
        let chord = format!(
            "{} {}",
            crate::mux::attach::panels::spell_key(self.chords.input_route.prefix),
            crate::mux::config::spell_chord(&self.chords.management.respawn)
        );
        if Some(held) == focused {
            Some(format!("(exited {code} — {chord} respawns)"))
        } else {
            Some(format!("(%{held} exited {code})"))
        }
    }

    /// A window was renamed.
    pub(super) fn on_window_renamed(&mut self, window_id: &str, name: &str) {
        self.status.patch_window_name(window_id, name);
        self.draw_status_row();
        self.draw_tab_strip();
    }
}
