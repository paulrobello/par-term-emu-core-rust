//! Macro recording and playback functionality
//!
//! This module provides keyboard macro recording and playback with YAML serialization.
//! Macros can contain keyboard events, delays, and screenshot triggers.
//!
//! ## Example
//!
//! YAML save/load needs the `macro-yaml` feature (enabled by `python` and
//! `streaming-bin`).
//!
//! ```rust,no_run
//! use par_term_emu_core::macros::{Macro, MacroEvent};
//! # fn main() -> std::io::Result<()> {
//! # #[cfg(feature = "macro-yaml")]
//! # {
//! let mut macro_seq = Macro::new("Test Macro");
//! macro_seq.add_key("ctrl+c");
//! macro_seq.add_delay(100);
//! macro_seq.add_screenshot();
//!
//! // Save to YAML
//! macro_seq.save_yaml("/path/to/macro.yaml")?;
//!
//! // Load from YAML
//! let loaded = Macro::load_yaml("/path/to/macro.yaml")?;
//! # }
//! # Ok(())
//! # }
//! ```

use crate::keyboard::{self, modifiers, TermKey, TermKeyEvent};
use crate::terminal::Terminal;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
#[cfg(feature = "macro-yaml")]
use std::{fs, io, path::Path};

/// A single macro event
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum MacroEvent {
    /// Keyboard input with friendly key name
    #[serde(rename = "key")]
    KeyPress {
        /// Friendly key combination (e.g., "ctrl+shift+s", "a", "enter")
        key: String,
        /// Timestamp offset from macro start (milliseconds)
        timestamp: u64,
    },
    /// Delay/pause in playback
    #[serde(rename = "delay")]
    Delay {
        /// Duration in milliseconds
        duration: u64,
        /// Timestamp offset from macro start (milliseconds)
        timestamp: u64,
    },
    /// Trigger a screenshot
    #[serde(rename = "screenshot")]
    Screenshot {
        /// Optional screenshot filename/label
        label: Option<String>,
        /// Timestamp offset from macro start (milliseconds)
        timestamp: u64,
    },
}

/// A macro recording session
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Macro {
    /// Macro name/title
    pub name: String,
    /// Optional description
    pub description: Option<String>,
    /// Creation timestamp (UNIX epoch milliseconds)
    pub created: u64,
    /// Terminal size when recorded (cols, rows)
    pub terminal_size: Option<(usize, usize)>,
    /// Environment variables captured during recording
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub env: HashMap<String, String>,
    /// Recorded events
    pub events: Vec<MacroEvent>,
    /// Total duration (milliseconds)
    pub duration: u64,
}

impl Macro {
    /// Create a new empty macro
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: None,
            created: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
            terminal_size: None,
            env: HashMap::new(),
            events: Vec::new(),
            duration: 0,
        }
    }

    /// Add a key press event with friendly key name
    ///
    /// Supported formats:
    /// - Single keys: "a", "enter", "escape", "tab", "backspace", "space"
    /// - Modified keys: "ctrl+c", "shift+tab", "alt+f4", "ctrl+shift+s"
    /// - Function keys: "f1", "f12"
    /// - Arrow keys: "up", "down", "left", "right"
    pub fn add_key(&mut self, key: impl Into<String>) -> &mut Self {
        let timestamp = self.events.last().map(|e| e.timestamp()).unwrap_or(0);
        self.events.push(MacroEvent::KeyPress {
            key: key.into(),
            timestamp,
        });
        self
    }

    /// Add a delay event
    pub fn add_delay(&mut self, duration_ms: u64) -> &mut Self {
        let timestamp = self.events.last().map(|e| e.timestamp()).unwrap_or(0);
        self.events.push(MacroEvent::Delay {
            duration: duration_ms,
            timestamp: timestamp.saturating_add(duration_ms),
        });
        self.duration = timestamp.saturating_add(duration_ms);
        self
    }

    /// Add a screenshot trigger
    pub fn add_screenshot(&mut self) -> &mut Self {
        self.add_screenshot_labeled(None)
    }

    /// Add a screenshot trigger with a label
    pub fn add_screenshot_labeled(&mut self, label: Option<String>) -> &mut Self {
        let timestamp = self.events.last().map(|e| e.timestamp()).unwrap_or(0);
        self.events
            .push(MacroEvent::Screenshot { label, timestamp });
        self
    }

    /// Set the description
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Set the terminal size
    pub fn with_terminal_size(mut self, cols: usize, rows: usize) -> Self {
        self.terminal_size = Some((cols, rows));
        self
    }

    /// Add an environment variable
    pub fn add_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }
}

/// YAML persistence (ARC-116): only with the `macro-yaml` feature, so slim
/// profiles do not compile `serde_yaml_ng`.
#[cfg(feature = "macro-yaml")]
impl Macro {
    /// Save the macro to a YAML file
    pub fn save_yaml<P: AsRef<Path>>(&self, path: P) -> io::Result<()> {
        let yaml = serde_yaml_ng::to_string(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        fs::write(path, yaml)
    }

    /// Load a macro from a YAML file
    pub fn load_yaml<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        let contents = fs::read_to_string(path)?;
        serde_yaml_ng::from_str(&contents)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    /// Convert to YAML string
    pub fn to_yaml(&self) -> Result<String, serde_yaml_ng::Error> {
        serde_yaml_ng::to_string(self)
    }

    /// Parse from YAML string
    pub fn from_yaml(yaml: &str) -> Result<Self, serde_yaml_ng::Error> {
        serde_yaml_ng::from_str(yaml)
    }
}

impl MacroEvent {
    /// Get the timestamp of this event
    pub fn timestamp(&self) -> u64 {
        match self {
            MacroEvent::KeyPress { timestamp, .. } => *timestamp,
            MacroEvent::Delay { timestamp, .. } => *timestamp,
            MacroEvent::Screenshot { timestamp, .. } => *timestamp,
        }
    }
}

/// Key name parser and converter.
///
/// Key names resolve to a [`TermKeyEvent`] and are encoded by the shared
/// key encoder ([`crate::keyboard`]), so macro playback sends the bytes a
/// real keypress would. Unknown names are sent as their literal bytes.
pub struct KeyParser;

impl KeyParser {
    /// Parse a friendly key name into the bytes a freshly reset terminal
    /// expects (legacy xterm encoding, normal cursor keys).
    ///
    /// Playback into a live terminal should use [`Self::encode_key`], which
    /// honors the application's negotiated modes.
    pub fn parse_key(key: &str) -> Vec<u8> {
        match Self::key_event(key) {
            Some(ev) => keyboard::encode_key_default(&ev),
            None => key.as_bytes().to_vec(),
        }
    }

    /// Encode a friendly key name against `term`'s negotiated input state:
    /// application cursor keys (DECCKM), kitty keyboard flags and
    /// modifyOtherKeys, exactly as [`keyboard::encode_key`] does for a
    /// frontend keypress.
    pub fn encode_key(key: &str, term: &Terminal) -> Vec<u8> {
        match Self::key_event(key) {
            Some(ev) => keyboard::encode_key(&ev, term),
            None => key.as_bytes().to_vec(),
        }
    }

    /// Resolve leading `ctrl+`/`alt+`/`shift+` modifiers (case-insensitive)
    /// and the key name after them. `None` means the string is not that, so
    /// it is sent literally.
    fn key_event(key: &str) -> Option<TermKeyEvent> {
        let mut rest = key;
        let mut mods = 0;
        // A `+` with nothing after it is the key itself, as in `ctrl++`.
        while let Some((name, tail)) = rest.split_once('+') {
            let bit = match name.to_lowercase().as_str() {
                "ctrl" => modifiers::CTRL,
                "alt" => modifiers::ALT,
                "shift" => modifiers::SHIFT,
                _ => break,
            };
            if tail.is_empty() {
                break;
            }
            mods |= bit;
            rest = tail;
        }

        // Key names are ASCII. A Unicode fold would turn U+212A KELVIN SIGN
        // into the letter `k`.
        let lower = rest.to_ascii_lowercase();
        let main_key = lower.as_str();

        // Single-byte (ASCII) key. A multi-byte character is not a key
        // name, so it is sent as the original bytes.
        if let [byte] = *main_key.as_bytes() {
            // Only modifier and key names are case-insensitive: a character
            // keeps its case unless Ctrl or Shift names the key itself.
            let byte = if mods & (modifiers::CTRL | modifiers::SHIFT) == 0 {
                rest.as_bytes()[0]
            } else {
                byte
            };
            return Some(TermKeyEvent::char_(char::from(byte), mods));
        }

        let key = match main_key {
            "f1" => TermKey::F1,
            "f2" => TermKey::F2,
            "f3" => TermKey::F3,
            "f4" => TermKey::F4,
            "f5" => TermKey::F5,
            "f6" => TermKey::F6,
            "f7" => TermKey::F7,
            "f8" => TermKey::F8,
            "f9" => TermKey::F9,
            "f10" => TermKey::F10,
            "f11" => TermKey::F11,
            "f12" => TermKey::F12,
            "up" => TermKey::Up,
            "down" => TermKey::Down,
            "right" => TermKey::Right,
            "left" => TermKey::Left,
            "home" => TermKey::Home,
            "end" => TermKey::End,
            "pageup" | "pgup" => TermKey::PageUp,
            "pagedown" | "pgdn" => TermKey::PageDown,
            "insert" | "ins" => TermKey::Insert,
            "delete" | "del" => TermKey::Delete,
            "enter" | "return" => TermKey::Enter,
            "tab" => TermKey::Tab,
            "backspace" => TermKey::Backspace,
            "escape" | "esc" => TermKey::Escape,
            "space" => return Some(TermKeyEvent::char_(' ', mods)),
            _ => return None,
        };
        Some(TermKeyEvent::functional(key, mods))
    }
}

/// Macro playback state machine
#[derive(Debug, Clone)]
pub struct MacroPlayback {
    /// The macro being played
    macro_data: Macro,
    /// Current event index
    current_index: usize,
    /// When playback started or the speed last changed, on the monotonic clock
    start_time: Instant,
    /// Macro time in milliseconds played before `start_time`
    played_ms: f64,
    /// Speed multiplier (1.0 = normal, 2.0 = double speed, 0.5 = half speed)
    speed: f64,
    /// Whether playback is paused
    paused: bool,
    /// Time spent paused
    paused_time: Duration,
    /// When pause started
    pause_start: Option<Instant>,
}

impl MacroPlayback {
    /// Create a new playback session
    pub fn new(macro_data: Macro) -> Self {
        Self {
            macro_data,
            current_index: 0,
            start_time: Instant::now(),
            played_ms: 0.0,
            speed: 1.0,
            paused: false,
            paused_time: Duration::ZERO,
            pause_start: None,
        }
    }

    /// Create a playback session with custom speed
    pub fn with_speed(macro_data: Macro, speed: f64) -> Self {
        let mut playback = Self::new(macro_data);
        playback.speed = speed;
        playback
    }

    /// Get the next event that should be executed now, if any
    pub fn next_event(&mut self) -> Option<MacroEvent> {
        self.next_event_at(Instant::now())
    }

    fn next_event_at(&mut self, now: Instant) -> Option<MacroEvent> {
        if self.paused || self.current_index >= self.macro_data.events.len() {
            return None;
        }

        let elapsed = self.running_time(now).as_millis() as u64;
        let event = &self.macro_data.events[self.current_index];
        let event_time = ((event.timestamp() as f64 - self.played_ms) / self.speed) as u64;

        if elapsed >= event_time {
            let event = event.clone();
            self.current_index += 1;
            Some(event)
        } else {
            None
        }
    }

    /// Time since `start_time`, less the finished pauses.
    fn running_time(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.start_time)
            .saturating_sub(self.paused_time)
    }

    /// Pause playback
    pub fn pause(&mut self) {
        self.pause_at(Instant::now());
    }

    fn pause_at(&mut self, now: Instant) {
        if !self.paused {
            self.paused = true;
            self.pause_start = Some(now);
        }
    }

    /// Resume playback
    pub fn resume(&mut self) {
        self.resume_at(Instant::now());
    }

    fn resume_at(&mut self, now: Instant) {
        if self.paused {
            if let Some(pause_start) = self.pause_start {
                self.paused_time += now.saturating_duration_since(pause_start);
            }
            self.paused = false;
            self.pause_start = None;
        }
    }

    /// Set playback speed, clamped to 0.1x-10x. NaN keeps the current speed.
    /// The new speed applies to what is left to play.
    pub fn set_speed(&mut self, speed: f64) {
        self.set_speed_at(speed, Instant::now());
    }

    fn set_speed_at(&mut self, speed: f64, now: Instant) {
        if speed.is_nan() || speed.clamp(0.1, 10.0) == self.speed {
            return;
        }
        // A running pause is not in `paused_time` yet: stop counting where it began.
        let until = self.pause_start.unwrap_or(now);
        let played = self.running_time(until).as_secs_f64() * 1000.0 * self.speed;
        // `with_speed` does not clamp, so the product can be NaN or negative.
        if played > 0.0 {
            self.played_ms += played;
        }
        self.start_time = until;
        self.paused_time = Duration::ZERO;
        self.speed = speed.clamp(0.1, 10.0);
    }

    /// Check if playback is finished
    pub fn is_finished(&self) -> bool {
        self.current_index >= self.macro_data.events.len()
    }

    /// Check if playback is paused
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Get current progress (current_index, total_events)
    pub fn progress(&self) -> (usize, usize) {
        (self.current_index, self.macro_data.events.len())
    }

    /// Get the macro name
    pub fn name(&self) -> &str {
        &self.macro_data.name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_nan_speed_keeps_the_current_speed() {
        let mut playback = MacroPlayback::with_speed(Macro::new("m"), 2.0);
        playback.set_speed(f64::NAN);
        assert_eq!(playback.speed, 2.0);
    }

    /// Keys due at 100 ms, 200 ms, ... 3000 ms of macro time.
    fn paced() -> Macro {
        let mut m = Macro::new("paced");
        for _ in 0..30 {
            m.add_delay(100).add_key("a");
        }
        m
    }

    /// Keys typed so far, after taking every event due `ms` after `start`.
    fn keys_at(playback: &mut MacroPlayback, start: Instant, ms: u64) -> usize {
        while playback
            .next_event_at(start + Duration::from_millis(ms))
            .is_some()
        {}
        playback.macro_data.events[..playback.current_index]
            .iter()
            .filter(|e| matches!(e, MacroEvent::KeyPress { .. }))
            .count()
    }

    #[test]
    fn a_faster_speed_applies_from_the_change() {
        let mut p = MacroPlayback::new(paced());
        let t0 = p.start_time;
        assert_eq!(keys_at(&mut p, t0, 1000), 10);
        p.set_speed_at(10.0, t0 + Duration::from_millis(1000));
        assert_eq!(keys_at(&mut p, t0, 1000), 10);
        assert_eq!(keys_at(&mut p, t0, 1050), 15);
    }

    #[test]
    fn a_slower_speed_applies_from_the_change() {
        let mut p = MacroPlayback::new(paced());
        let t0 = p.start_time;
        assert_eq!(keys_at(&mut p, t0, 1000), 10);
        p.set_speed_at(0.5, t0 + Duration::from_millis(1000));
        assert_eq!(keys_at(&mut p, t0, 1200), 11);
    }

    #[test]
    fn two_speed_changes_keep_the_time_played() {
        let mut p = MacroPlayback::new(paced());
        let t0 = p.start_time;
        p.set_speed_at(10.0, t0 + Duration::from_millis(1000));
        p.set_speed_at(1.0, t0 + Duration::from_millis(1100));
        assert_eq!(keys_at(&mut p, t0, 1100), 20);
        assert_eq!(keys_at(&mut p, t0, 1200), 21);
    }

    #[test]
    fn a_speed_change_while_paused_plays_no_paused_time() {
        let mut p = MacroPlayback::new(paced());
        let t0 = p.start_time;
        p.pause_at(t0 + Duration::from_millis(1000));
        p.set_speed_at(10.0, t0 + Duration::from_millis(5000));
        p.resume_at(t0 + Duration::from_millis(6000));
        assert_eq!(keys_at(&mut p, t0, 6000), 10);
        assert_eq!(keys_at(&mut p, t0, 6050), 15);
    }

    #[test]
    fn setting_the_same_speed_changes_nothing() {
        let mut p = MacroPlayback::with_speed(paced(), 3.0);
        let t0 = p.start_time;
        for ms in [1, 34, 67] {
            p.set_speed_at(3.0, t0 + Duration::from_millis(ms));
        }
        assert_eq!(keys_at(&mut p, t0, 99), 2);
        assert_eq!(keys_at(&mut p, t0, 100), 3);
    }

    #[test]
    fn test_macro_creation() {
        let mut macro_seq = Macro::new("Test");
        macro_seq.add_key("ctrl+c").add_delay(100).add_screenshot();

        assert_eq!(macro_seq.events.len(), 3);
        assert_eq!(macro_seq.name, "Test");
    }

    #[test]
    fn delay_arithmetic_saturates() {
        let mut macro_seq = Macro::new("Test");
        macro_seq.add_delay(u64::MAX).add_delay(5);
        assert_eq!(macro_seq.duration, u64::MAX);
        assert_eq!(macro_seq.events[1].timestamp(), u64::MAX);
    }

    #[test]
    fn test_key_parser() {
        assert_eq!(KeyParser::parse_key("ctrl+c"), vec![3]); // Ctrl+C
        assert_eq!(KeyParser::parse_key("enter"), vec![b'\r']);
        assert_eq!(KeyParser::parse_key("tab"), vec![b'\t']);
        assert_eq!(KeyParser::parse_key("a"), vec![b'a']);
    }

    #[test]
    fn test_key_parser_single_char_modifiers() {
        // Alt on top of Ctrl ESC-prefixes the control byte, as the shared
        // encoder does for a real Ctrl+Alt keypress (ARC-093).
        assert_eq!(KeyParser::parse_key("ctrl+alt+a"), vec![0x1b, 1]);
        assert_eq!(KeyParser::parse_key("Ctrl+Z"), vec![26]);
        assert_eq!(KeyParser::parse_key("alt+x"), vec![0x1b, b'x']);
        // Ctrl on a non-alphabetic key sends the key itself
        assert_eq!(KeyParser::parse_key("ctrl+1"), vec![b'1']);
        // Multi-byte characters are passed through as the original key bytes
        assert_eq!(KeyParser::parse_key("é"), "é".as_bytes().to_vec());
        assert_eq!(KeyParser::parse_key("alt+é"), "alt+é".as_bytes().to_vec());
    }

    #[test]
    fn single_ascii_characters_replay_as_themselves() {
        for byte in 0u8..=0x7f {
            let key = char::from(byte).to_string();
            assert_eq!(KeyParser::parse_key(&key), vec![byte], "byte {byte:#x}");
        }
        assert_eq!(KeyParser::parse_key("alt+X"), vec![0x1b, b'X']);
        assert_eq!(KeyParser::parse_key("shift+A"), vec![b'a']);
        assert_eq!(KeyParser::parse_key("CTRL+Z"), vec![26]);
    }

    /// RC-102: the recorder stores typed text whole when it parses to itself
    /// and one character at a time otherwise, so both must keep case.
    #[test]
    fn typed_text_keeps_case_and_key_names_ignore_it() {
        for text in ["Hello", "A", "+", "B", "Word"] {
            assert_eq!(KeyParser::parse_key(text), text.as_bytes(), "{text}");
        }
        for name in ["Enter", "F1", "CTRL+C", "Shift+Tab", "PgUp"] {
            assert_eq!(
                KeyParser::parse_key(name),
                KeyParser::parse_key(&name.to_lowercase()),
                "{name}"
            );
        }
    }

    #[test]
    fn key_parser_named_keys_carry_modifiers() {
        // Modifiers on named keys take the xterm parameter form.
        assert_eq!(KeyParser::parse_key("alt+f4"), b"\x1b[1;3S".to_vec());
        assert_eq!(KeyParser::parse_key("ctrl+alt+del"), b"\x1b[3;7~".to_vec());
        assert_eq!(KeyParser::parse_key("shift+enter"), b"\n".to_vec());
        assert_eq!(KeyParser::parse_key("shift+tab"), b"\x1b[Z".to_vec());
        assert_eq!(KeyParser::parse_key("up"), b"\x1b[A".to_vec());
        assert_eq!(KeyParser::parse_key("f12"), b"\x1b[24~".to_vec());
        assert_eq!(KeyParser::parse_key("ctrl+space"), vec![0x00]);
        assert_eq!(KeyParser::parse_key("ls"), b"ls".to_vec());
    }

    #[test]
    fn every_non_ascii_character_is_sent_as_its_own_bytes() {
        let mut buf = [0; 4];
        for c in ('\u{80}'..=char::MAX).filter(|c| !c.is_ascii()) {
            let text = c.encode_utf8(&mut buf);
            assert_eq!(
                KeyParser::parse_key(text),
                text.as_bytes(),
                "U+{:04X}",
                c as u32
            );
        }
    }

    #[test]
    fn macro_arrow_honors_application_cursor_mode() {
        let mut term = Terminal::new(80, 24);
        assert_eq!(KeyParser::encode_key("up", &term), b"\x1b[A".to_vec());
        term.process(b"\x1b[?1h");
        assert_eq!(KeyParser::encode_key("up", &term), b"\x1bOA".to_vec());
        assert_eq!(KeyParser::encode_key("home", &term), b"\x1bOH".to_vec());
        // Unknown names stay literal whatever the modes.
        assert_eq!(KeyParser::encode_key("é", &term), "é".as_bytes().to_vec());
    }

    #[test]
    fn macro_keys_follow_kitty_flags() {
        let mut term = Terminal::new(80, 24);
        term.process(b"\x1b[>1u");
        assert_eq!(
            KeyParser::encode_key("ctrl+c", &term),
            b"\x1b[99;5u".to_vec()
        );
        assert_eq!(KeyParser::encode_key("enter", &term), b"\r".to_vec());
        assert_eq!(
            KeyParser::encode_key("shift+enter", &term),
            b"\x1b[13;2u".to_vec()
        );
        // Plain text keys stay text under kitty level 1.
        assert_eq!(KeyParser::encode_key("a", &term), b"a".to_vec());
    }

    #[cfg(feature = "macro-yaml")]
    #[test]
    fn test_yaml_serialization() {
        let mut macro_seq = Macro::new("Test Macro");
        macro_seq
            .add_key("ctrl+shift+s")
            .add_delay(100)
            .add_screenshot_labeled(Some("test.png".to_string()));

        let yaml = macro_seq.to_yaml().unwrap();
        let loaded = Macro::from_yaml(&yaml).unwrap();

        assert_eq!(loaded.name, macro_seq.name);
        assert_eq!(loaded.events.len(), macro_seq.events.len());
    }

    #[test]
    fn test_playback() {
        let mut macro_seq = Macro::new("Test");
        macro_seq.add_key("a").add_delay(100).add_key("b");

        let mut playback = MacroPlayback::new(macro_seq);
        playback.set_speed(100.0); // Very fast for testing

        // Should get first event immediately
        assert!(playback.next_event().is_some());
        assert!(!playback.is_finished());
    }

    #[test]
    fn test_pause_resume() {
        let mut macro_seq = Macro::new("Test");
        macro_seq.add_key("a");

        let mut playback = MacroPlayback::new(macro_seq);
        playback.pause();
        assert!(playback.is_paused());

        playback.resume();
        assert!(!playback.is_paused());
    }

    #[test]
    fn text_holding_a_plus_is_sent_literally() {
        for text in ["a+b", "echo 1+1", "ctrl+a+b", "x+ctrl", "++", "ctrl+"] {
            assert_eq!(KeyParser::parse_key(text), text.as_bytes(), "{text:?}");
        }
    }

    #[test]
    fn the_plus_key_still_takes_modifiers() {
        assert_eq!(KeyParser::parse_key("+"), b"+");
        assert_eq!(KeyParser::parse_key("alt++"), b"\x1b+");
        assert_eq!(KeyParser::parse_key("shift++"), b"+");
        assert_ne!(KeyParser::parse_key("ctrl++"), b"ctrl++");
        assert_eq!(KeyParser::parse_key("Ctrl+Alt+c"), b"\x1b\x03");
    }
    #[test]
    fn a_wall_clock_step_does_not_make_later_events_due() {
        let mut macro_seq = Macro::new("m");
        macro_seq.add_delay(60_000);
        let mut playback = MacroPlayback::new(macro_seq);
        // A start ahead of the clock: what a backward step looks like.
        playback.start_time = Instant::now() + Duration::from_secs(3600);
        assert!(playback.next_event().is_none());
    }

    #[test]
    fn paused_time_does_not_count_towards_an_event() {
        let mut macro_seq = Macro::new("m");
        macro_seq.add_delay(5_000);
        let mut playback = MacroPlayback::new(macro_seq);
        // Short, so a freshly booted machine has an instant that far back.
        let ago = Instant::now()
            .checked_sub(Duration::from_secs(10))
            .expect("ten seconds of uptime");
        // Paused for the whole time since the start.
        playback.start_time = ago;
        playback.paused = true;
        playback.pause_start = Some(ago);
        playback.resume();
        assert!(playback.next_event().is_none());
    }
}
