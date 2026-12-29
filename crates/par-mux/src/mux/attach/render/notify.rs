//! Agent state-change notifications (herdr's background toasts): a pushed
//! `%agent-state-changed` whose new state is one the user selected
//! (`[client] notify-states`) is announced through the chosen delivery
//! (`[client] notify-delivery`) — the host terminal's notification escape
//! (OSC 9, kitty's OSC 99) or the OS notifier. Only a pushed TRANSITION
//! notifies, judged against the push stream's own per-pane baseline
//! (seeded once from the first roster): the status refresh replaces the
//! roster wholesale and never notifies, so neither the first load nor a
//! reconnect floods the user — and a refresh that commits a state before
//! its push is drained cannot swallow that push.
//! Like herdr's, notifications are for the background: an agent in the
//! window the client shows never notifies.

use super::WindowSession;

/// How a notification reaches the user (config `notify-delivery`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotifyDelivery {
    /// No notifications.
    Off,
    /// The in-app toast card over the panes (herdr's `inside herdr`).
    Inside,
    /// The host terminal's notification escape, written with the frame.
    Terminal,
    /// The OS notifier (`osascript` on macOS, `notify-send` elsewhere).
    System,
}

impl NotifyDelivery {
    /// The config spelling; `None` for an unknown one.
    pub(crate) fn parse(spec: &str) -> Option<Self> {
        match spec {
            "off" => Some(Self::Off),
            "inside" => Some(Self::Inside),
            "terminal" => Some(Self::Terminal),
            "system" => Some(Self::System),
            _ => None,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Inside => "inside",
            Self::Terminal => "terminal",
            Self::System => "system",
        }
    }
}

/// Strip what could end or extend an escape (ESC, BEL, C1 ST) and fold
/// line breaks: agent names and workspace names are pane-controlled, and
/// the text rides inside an OSC string.
fn sanitize(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '\u{1b}' | '\u{7}' | '\u{9c}'))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// The host terminal's notification escape for `title` / `body`: kitty's
/// structured OSC 99 under kitty (it ignores OSC 9), OSC 9 elsewhere
/// (iTerm2, Ghostty, WezTerm, Windows Terminal). Kitty's two chunks keep
/// their ST terminators (the kitty protocol's own form); OSC 9 is
/// BEL-terminated — the spelling iTerm2's OSC 9 support was built around
/// (an ST-terminated OSC 9 never presented there in live testing, while
/// Ghostty accepts both).
pub(crate) fn terminal_notification(title: &str, body: &str, kitty: bool) -> Vec<u8> {
    let (title, body) = (sanitize(title), sanitize(body));
    if kitty {
        if body.is_empty() {
            return format!("\x1b]99;i=1;{title}\x1b\\").into_bytes();
        }
        format!("\x1b]99;i=1:d=0;{title}\x1b\\\x1b]99;i=1:p=body;{body}\x1b\\").into_bytes()
    } else {
        // iTerm2's OSC 9 never presented an escape whose body carried the
        // multibyte `·` separator (live report: pure-ASCII printf bodies
        // present fine in the same terminal), so the OSC 9 body is folded
        // to ASCII — a non-ASCII workspace or agent name becomes `?`.
        // Kitty's OSC 99 is UTF-8 by spec and keeps its text.
        let ascii = |s: &str| -> String {
            s.chars()
                .map(|c| if c.is_ascii() { c } else { '?' })
                .collect()
        };
        let mut text = ascii(&title);
        if !body.is_empty() {
            text = format!("{text}: {}", ascii(&body));
        }
        // A leading number is an OSC 9 subcommand (`4;1;50` sets a progress
        // bar), and hosts trim the field, so a space would not stop it.
        let rest = text.trim();
        let after = rest.trim_start_matches(|c: char| c.is_ascii_digit());
        if after.len() < rest.len() && (after.is_empty() || after.starts_with(';')) {
            text.insert_str(0, "par-mux: ");
        }
        format!("\x1b]9;{text}\x07").into_bytes()
    }
}

/// Whether the host is kitty, from the attach's environment.
///
/// `KITTY_WINDOW_ID` alone is not proof: it leaks into every process
/// started under a kitty window — a ghostty or iTerm2 launched from a
/// kitty shell, herdr running on kitty. A real host overwrites
/// `TERM_PROGRAM` (`ghostty`, `iTerm.app`, `herdr`); kitty itself sets
/// none. A par-term/par-mux pane exports `KITTY_WINDOW_ID=1` WITH
/// `TERM_PROGRAM=kitty` (the core's pane spawn), so it still counts as
/// kitty and gets OSC 99, which the core parses. So the
/// window id counts only while `TERM_PROGRAM` is unset or `kitty`, and a
/// leaked `TERM=xterm-kitty` (ssh, nested shells) never decides alone.
/// A misread costs the notification: neither ghostty nor iTerm2 parses
/// OSC 99, while kitty also accepts the OSC 9 fallback.
fn host_is_kitty_in(kitty_window_id: Option<&str>, term_program: Option<&str>) -> bool {
    kitty_window_id.is_some_and(|id| !id.is_empty())
        && term_program.is_none_or(|program| program.is_empty() || program == "kitty")
}

/// [`host_is_kitty_in`] over the process environment.
fn host_is_kitty() -> bool {
    host_is_kitty_in(
        std::env::var("KITTY_WINDOW_ID").ok().as_deref(),
        std::env::var("TERM_PROGRAM").ok().as_deref(),
    )
}

/// Hand `title` / `body` to the OS notifier, detached: argv only (no
/// shell), output discarded, and a reaper thread so the pump never waits
/// on it and no zombie stays behind. Best-effort — a missing notifier
/// shows nothing.
fn system_notification(title: &str, body: &str) {
    let (title, body) = (sanitize(title), sanitize(body));
    let mut command = if cfg!(target_os = "macos") {
        let mut command = std::process::Command::new("/usr/bin/osascript");
        command.args([
            "-e",
            "on run argv",
            "-e",
            "display notification (item 2 of argv) with title (item 1 of argv)",
            "-e",
            "end run",
            &title,
            &body,
        ]);
        command
    } else if cfg!(windows) {
        return;
    } else {
        let mut command = std::process::Command::new("notify-send");
        command.args(["--", &title, &body]);
        command
    };
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if let Ok(mut child) = command.spawn() {
        let _ = std::thread::Builder::new()
            .name("par-mux-notify".to_string())
            .spawn(move || {
                let _ = child.wait();
            });
    }
}

impl WindowSession {
    /// A pushed agent state change: announce it when the state is new for
    /// the pane and selected. `previous` is the roster's state before the
    /// push patched it (`None` for a pane the roster lacked).
    pub(super) fn notify_agent_state(
        &mut self,
        pane: u32,
        agent: &str,
        previous: Option<&str>,
        state: &str,
        ws: &str,
        msg: &str,
    ) {
        // Background-only (herdr's rule): an agent in the window this
        // client shows is already in view, so it never notifies.
        let in_view = self.renderer.layout().iter().any(|r| r.pane == pane);
        // done -> idle is the daemon marking the pane seen (another client
        // viewed it), not the agent changing anything.
        let seen_flip = previous == Some("done") && state == "idle";
        // Sounds are herdr's own channel, independent of the delivery
        // and of `notify-states`; the inside toast's bell stands in for
        // a bell fallback.
        let silent = self.notify.delivery == NotifyDelivery::Off
            || in_view
            || seen_flip
            || previous == Some(state)
            // A question notifies wherever `blocked` would: it is
            // blocked-class for the delivery channels (the config's
            // notify-states keeps working unchanged for existing
            // configs), while the toast still titles the real state.
            || !self
                .notify
                .states
                .iter()
                .any(|s| s == state || (state == "question" && s == "blocked"));
        let bell_fallback = self.play_transition_sound(agent, previous, state, in_view);
        // The inside toast rings the bell itself.
        if bell_fallback && (silent || self.notify.delivery != NotifyDelivery::Inside) {
            self.notify.outbox.push(0x07);
        }
        if silent {
            return;
        }
        // A push without `ws=` (an older daemon) falls back to the
        // workspace the roster already placed the pane in.
        let ws = if ws.is_empty() {
            self.status
                .agents()
                .iter()
                .find(|entry| entry.pane == pane)
                .and_then(|entry| entry.workspace.clone())
                .unwrap_or_default()
        } else {
            ws.to_string()
        };
        self.push_jump_target(pane);
        let workspace = self
            .status
            .workspaces()
            .iter()
            .find(|(id, _)| *id == ws)
            .map(|(_, name)| name.clone());
        let body = match workspace {
            Some(name) => format!("{name} \u{b7} {agent}: {state}"),
            None => format!("{agent} (%{pane}): {state}"),
        };
        match self.notify.delivery {
            NotifyDelivery::Off => {}
            NotifyDelivery::Inside => {
                let status = crate::mux::attach::panels::AgentStatus::from_state(state);
                let (title, detail) = match body.split_once(": ") {
                    Some((who, what)) => (format!("{agent} {what}"), who.to_string()),
                    None => (body.clone(), String::new()),
                };
                self.notify.toast_until =
                    Some(std::time::Instant::now() + super::toast::toast_lifetime(status));
                // The reason rides its own line: the why is the point of a
                // blocked card (the TUI audit's finding — the message was
                // wired end to end and rendered nowhere).
                let message = sanitize(msg);
                self.renderer.set_toast(Some(super::toast::Toast {
                    title: sanitize(&title),
                    body: sanitize(&detail),
                    message: (!message.is_empty()).then_some(message),
                    status,
                    pane: Some(pane),
                }));
                // The card only shows while the user looks at this
                // window; the bell makes the host flag the tab/window
                // unread (its bell setting decides sound or badge).
                self.notify.outbox.push(0x07);
            }
            NotifyDelivery::Terminal => {
                let bytes = terminal_notification("par-mux", &body, self.notify.host_is_kitty);
                self.notify.outbox.extend_from_slice(&bytes);
            }
            NotifyDelivery::System => system_notification("par-mux", &body),
        }
    }
}

impl WindowSession {
    /// Play the sound a pushed transition maps to, when sounds are on and
    /// the agent is not muted. Returns whether the terminal bell should
    /// ring in its place (no player or sound file available).
    fn play_transition_sound(
        &mut self,
        agent: &str,
        previous: Option<&str>,
        state: &str,
        in_view: bool,
    ) -> bool {
        use crate::mux::attach::sound;
        if !sound::allows(&self.notify.sound, agent) {
            return false;
        }
        let Some(which) = sound::sound_for_transition(previous, state, in_view) else {
            return false;
        };
        let config_dir = self
            .settings_path
            .as_deref()
            .and_then(std::path::Path::parent);
        sound::play(which, &self.notify.sound, config_dir)
    }

    /// An ad-hoc `%notification` (a script's `show-notification`): deliver
    /// `title` / `body` through the configured channel. Unlike an agent
    /// transition it ignores `notify-states` and the background-only rule
    /// (a script asked for it explicitly), carries no pane, and so never
    /// moves the notification-jump target. Rate-limited to one per second
    /// per client (herdr's `API_NOTIFICATION_RATE_LIMIT`): a script that
    /// loops `show-notification` must not spawn an osascript per call or
    /// flood the terminal escapes — a second inside the window is dropped
    /// with a status flash, and the inside delivery also refuses while one
    /// of its toasts is still up (herdr's `Busy`).
    pub(super) fn notify_adhoc(&mut self, title: &str, body: &str) {
        let now = std::time::Instant::now();
        if let Some(last) = self.notify.last_adhoc_at {
            if now.duration_since(last) < ADHOC_NOTIFICATION_RATE_LIMIT {
                self.chrome
                    .flash("notification rate-limited (1/s)".to_string());
                self.draw_status_row();
                return;
            }
        }
        match self.notify.delivery {
            NotifyDelivery::Off => {}
            NotifyDelivery::Inside => {
                if self.renderer.toast.is_some() {
                    self.chrome.flash("notification busy".to_string());
                    self.draw_status_row();
                    return;
                }
                let status = crate::mux::attach::panels::AgentStatus::None;
                self.notify.toast_until = Some(now + super::toast::toast_lifetime(status));
                self.renderer.set_toast(Some(super::toast::Toast {
                    title: sanitize(title),
                    body: sanitize(body),
                    message: None,
                    status,
                    pane: None,
                }));
                self.notify.outbox.push(0x07);
            }
            NotifyDelivery::Terminal => {
                let bytes = terminal_notification(title, body, self.notify.host_is_kitty);
                self.notify.outbox.extend_from_slice(&bytes);
            }
            NotifyDelivery::System => system_notification(title, body),
        }
        self.notify.last_adhoc_at = Some(now);
    }
}

/// The minimum spacing between delivered `show-notification`s — herdr's
/// bound, one per second.
const ADHOC_NOTIFICATION_RATE_LIMIT: std::time::Duration = std::time::Duration::from_secs(1);

/// How many notification-jump targets the backlog keeps — the jump
/// chord walks at most this many panes back.
const JUMP_TARGET_CAP: usize = 8;

/// The session's notification settings and the terminal escapes waiting
/// for the next frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NotifyState {
    pub delivery: NotifyDelivery,
    /// Whether the host that launched this attach is really kitty — the
    /// detection resolved once at launch, not per delivery: the wire
    /// shape is a property of the session, and the render tests pin each
    /// shape by setting the field instead of inheriting whatever
    /// terminal ran `cargo test` (kitty there turned every OSC 9
    /// assertion into an OSC 99 delivery).
    pub host_is_kitty: bool,
    /// The agent states that notify (config `notify-states`).
    pub states: Vec<String>,
    /// Terminal escapes the next frame writes to the host.
    pub outbox: Vec<u8>,
    /// When the in-app toast on screen expires.
    pub toast_until: Option<std::time::Instant>,
    /// The panes this client has notified, oldest first, capped — the
    /// notification-jump chord's backlog. A jump CONSUMES the newest
    /// entry (herdr's `focus_visible_notification` takes the visible
    /// notification and promotes the next queued one), so repeated jumps
    /// walk back through earlier notifications instead of ping-ponging
    /// on the same pane forever. A pane that notifies again moves to the
    /// back (newest).
    pub jump_targets: Vec<u32>,
    /// When the last delivered ad-hoc `show-notification` was shown — the
    /// 1/s rate gate's clock.
    pub last_adhoc_at: Option<std::time::Instant>,
    /// The agent state-change sounds (config `sound*`).
    pub sound: crate::mux::config::SoundSettings,
    /// Each agent pane's state as the PUSH stream last announced it — the
    /// baseline a pushed transition is judged against. Not the roster: a
    /// status refresh can commit a state whose push is still queued (the
    /// daemon applies a report before it broadcasts it, and the reply and
    /// the push ride separate client channels), and judging the push
    /// against that roster read it as a repeat, losing the toast and its
    /// bell. `None` until the first committed roster seeds it.
    pub transitions: Option<std::collections::BTreeMap<u32, String>>,
}

impl Default for NotifyState {
    fn default() -> Self {
        Self {
            delivery: NotifyDelivery::Off,
            host_is_kitty: host_is_kitty(),
            states: Vec::new(),
            outbox: Vec::new(),
            toast_until: None,
            jump_targets: Vec::new(),
            last_adhoc_at: None,
            sound: crate::mux::config::SoundSettings::default(),
            transitions: None,
        }
    }
}

impl WindowSession {
    /// Record `pane` as the newest notification-jump target: deduplicated
    /// (a repeat moves the pane to the back) and capped, so the backlog
    /// the jump chord walks stays bounded.
    fn push_jump_target(&mut self, pane: u32) {
        self.notify.jump_targets.retain(|&p| p != pane);
        self.notify.jump_targets.push(pane);
        let excess = self
            .notify
            .jump_targets
            .len()
            .saturating_sub(JUMP_TARGET_CAP);
        self.notify.jump_targets.drain(0..excess);
    }

    /// Seed the transition baseline from the roster, once: the first
    /// committed roster is what this client already knows, so neither the
    /// first load nor a later refresh notifies.
    pub(super) fn seed_transitions(&mut self) {
        if self.notify.transitions.is_none() {
            self.notify.transitions = Some(
                self.status
                    .agents()
                    .iter()
                    .map(|entry| (entry.pane, entry.state.clone()))
                    .collect(),
            );
        }
    }

    /// Record a push's state for `pane` (`None` for a release) and return
    /// the state the push stream held before it. Unseeded (no roster
    /// committed yet), the still-unpatched roster stands in and no
    /// baseline is created: seeding from a partial roster would leave every
    /// agent it lacks looking new to a later unchanged rebroadcast.
    pub(super) fn record_pushed_state(&mut self, pane: u32, state: Option<&str>) -> Option<String> {
        match &mut self.notify.transitions {
            Some(baseline) => match state {
                Some(state) => baseline.insert(pane, state.to_string()),
                None => baseline.remove(&pane),
            },
            None => self
                .status
                .agents()
                .iter()
                .find(|entry| entry.pane == pane)
                .map(|entry| entry.state.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_notification_escapes_are_sanitized() {
        let osc9 = terminal_notification("par-mux", "main \u{b7} cl\x1baude: blocked\x07", false);
        assert_eq!(
            osc9,
            "\x1b]9;par-mux: main ? claude: blocked\x07".as_bytes(),
            "ESC, BEL, and non-ASCII inside pane-controlled text cannot reach \
             the OSC: control ends the string (iTerm2), multibyte broke its \
             presentation (live report)"
        );
        let kitty = String::from_utf8(terminal_notification("par-mux", "a\nb", true)).unwrap();
        assert!(kitty.contains("]99;i=1:d=0;par-mux\x1b\\"), "{kitty:?}");
        assert!(kitty.contains("]99;i=1:p=body;a b\x1b\\"), "{kitty:?}");
        // An empty body (a title-only show-notification) is the title
        // alone: no trailing `: `, no empty kitty body chunk.
        assert_eq!(terminal_notification("done", "", false), b"\x1b]9;done\x07");
        assert_eq!(
            terminal_notification("done", "", true),
            b"\x1b]99;i=1;done\x1b\\"
        );
        assert_eq!(
            NotifyDelivery::parse("system"),
            Some(NotifyDelivery::System)
        );
        assert_eq!(NotifyDelivery::parse("toast"), None);
    }

    /// r2-attach-11: a title that starts with a number is no OSC 9
    /// subcommand.
    #[test]
    fn a_numeric_title_stays_a_notification() {
        use par_term_emu_core::terminal::Terminal;
        let idle = format!("{:?}", Terminal::new(80, 24).progress_bar());
        for title in ["4;1;50", "4;0", "9;x", " 4;1", "4"] {
            let mut host = Terminal::new(80, 24);
            host.process(&terminal_notification(title, "", false));
            let shown: Vec<String> = host
                .take_notifications()
                .into_iter()
                .map(|n| n.message)
                .collect();
            assert_eq!(shown, [format!("par-mux: {title}")], "{title:?}");
            assert_eq!(format!("{:?}", host.progress_bar()), idle, "{title:?}");
        }
        assert_eq!(
            terminal_notification("4 done", "", false),
            b"\x1b]9;4 done\x07"
        );
        assert_eq!(
            terminal_notification("4;1", "", true),
            b"\x1b]99;i=1;4;1\x1b\\"
        );
    }

    #[test]
    fn host_is_kitty_only_when_the_window_id_is_not_leaked() {
        // Real kitty: the window id, no TERM_PROGRAM of its own.
        assert!(host_is_kitty_in(Some("3"), None));
        // A par-term / par-mux pane exports kitty's marks itself.
        assert!(host_is_kitty_in(Some("1"), Some("kitty")));
        // Leaked through a host started under kitty: the host's own
        // TERM_PROGRAM wins (Paul's ghostty/iTerm2/herdr report).
        for program in ["ghostty", "iTerm.app", "herdr", "WezTerm"] {
            assert!(
                !host_is_kitty_in(Some("7"), Some(program)),
                "{program} with a leaked kitty id"
            );
        }
        // TERM=xterm-kitty without the window id (ssh, nested) is not
        // enough, and an empty id is no id.
        assert!(!host_is_kitty_in(None, Some("xterm-kitty")));
        assert!(!host_is_kitty_in(Some(""), Some("ghostty")));
        assert!(!host_is_kitty_in(None, None));
    }
}
