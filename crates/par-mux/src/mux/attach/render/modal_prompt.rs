//! The rename/create prompt: enter/leave, the seeded text, its
//! refresh, keys and bytes, and the commit paths per target.

use super::modal_settings::SettingKind;
use super::{Modal, PromptState, PromptTarget, WindowSession};
use crate::mux::attach::panels::{
    compose_prompt_panel, next_window_name, next_workspace_name, window_name_taken, wire_quote,
    NEW_PROMPT_FOOTER, PROMPT_FOOTER, PROMPT_NEW_WINDOW_OVERLAY_TITLE,
    PROMPT_NEW_WORKSPACE_OVERLAY_TITLE, PROMPT_PANE_OVERLAY_TITLE,
    PROMPT_PROMOTE_PANE_OVERLAY_TITLE, PROMPT_SETTING_OVERLAY_TITLE, PROMPT_WINDOW_OVERLAY_TITLE,
    PROMPT_WORKSPACE_OVERLAY_TITLE,
};
use crate::mux::attach::text_input::prompt_text_char;
use par_term_emu_core::keyboard::TermKeyEvent;

impl WindowSession {
    /// Open the prompt modal for `target`: the rename flows seed the
    /// target's current name — the window's or workspace's own name (a
    /// context menu may target a window/workspace the view is not
    /// showing) — and the create flows (a promoted pane's tab among
    /// them) seed the next free index.
    pub(super) fn enter_prompt(&mut self, target: PromptTarget) {
        let seed = match &target {
            PromptTarget::Pane => self.status.pane_title().to_string(),
            PromptTarget::Window(id) => self
                .status
                .windows()
                .iter()
                .find(|(wid, _)| wid == id)
                .map(|(_, name)| name.clone())
                .unwrap_or_default(),
            PromptTarget::NewWindow | PromptTarget::PromotePane(_) => {
                next_window_name(self.status.windows())
            }
            PromptTarget::Workspace(id) => self
                .status
                .workspaces()
                .iter()
                .find(|(wsid, _)| wsid == id)
                .map(|(_, name)| name.clone())
                .unwrap_or_default(),
            PromptTarget::NewWorkspace => next_workspace_name(self.status.workspaces()),
            // The settings rows open through `enter_setting_prompt`
            // (which owns the seed); this arm is unreachable.
            PromptTarget::Setting(_) => String::new(),
        };
        self.open_modal(Modal::Prompt(PromptState { text: seed, target }));
        self.refresh_prompt();
    }
    /// Dismiss the prompt: the next frame's pane repaint restores the
    /// covered cells. A settings-row prompt returns to the settings
    /// dialog instead of dismissing it.
    pub(super) fn leave_prompt(&mut self) {
        if let Modal::Prompt(prompt) = &self.modals.current {
            if let PromptTarget::Setting(edit) = &prompt.target {
                let back = edit.back.clone();
                self.modals.current = Modal::Settings(back);
                self.refresh_settings();
                return;
            }
        }
        if matches!(self.modals.current, Modal::Prompt(_)) {
            self.modals.close();
        }
        self.renderer.set_overlay(None);
    }
    /// Re-compose the prompt overlay from the edit buffer.
    pub(super) fn refresh_prompt(&mut self) {
        self.apply_theme();
        let Modal::Prompt(prompt) = &self.modals.current else {
            return;
        };
        let title = match &prompt.target {
            PromptTarget::Pane => PROMPT_PANE_OVERLAY_TITLE,
            PromptTarget::Window(_) => PROMPT_WINDOW_OVERLAY_TITLE,
            PromptTarget::NewWindow => PROMPT_NEW_WINDOW_OVERLAY_TITLE,
            PromptTarget::PromotePane(_) => PROMPT_PROMOTE_PANE_OVERLAY_TITLE,
            PromptTarget::Workspace(_) => PROMPT_WORKSPACE_OVERLAY_TITLE,
            PromptTarget::NewWorkspace => PROMPT_NEW_WORKSPACE_OVERLAY_TITLE,
            PromptTarget::Setting(edit) if edit.kind == SettingKind::ThemeName => {
                super::modal_theme::name_title(edit)
            }
            PromptTarget::Setting(_) => PROMPT_SETTING_OVERLAY_TITLE,
        };
        let footer = match prompt.target {
            PromptTarget::NewWindow
            | PromptTarget::NewWorkspace
            | PromptTarget::PromotePane(_)
            | PromptTarget::Setting(_) => NEW_PROMPT_FOOTER,
            _ => PROMPT_FOOTER,
        };
        self.renderer.set_overlay(Some((
            title,
            compose_prompt_panel(&prompt.text, footer),
            None,
        )));
    }
    /// One plain byte while the prompt is up: printable bytes and
    /// spaces append, Backspace pops, ^C clears the input (herdr's
    /// footer), Enter commits (the daemon command below), Escape
    /// cancels. Returns whether the mode is still up.
    pub(super) fn prompt_byte(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        byte: u8,
    ) -> bool {
        match byte {
            0x1b => self.leave_prompt(),
            b'\r' => self.commit_prompt(conn),
            0x03 => {
                if let Modal::Prompt(prompt) = &mut self.modals.current {
                    prompt.text.clear();
                }
                self.refresh_prompt();
            }
            0x7f => {
                if let Modal::Prompt(prompt) = &mut self.modals.current {
                    prompt.text.pop();
                }
                self.refresh_prompt();
            }
            b if b.is_ascii_graphic() || b == b' ' => {
                if let Modal::Prompt(prompt) = &mut self.modals.current {
                    prompt.text.push(b as char);
                }
                self.refresh_prompt();
            }
            b if b >= 0x80 => {
                if let (Some(ch), Modal::Prompt(prompt)) = (
                    self.modals.text_utf8.push_printable(b),
                    &mut self.modals.current,
                ) {
                    prompt.text.push(ch);
                    self.refresh_prompt();
                }
            }
            _ => {}
        }
        matches!(self.modals.current, Modal::Prompt(_))
    }
    /// One key event while the prompt is up: characters append, Escape
    /// cancels, everything else is consumed (the byte path carries the
    /// controls).
    pub(super) fn prompt_key(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        ev: &TermKeyEvent,
    ) {
        let _ = conn;
        use par_term_emu_core::keyboard::TermKey;
        match ev.key() {
            TermKey::Char => {
                if let (Some(ch), Modal::Prompt(prompt)) =
                    (prompt_text_char(ev), &mut self.modals.current)
                {
                    prompt.text.push(ch);
                }
            }
            TermKey::Escape => {
                self.leave_prompt();
                return;
            }
            _ => {}
        }
        self.refresh_prompt();
    }
    /// Commit the prompt: the pane spelling sets the sticky user title
    /// (`select-pane -T`), the window and workspace spellings rename
    /// their target (`rename-window`, quoted only when the daemon would
    /// change the raw name, and `rename-workspace`, always quoted), the
    /// create flows make the window/workspace and land the view on it,
    /// and the promote flow breaks the pane into a named tab the same
    /// way; an empty input cancels (an empty name is not expressible on
    /// the wire — the parses require one). A tab name another tab of the
    /// shown session wears is refused: the prompt stays and the flash
    /// names the collision.
    pub(super) fn commit_prompt(&mut self, conn: &mut crate::mux::attach::conn::AttachConn) {
        let Modal::Prompt(prompt) = &self.modals.current else {
            return;
        };
        let text = prompt.text.trim().to_string();
        let target = prompt.target.clone();
        // An empty commit clears a hex color override (the built-in
        // look); for every other target it cancels.
        let empty_clears = matches!(
            &target,
            PromptTarget::Setting(edit)
                if matches!(
                    edit.kind,
                    SettingKind::Hex
                        | SettingKind::Text
                        | SettingKind::List
                        | SettingKind::Popup(_)
                        | SettingKind::ThemeColor(_)
                )
        );
        if text.is_empty() && !empty_clears {
            self.leave_prompt();
            return;
        }
        if self.prompt_names_a_taken_tab(&target, &text) {
            self.chrome
                .flash(format!("tab name already in use: {text}"));
            return;
        }
        match target {
            PromptTarget::Setting(edit) => {
                // Validates first: a bad value flashes and the prompt
                // stays up; a good one writes, reloads, and restores the
                // dialog (the same restore as leave_prompt).
                self.setting_prompt_commit(conn, &edit, &text);
            }
            PromptTarget::Pane => {
                let command = format!(
                    "select-pane -t {} -T {}",
                    self.focused_pane(),
                    wire_quote(&text)
                );
                self.send_naming(conn, &command);
                self.leave_prompt();
                self.status_inflight.dirty = true;
            }
            PromptTarget::Window(id) => {
                // rename-window unquotes a lone quoted word and joins
                // the words with one blank, so a name that would change
                // is quoted. Any other rides raw: a daemon from before
                // the unquoting keeps quotes in the name. A first word of
                // `--` gets a guarding `--`, again only then.
                let quote = text.contains(['\'', '"', '\\'])
                    || text
                        .chars()
                        .zip(text.chars().skip(1))
                        .any(|(a, b)| a.is_whitespace() && b.is_whitespace());
                let name = if quote {
                    wire_quote(&text)
                } else if text.split_whitespace().next() == Some("--") {
                    format!("-- {text}")
                } else {
                    text
                };
                self.send_naming(conn, &format!("rename-window -t {id} {name}"));
                self.leave_prompt();
                self.status_inflight.dirty = true;
            }
            PromptTarget::Workspace(id) => {
                let command = format!("rename-workspace -t {id} {}", wire_quote(&text));
                self.send_naming(conn, &command);
                self.leave_prompt();
                self.status_inflight.dirty = true;
            }
            PromptTarget::NewWindow => {
                let Some(session) = self.status.session_id.clone() else {
                    self.leave_prompt();
                    return;
                };
                self.send_then(
                    conn,
                    &format!("new-window -t {session} -n {}", wire_quote(&text)),
                    |s, c, reply| {
                        if s.flash_refusal(&reply) {
                            return;
                        }
                        if let Some(window) = reply.body.first().map(|w| w.trim().to_string()) {
                            s.land_window(c, &window);
                        }
                    },
                );
                self.leave_prompt();
            }
            PromptTarget::PromotePane(pane) => {
                self.break_pane_named(conn, pane, &text);
                self.leave_prompt();
            }
            PromptTarget::NewWorkspace => {
                self.send_then(
                    conn,
                    &format!("new-workspace -n {}", wire_quote(&text)),
                    |s, c, reply| {
                        if s.flash_refusal(&reply) {
                            return;
                        }
                        if let Some(workspace) = reply.body.first().map(|w| w.trim().to_string()) {
                            // In-order daemon: the roster queries inside the
                            // landing observe the select.
                            if c.send_forget(&format!("select-workspace -t {workspace}"))
                                .is_err()
                            {
                                return;
                            }
                            s.land_on_workspace(c, &workspace);
                        }
                    },
                );
                self.leave_prompt();
            }
        }
    }

    /// Send a rename whose reply matters only when it is a refusal.
    fn send_naming(&mut self, conn: &mut crate::mux::attach::conn::AttachConn, command: &str) {
        self.send_then(conn, command, |s, _c, reply| {
            s.flash_refusal(&reply);
        });
    }

    /// Flash the daemon's error when it refused a command; true then.
    pub(super) fn flash_refusal(&mut self, reply: &crate::mux::client::Reply) -> bool {
        if !reply.ok {
            self.chrome.flash(reply.body.join(" "));
        }
        !reply.ok
    }

    /// Whether a tab-naming prompt's commit would give a tab a name
    /// another tab of the shown session wears ([`window_name_taken`]):
    /// the rename (its own tab's name is free for itself), new-tab and
    /// promote targets. Every other prompt names something else.
    fn prompt_names_a_taken_tab(&self, target: &PromptTarget, text: &str) -> bool {
        let own = match target {
            PromptTarget::Window(id) => Some(id.clone()),
            PromptTarget::NewWindow => None,
            PromptTarget::PromotePane(pane) => self.tab_freed_by_promote(*pane),
            _ => return false,
        };
        window_name_taken(self.status.windows(), text, own.as_deref())
    }
}
