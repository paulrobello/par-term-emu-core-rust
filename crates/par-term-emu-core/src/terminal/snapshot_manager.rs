//! Snapshot manager for the Instant Replay feature.
//!
//! Manages a rolling buffer of [`TerminalSnapshot`] entries with associated
//! input bytes, providing size-based eviction and input-stream reconstruction.
//! Each entry captures a point-in-time snapshot plus the bytes that were fed
//! to `Terminal::process()` *after* the snapshot was taken.

use super::replay_snapshot::TerminalSnapshot;
use super::Terminal;
use crate::graphics::kitty::FileMediaMode;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Default maximum memory budget for stored snapshots (4 MiB).
/// cap: Memory held by snapshots retained from processed terminal output.
pub const DEFAULT_MAX_MEMORY_BYTES: usize = 4 * 1024 * 1024;

/// Default interval between automatic snapshots (30 seconds).
pub const DEFAULT_SNAPSHOT_INTERVAL_SECS: u64 = 30;

/// A single entry in the snapshot ring buffer.
///
/// Contains a terminal snapshot and the input bytes that were fed to
/// `Terminal::process()` after this snapshot was captured.
#[derive(Debug, Clone)]
pub struct SnapshotEntry {
    /// The captured terminal state.
    pub snapshot: TerminalSnapshot,
    /// Bytes fed to `Terminal::process()` after this snapshot was taken.
    pub input_bytes: Vec<u8>,
}

impl SnapshotEntry {
    /// Estimate the total memory footprint of this entry in bytes.
    pub fn size_bytes(&self) -> usize {
        self.snapshot.estimated_size_bytes + self.input_bytes.len()
    }
}

/// Host settings that change how input bytes are applied, and the program
/// state a [`TerminalSnapshot`] does not carry.
#[derive(Debug, Clone)]
struct HostSettings {
    width_config: crate::unicode_width_config::WidthConfig,
    normalization_form: crate::unicode_normalization_config::NormalizationForm,
    codepoint_widths: bool,
    cell_borders: bool,
    /// Host colours, and the program's and their XTPUSHCOLORS stack.
    theme: super::ColorThemeState,
    pixels: super::PixelSizeState,
    cell_dimensions: (u32, u32),
    sixel_limits: crate::sixel::SixelLimits,
    disable_insecure_sequences: bool,
    max_osc_data_length: usize,
    file_media_off: bool,
    graphics_enabled: bool,
    /// Holds the user variables, the one part a program can make large.
    badge: super::state::BadgeState,
    pointer: super::state::PointerShapeState,
    progress: super::state::ProgressBellState,
}

impl HostSettings {
    fn of(terminal: &Terminal) -> Self {
        Self {
            width_config: terminal.unicode_state.width_config,
            normalization_form: terminal.normalization_form(),
            codepoint_widths: terminal.codepoint_widths(),
            cell_borders: terminal.cell_borders_enabled(),
            theme: terminal.theme.clone(),
            pixels: terminal.pixels,
            cell_dimensions: terminal.graphics.cell_dimensions,
            sixel_limits: terminal.graphics.sixel_limits,
            disable_insecure_sequences: terminal.disable_insecure_sequences(),
            max_osc_data_length: terminal.max_osc_data_length(),
            file_media_off: terminal.allow_file_media() == FileMediaMode::Off,
            graphics_enabled: terminal.graphics_enabled(),
            badge: terminal.badge_state.clone(),
            pointer: terminal.pointer_state.clone(),
            progress: terminal.progress_state.clone(),
        }
    }

    /// Bytes of the strings copied from program output, for the memory budget.
    fn copied_string_bytes(&self) -> usize {
        let len = |s: &Option<String>| s.as_ref().map_or(0, String::len);
        let vars = &self.badge.session_variables;
        let named = [
            &vars.hostname,
            &vars.username,
            &vars.path,
            &vars.job,
            &vars.last_command,
            &vars.profile_name,
            &vars.tty,
            &vars.selection,
            &vars.tmux_pane_title,
            &vars.session_name,
            &vars.title,
        ];
        let custom: usize = vars.custom.iter().map(|(k, v)| k.len() + v.len()).sum();
        let bars: usize = self
            .progress
            .named_progress_bars
            .values()
            // The id is stored as key, field and order entry.
            .map(|b| 3 * b.id.len() + len(&b.label))
            .sum();
        named.into_iter().map(len).sum::<usize>()
            + custom
            + bars
            + len(&self.badge.badge_format)
            + len(&self.badge.announced)
            + len(&self.pointer.shape)
    }

    fn apply(&self, terminal: &mut Terminal) {
        terminal.set_width_config(self.width_config);
        terminal.set_normalization_form(self.normalization_form);
        terminal.set_codepoint_widths(self.codepoint_widths);
        terminal.set_cell_borders(self.cell_borders);
        terminal.theme = self.theme.clone();
        terminal.set_graphics_enabled(self.graphics_enabled);
        terminal.badge_state = self.badge.clone();
        terminal.pointer_state = self.pointer.clone();
        terminal.progress_state = self.progress.clone();
        // Both as recorded: a host may set the cell size apart from the
        // text-area size.
        terminal.pixels = self.pixels;
        terminal.graphics.cell_dimensions = self.cell_dimensions;
        terminal.graphics.sixel_limits = self.sixel_limits;
        terminal.set_disable_insecure_sequences(self.disable_insecure_sequences);
        terminal.set_max_osc_data_length(self.max_osc_data_length);
        // Only `Off` is passed on, so a replay reads no more files than a
        // default terminal.
        if self.file_media_off {
            terminal.set_allow_file_media(FileMediaMode::Off);
        }
    }
}

/// Manages a rolling buffer of terminal snapshots with size-based eviction.
///
/// The manager captures periodic snapshots of terminal state and records
/// the input bytes processed between snapshots. This allows reconstructing
/// terminal state at any point by restoring a snapshot and replaying the
/// subsequent input bytes.
#[derive(Debug)]
pub struct SnapshotManager {
    /// Ring buffer of snapshot entries, oldest first.
    entries: VecDeque<SnapshotEntry>,
    /// Maximum memory budget for all stored entries.
    max_memory_bytes: usize,
    /// Current total memory usage of all stored entries.
    current_memory_bytes: usize,
    /// Minimum interval between automatic snapshots.
    snapshot_interval: Duration,
    /// When the last snapshot was taken (wall-clock).
    last_snapshot_time: Option<Instant>,
    /// Whether the manager is enabled.
    enabled: bool,
    /// One per entry, in step with `entries`: the settings its terminal had.
    entry_settings: VecDeque<Option<HostSettings>>,
    /// Settings of the terminal last passed to `take_snapshot`, which an
    /// entry from `push_entry` takes.
    last_settings: Option<HostSettings>,
    /// Output was missed while disabled, so the newest entry takes no more
    /// bytes.
    gap: bool,
}

impl SnapshotManager {
    /// Create a new snapshot manager with the given memory budget and interval.
    pub fn new(max_memory_bytes: usize, snapshot_interval: Duration) -> Self {
        Self {
            entries: VecDeque::new(),
            max_memory_bytes,
            current_memory_bytes: 0,
            snapshot_interval,
            last_snapshot_time: None,
            enabled: true,
            entry_settings: VecDeque::new(),
            last_settings: None,
            gap: false,
        }
    }

    /// Create a new snapshot manager with default settings.
    pub fn with_defaults() -> Self {
        Self::new(
            DEFAULT_MAX_MEMORY_BYTES,
            Duration::from_secs(DEFAULT_SNAPSHOT_INTERVAL_SECS),
        )
    }

    /// Check whether enough time has elapsed since the last snapshot.
    ///
    /// Returns `true` if the manager is enabled and the snapshot interval
    /// has elapsed (or no snapshot has been taken yet).
    pub fn should_snapshot(&self) -> bool {
        if !self.enabled {
            return false;
        }
        match self.last_snapshot_time {
            None => true,
            Some(last) => last.elapsed() >= self.snapshot_interval,
        }
    }

    /// Capture a snapshot of the current terminal state and append it.
    ///
    /// Returns the index of the newly added entry. Evicts oldest entries
    /// if the memory budget is exceeded (always keeps at least one entry).
    ///
    /// Also notes the terminal's host settings (width, normalization, cell
    /// borders, colours, pixel and cell size, sixel limits, the insecure
    /// sequence and OSC length limits, whether graphics are accepted, and
    /// Kitty file media set to `Off`)
    /// and the pointer shape, badge format, session and user variables,
    /// progress bars and bell count, which [`reconstruct_at`](Self::reconstruct_at) applies to the frames
    /// of this entry.
    pub fn take_snapshot(&mut self, terminal: &Terminal) -> usize {
        let settings = HostSettings::of(terminal);
        let mut snapshot = terminal.capture_snapshot();
        snapshot.estimated_size_bytes += settings.copied_string_bytes();
        self.last_settings = Some(settings);
        let entry = SnapshotEntry {
            snapshot,
            input_bytes: Vec::new(),
        };
        self.current_memory_bytes += entry.size_bytes();
        self.entries.push_back(entry);
        self.entry_settings.push_back(self.last_settings.clone());
        self.gap = false;
        self.last_snapshot_time = Some(Instant::now());
        self.evict();
        self.entries.len() - 1
    }

    /// Record input bytes that were fed to `Terminal::process()`.
    ///
    /// The bytes are appended to the most recent entry's `input_bytes`.
    /// No-op if the manager is disabled or has no entries, and after it was
    /// enabled again until the next snapshot.
    ///
    /// Resizes are not recorded: only bytes are kept. Call
    /// [`take_snapshot`](Self::take_snapshot) right after each resize, or the
    /// frames replayed from the current entry keep the old size.
    pub fn record_input(&mut self, bytes: &[u8]) {
        if !self.enabled || self.gap || self.entries.is_empty() {
            return;
        }
        if let Some(entry) = self.entries.back_mut() {
            self.current_memory_bytes += bytes.len();
            entry.input_bytes.extend_from_slice(bytes);
        }
        self.evict();
    }

    /// Return the number of stored entries.
    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    /// Get a reference to the entry at the given index.
    pub fn get_entry(&self, index: usize) -> Option<&SnapshotEntry> {
        self.entries.get(index)
    }

    /// Return the current total memory usage of all entries.
    pub fn memory_usage(&self) -> usize {
        self.current_memory_bytes
    }

    /// Return the maximum memory budget.
    pub fn max_memory(&self) -> usize {
        self.max_memory_bytes
    }

    /// Set the maximum memory budget, triggering eviction if needed.
    pub fn set_max_memory(&mut self, max_bytes: usize) {
        self.max_memory_bytes = max_bytes;
        self.evict();
    }

    /// Return the current snapshot interval.
    pub fn snapshot_interval(&self) -> Duration {
        self.snapshot_interval
    }

    /// Set the snapshot interval.
    pub fn set_snapshot_interval(&mut self, interval: Duration) {
        self.snapshot_interval = interval;
    }

    /// Set whether the manager is enabled.
    ///
    /// Output fed while disabled is not recorded. On enabling again a
    /// snapshot is due at once, and [`record_input`](Self::record_input)
    /// ignores bytes until there is one.
    pub fn set_enabled(&mut self, enabled: bool) {
        if enabled && !self.enabled {
            self.last_snapshot_time = None;
            self.gap = !self.entries.is_empty();
        }
        self.enabled = enabled;
    }

    /// Return whether the manager is enabled.
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Clear all entries and reset memory tracking.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.entry_settings.clear();
        self.current_memory_bytes = 0;
        self.last_snapshot_time = None;
        self.gap = false;
    }

    /// Return the time range of stored snapshots as `(oldest_ms, newest_ms)`.
    ///
    /// Returns `None` if there are no entries.
    pub fn time_range(&self) -> Option<(u64, u64)> {
        let oldest = self.entries.front()?.snapshot.timestamp;
        let newest = self.entries.back()?.snapshot.timestamp;
        Some((oldest, newest))
    }

    /// Take over another manager's host settings, which its entries do not
    /// carry. Call after pushing a copy of each of its entries.
    pub(super) fn copy_host_settings(&mut self, from: &SnapshotManager) {
        self.entry_settings = from.entry_settings.clone();
        self.last_settings = from.last_settings.clone();
    }

    /// Push a pre-built entry into the buffer.
    ///
    /// Useful for cloning or rebuilding a manager from serialized data.
    pub fn push_entry(&mut self, entry: SnapshotEntry) {
        self.current_memory_bytes += entry.size_bytes();
        self.entries.push_back(entry);
        self.entry_settings.push_back(self.last_settings.clone());
        self.gap = false;
        self.evict();
    }

    /// Reconstruct a terminal at the state represented by `entry_index`
    /// with input replayed up to `byte_offset`.
    ///
    /// Creates a fresh terminal, restores the snapshot, then replays
    /// `input_bytes[..byte_offset]`. The byte offset is clamped to the
    /// available input length.
    ///
    /// Returns `None` if the entry index is out of bounds.
    pub fn reconstruct_at(&self, entry_index: usize, byte_offset: usize) -> Option<Terminal> {
        let entry = self.entries.get(entry_index)?;
        let snap = &entry.snapshot;

        let mut terminal =
            Terminal::with_scrollback(snap.cols, snap.rows, snap.grid.max_scrollback);
        if let Some(Some(settings)) = self.entry_settings.get(entry_index) {
            settings.apply(&mut terminal);
        }
        terminal.restore_from_snapshot(snap.clone());

        let clamped = byte_offset.min(entry.input_bytes.len());
        if clamped > 0 {
            terminal.process(&entry.input_bytes[..clamped]);
        }

        Some(terminal)
    }

    /// Find the entry index whose snapshot timestamp is closest to (but not
    /// after) the given Unix-millisecond timestamp.
    ///
    /// Uses binary search. Returns `Some(0)` if the timestamp predates all
    /// entries but entries exist. Returns `None` only when the manager is empty.
    pub fn find_entry_for_timestamp(&self, timestamp: u64) -> Option<usize> {
        if self.entries.is_empty() {
            return None;
        }

        // Binary search: find the rightmost entry with ts <= timestamp.
        let mut lo: usize = 0;
        let mut hi: usize = self.entries.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.entries[mid].snapshot.timestamp <= timestamp {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }

        // lo is now the first entry with ts > timestamp.
        // We want the entry just before that, or 0 if timestamp < all entries.
        if lo == 0 {
            Some(0)
        } else {
            Some(lo - 1)
        }
    }

    /// Evict oldest entries while over budget, keeping at least one entry.
    fn evict(&mut self) {
        while self.current_memory_bytes > self.max_memory_bytes && self.entries.len() > 1 {
            if let Some(removed) = self.entries.pop_front() {
                self.entry_settings.pop_front();
                self.current_memory_bytes = self
                    .current_memory_bytes
                    .saturating_sub(removed.size_bytes());
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Helper: create a small terminal and return it. Shared with the
    /// replay tests, which build on snapshot-manager fixtures.
    pub(crate) fn make_terminal() -> Terminal {
        Terminal::new(20, 5)
    }

    // ---- Task 5 Tests ----

    #[test]
    fn test_creation() {
        let mgr = SnapshotManager::new(1024, Duration::from_secs(10));
        assert_eq!(mgr.entry_count(), 0);
        assert_eq!(mgr.memory_usage(), 0);
        assert_eq!(mgr.max_memory(), 1024);
        assert!(mgr.is_enabled());
        assert_eq!(mgr.snapshot_interval(), Duration::from_secs(10));
    }

    #[test]
    fn test_with_defaults() {
        let mgr = SnapshotManager::with_defaults();
        assert_eq!(mgr.max_memory(), DEFAULT_MAX_MEMORY_BYTES);
        assert_eq!(
            mgr.snapshot_interval(),
            Duration::from_secs(DEFAULT_SNAPSHOT_INTERVAL_SECS)
        );
    }

    #[test]
    fn test_take_snapshot() {
        let term = make_terminal();
        let mut mgr = SnapshotManager::new(1024 * 1024, Duration::from_secs(1));
        let idx = mgr.take_snapshot(&term);
        assert_eq!(idx, 0);
        assert_eq!(mgr.entry_count(), 1);
        assert!(mgr.memory_usage() > 0);

        let entry = mgr.get_entry(0).unwrap();
        assert!(entry.input_bytes.is_empty());
        assert_eq!(entry.snapshot.cols, 20);
        assert_eq!(entry.snapshot.rows, 5);
    }

    #[test]
    fn test_record_input() {
        let term = make_terminal();
        let mut mgr = SnapshotManager::new(1024 * 1024, Duration::from_secs(1));
        mgr.take_snapshot(&term);

        let data = b"hello world";
        mgr.record_input(data);

        let entry = mgr.get_entry(0).unwrap();
        assert_eq!(entry.input_bytes, b"hello world");
        // Memory should include the input bytes
        assert!(mgr.memory_usage() >= data.len());
    }

    #[test]
    fn test_record_input_no_entry() {
        let mut mgr = SnapshotManager::new(1024 * 1024, Duration::from_secs(1));
        // Should be a no-op, not panic
        mgr.record_input(b"orphan bytes");
        assert_eq!(mgr.entry_count(), 0);
    }

    #[test]
    fn test_multiple_snapshots() {
        let term = make_terminal();
        let mut mgr = SnapshotManager::new(1024 * 1024, Duration::from_secs(0));
        let i0 = mgr.take_snapshot(&term);
        mgr.record_input(b"first");
        let i1 = mgr.take_snapshot(&term);
        mgr.record_input(b"second");
        let i2 = mgr.take_snapshot(&term);

        assert_eq!(i0, 0);
        assert_eq!(i1, 1);
        assert_eq!(i2, 2);
        assert_eq!(mgr.entry_count(), 3);
        assert_eq!(mgr.get_entry(0).unwrap().input_bytes, b"first");
        assert_eq!(mgr.get_entry(1).unwrap().input_bytes, b"second");
        assert!(mgr.get_entry(2).unwrap().input_bytes.is_empty());
    }

    #[test]
    fn test_eviction_keeps_at_least_one() {
        let term = make_terminal();
        // Very small budget — smaller than a single snapshot
        let mut mgr = SnapshotManager::new(1, Duration::from_secs(0));
        mgr.take_snapshot(&term);
        mgr.take_snapshot(&term);
        // Should keep at least 1 entry even though over budget
        assert_eq!(mgr.entry_count(), 1);
    }

    #[test]
    fn test_eviction_reduces_memory() {
        let term = make_terminal();
        let mut mgr = SnapshotManager::new(1024 * 1024, Duration::from_secs(0));

        // Take some snapshots
        mgr.take_snapshot(&term);
        mgr.record_input(&vec![0u8; 1024]);
        mgr.take_snapshot(&term);
        mgr.record_input(&vec![0u8; 1024]);
        mgr.take_snapshot(&term);

        let mem_before = mgr.memory_usage();
        let count_before = mgr.entry_count();
        assert_eq!(count_before, 3);

        // Now reduce budget to force eviction
        let single_snap_size = mgr.get_entry(0).unwrap().size_bytes();
        mgr.set_max_memory(single_snap_size + 1);

        assert!(mgr.entry_count() < count_before);
        assert!(mgr.memory_usage() < mem_before);
    }

    #[test]
    fn test_should_snapshot_initially_true() {
        let mgr = SnapshotManager::new(1024 * 1024, Duration::from_secs(30));
        assert!(mgr.should_snapshot());
    }

    #[test]
    fn test_should_snapshot_false_after_recent() {
        let term = make_terminal();
        let mut mgr = SnapshotManager::new(1024 * 1024, Duration::from_secs(60));
        mgr.take_snapshot(&term);
        // Just took a snapshot, interval is 60s, so should be false
        assert!(!mgr.should_snapshot());
    }

    #[test]
    fn test_disabled_manager() {
        let term = make_terminal();
        let mut mgr = SnapshotManager::new(1024 * 1024, Duration::from_secs(0));
        mgr.set_enabled(false);
        assert!(!mgr.is_enabled());
        assert!(!mgr.should_snapshot());

        // record_input should be a no-op when disabled
        mgr.take_snapshot(&term); // take_snapshot doesn't check enabled
        mgr.set_enabled(false);
        mgr.record_input(b"ignored");
        assert!(mgr.get_entry(0).unwrap().input_bytes.is_empty());
    }

    /// The text of the last frame the manager would replay.
    fn last_frame(mgr: &SnapshotManager) -> String {
        let index = mgr.entry_count() - 1;
        let len = mgr.get_entry(index).unwrap().input_bytes.len();
        mgr.reconstruct_at(index, len)
            .unwrap()
            .content()
            .trim()
            .to_string()
    }

    #[test]
    fn test_output_after_a_pause_waits_for_a_snapshot() {
        let mut term = make_terminal();
        let mut mgr = SnapshotManager::new(1024 * 1024, Duration::from_secs(60));
        let feed = |term: &mut Terminal, mgr: &mut SnapshotManager, bytes: &[u8]| {
            term.process(bytes);
            mgr.record_input(bytes);
        };
        mgr.take_snapshot(&term);
        feed(&mut term, &mut mgr, b"one");
        mgr.set_enabled(false);
        feed(&mut term, &mut mgr, b"\x1b[2J\x1b[Htwo");
        mgr.set_enabled(true);
        assert!(mgr.should_snapshot(), "a snapshot is due at once");

        // A host that does not ask yet records nothing.
        feed(&mut term, &mut mgr, b" three");
        assert_eq!(mgr.get_entry(0).unwrap().input_bytes, b"one");
        assert_eq!(last_frame(&mgr), "one");

        mgr.take_snapshot(&term);
        feed(&mut term, &mut mgr, b" four");
        assert_eq!(last_frame(&mgr), "two three four");
    }

    #[test]
    fn test_repeated_enable_keeps_recording() {
        let mut mgr = SnapshotManager::new(1024 * 1024, Duration::from_secs(60));
        mgr.take_snapshot(&make_terminal());
        mgr.set_enabled(true);
        assert!(!mgr.should_snapshot());
        mgr.record_input(b"kept");
        assert_eq!(mgr.get_entry(0).unwrap().input_bytes, b"kept");
    }

    #[test]
    fn test_pause_before_the_first_snapshot_changes_nothing() {
        let mut mgr = SnapshotManager::new(1024 * 1024, Duration::from_secs(60));
        mgr.set_enabled(false);
        mgr.set_enabled(true);
        assert!(mgr.should_snapshot());
        let term = make_terminal();
        let entry = {
            let mut other = SnapshotManager::with_defaults();
            other.take_snapshot(&term);
            other.get_entry(0).unwrap().clone()
        };
        // An entry pushed after a pause records again.
        mgr.push_entry(entry);
        mgr.set_enabled(false);
        mgr.set_enabled(true);
        mgr.push_entry(mgr.get_entry(0).unwrap().clone());
        mgr.record_input(b"kept");
        assert_eq!(mgr.get_entry(1).unwrap().input_bytes, b"kept");
    }

    #[test]
    fn test_reconstruct_keeps_pointer_badge_variables_and_progress() {
        let mut live = make_terminal();
        live.process(
            b"\x1b]22;text\x07\x1b]1337;SetBadgeFormat=aGk=\x07\x1b]1337;SetUserVar=k=dg==\x07\
              \x1b]9;4;1;40\x07\x1b]934;set;build;percent=55;label=b\x07\x07",
        );
        let mut mgr = SnapshotManager::with_defaults();
        mgr.take_snapshot(&live);
        let frame = mgr.reconstruct_at(0, 0).unwrap();
        assert_eq!(frame.pointer_shape(), Some("text"));
        assert_eq!(frame.badge_format(), live.badge_format());
        assert_eq!(frame.get_user_var("k"), Some("v"));
        assert_eq!(frame.progress_value(), 40);
        assert_eq!(frame.named_progress_bars(), live.named_progress_bars());
        assert!(!frame.named_progress_bars().is_empty());
        assert_ne!(frame.bell_count(), 0);
        assert_eq!(frame.bell_count(), live.bell_count());
    }

    #[test]
    fn test_user_variables_count_against_the_memory_budget() {
        let mut live = make_terminal();
        let mut mgr = SnapshotManager::new(64 * 1024 * 1024, Duration::from_secs(60));
        mgr.take_snapshot(&live);
        let before = mgr.memory_usage();
        live.set_user_var("big".to_string(), "v".repeat(100_000));
        mgr.clear();
        mgr.take_snapshot(&live);
        assert!(
            mgr.memory_usage() >= before + 100_000,
            "{} {before}",
            mgr.memory_usage()
        );
    }

    #[test]
    fn test_clear() {
        let term = make_terminal();
        let mut mgr = SnapshotManager::new(1024 * 1024, Duration::from_secs(0));
        mgr.take_snapshot(&term);
        mgr.record_input(b"data");
        assert!(mgr.entry_count() > 0);
        assert!(mgr.memory_usage() > 0);

        mgr.clear();
        assert_eq!(mgr.entry_count(), 0);
        assert_eq!(mgr.memory_usage(), 0);
        // After clearing, should_snapshot should be true again
        assert!(mgr.should_snapshot());
    }

    #[test]
    fn test_time_range() {
        let term = make_terminal();
        let mut mgr = SnapshotManager::new(1024 * 1024, Duration::from_secs(0));

        assert!(mgr.time_range().is_none());

        mgr.take_snapshot(&term);
        let (oldest, newest) = mgr.time_range().unwrap();
        assert_eq!(oldest, newest); // Only one entry

        mgr.take_snapshot(&term);
        let (oldest2, newest2) = mgr.time_range().unwrap();
        assert!(newest2 >= oldest2);
    }

    #[test]
    fn test_set_max_memory_triggers_eviction() {
        let term = make_terminal();
        let mut mgr = SnapshotManager::new(1024 * 1024, Duration::from_secs(0));
        mgr.take_snapshot(&term);
        mgr.take_snapshot(&term);
        mgr.take_snapshot(&term);
        assert_eq!(mgr.entry_count(), 3);

        // Shrink to force eviction (keep at least 1)
        mgr.set_max_memory(1);
        assert_eq!(mgr.entry_count(), 1);
    }

    #[test]
    fn test_push_entry() {
        let term = make_terminal();
        let snap = term.capture_snapshot();
        let entry = SnapshotEntry {
            snapshot: snap,
            input_bytes: vec![1, 2, 3],
        };
        let mut mgr = SnapshotManager::new(1024 * 1024, Duration::from_secs(0));
        mgr.push_entry(entry);
        assert_eq!(mgr.entry_count(), 1);
        assert_eq!(mgr.get_entry(0).unwrap().input_bytes, vec![1, 2, 3]);
    }

    #[test]
    fn test_snapshot_entry_size_bytes() {
        let term = make_terminal();
        let snap = term.capture_snapshot();
        let entry = SnapshotEntry {
            snapshot: snap.clone(),
            input_bytes: vec![0u8; 100],
        };
        assert_eq!(entry.size_bytes(), snap.estimated_size_bytes + 100);
    }

    // ---- Task 6 Tests ----

    #[test]
    fn test_reconstruct_at_entry_start() {
        // Reconstruct at byte_offset=0 means just restore the snapshot, no replay
        let mut term = make_terminal();
        term.process(b"Hello");

        let mut mgr = SnapshotManager::new(1024 * 1024, Duration::from_secs(0));
        mgr.take_snapshot(&term);
        mgr.record_input(b"World");

        let reconstructed = mgr.reconstruct_at(0, 0).unwrap();
        // Should match the snapshot state (before "World" was processed)
        let grid = reconstructed.grid();
        let cell = grid.get(0, 0).unwrap();
        assert_eq!(cell.c, 'H');
    }

    #[test]
    fn test_reconstruct_with_full_input_replay() {
        let mut term = make_terminal();
        let mut mgr = SnapshotManager::new(1024 * 1024, Duration::from_secs(0));
        mgr.take_snapshot(&term);

        let input = b"ABCDE";
        term.process(input);
        mgr.record_input(input);

        // Replay all input bytes
        let reconstructed = mgr.reconstruct_at(0, input.len()).unwrap();
        let grid = reconstructed.grid();
        assert_eq!(grid.get(0, 0).unwrap().c, 'A');
        assert_eq!(grid.get(1, 0).unwrap().c, 'B');
        assert_eq!(grid.get(4, 0).unwrap().c, 'E');
    }

    #[test]
    fn test_reconstruct_with_partial_replay() {
        let mut term = make_terminal();
        let mut mgr = SnapshotManager::new(1024 * 1024, Duration::from_secs(0));
        mgr.take_snapshot(&term);

        let input = b"ABCDE";
        term.process(input);
        mgr.record_input(input);

        // Replay only first 3 bytes => should see "ABC" but not "DE"
        let reconstructed = mgr.reconstruct_at(0, 3).unwrap();
        let grid = reconstructed.grid();
        assert_eq!(grid.get(0, 0).unwrap().c, 'A');
        assert_eq!(grid.get(1, 0).unwrap().c, 'B');
        assert_eq!(grid.get(2, 0).unwrap().c, 'C');
        // Column 3 should still be the default (space)
        assert_eq!(grid.get(3, 0).unwrap().c, ' ');
    }

    #[test]
    fn test_reconstruct_invalid_index() {
        let mgr = SnapshotManager::new(1024 * 1024, Duration::from_secs(0));
        assert!(mgr.reconstruct_at(0, 0).is_none());
        assert!(mgr.reconstruct_at(99, 0).is_none());
    }

    #[test]
    fn test_reconstruct_clamps_byte_offset() {
        let mut term = make_terminal();
        let mut mgr = SnapshotManager::new(1024 * 1024, Duration::from_secs(0));
        mgr.take_snapshot(&term);

        let input = b"XY";
        term.process(input);
        mgr.record_input(input);

        // Request offset way beyond available bytes — should clamp
        let reconstructed = mgr.reconstruct_at(0, 9999).unwrap();
        let grid = reconstructed.grid();
        assert_eq!(grid.get(0, 0).unwrap().c, 'X');
        assert_eq!(grid.get(1, 0).unwrap().c, 'Y');
    }

    #[test]
    fn test_find_entry_for_timestamp_exact_match() {
        let term = make_terminal();
        let mut mgr = SnapshotManager::new(1024 * 1024, Duration::from_secs(0));
        mgr.take_snapshot(&term);

        let ts = mgr.get_entry(0).unwrap().snapshot.timestamp;
        assert_eq!(mgr.find_entry_for_timestamp(ts), Some(0));
    }

    #[test]
    fn test_find_entry_for_timestamp_between() {
        let term = make_terminal();
        let mut mgr = SnapshotManager::new(1024 * 1024, Duration::from_secs(0));
        mgr.take_snapshot(&term);
        // Manually push an entry with a known later timestamp
        let mut snap2 = term.capture_snapshot();
        snap2.timestamp = mgr.get_entry(0).unwrap().snapshot.timestamp + 1000;
        snap2.estimated_size_bytes = snap2.estimate_size();
        mgr.push_entry(SnapshotEntry {
            snapshot: snap2,
            input_bytes: Vec::new(),
        });

        let ts0 = mgr.get_entry(0).unwrap().snapshot.timestamp;
        let ts1 = mgr.get_entry(1).unwrap().snapshot.timestamp;
        let between = ts0 + 500;
        assert!(between < ts1);

        // Should return index 0 (last entry with ts <= between)
        assert_eq!(mgr.find_entry_for_timestamp(between), Some(0));
    }

    #[test]
    fn test_find_entry_for_timestamp_before_all() {
        let term = make_terminal();
        let mut mgr = SnapshotManager::new(1024 * 1024, Duration::from_secs(0));
        mgr.take_snapshot(&term);

        // Timestamp before any entry
        assert_eq!(mgr.find_entry_for_timestamp(0), Some(0));
    }

    #[test]
    fn test_find_entry_for_timestamp_empty() {
        let mgr = SnapshotManager::new(1024 * 1024, Duration::from_secs(0));
        assert_eq!(mgr.find_entry_for_timestamp(12345), None);
    }

    #[test]
    fn test_find_entry_for_timestamp_after_all() {
        let term = make_terminal();
        let mut mgr = SnapshotManager::new(1024 * 1024, Duration::from_secs(0));
        mgr.take_snapshot(&term);
        mgr.take_snapshot(&term);

        // Timestamp far in the future
        assert_eq!(
            mgr.find_entry_for_timestamp(u64::MAX),
            Some(mgr.entry_count() - 1)
        );
    }

    #[test]
    fn a_snapshot_after_each_resize_keeps_the_replay_equal_to_live() {
        let mut live = Terminal::new(20, 5);
        let mut mgr = SnapshotManager::with_defaults();
        mgr.take_snapshot(&live);
        live.process(b"abc\r\n");
        mgr.record_input(b"abc\r\n");
        live.resize(40, 10);
        mgr.take_snapshot(&live);
        let later = b"\x1b[4;12Hhere 01234567890";
        live.process(later);
        mgr.record_input(later);

        let frame = mgr.reconstruct_at(1, later.len()).unwrap();
        assert_eq!(frame.size(), (40, 10));
        assert_eq!(frame.content(), live.content());
    }

    #[test]
    fn a_frame_applies_bytes_with_the_recorded_terminals_settings() {
        use crate::unicode_normalization_config::NormalizationForm;
        use crate::unicode_width_config::AmbiguousWidth;

        type Configure = fn(&mut Terminal);
        let sixel = b"\x1bPq#0;2;0;0;0!20~-!20~-!20~-!20~-!20~-!20~-!20~-!20~\x1b\\X";
        let cases: [(&str, Configure, &[u8]); 9] = [
            ("pixel size", |t| t.set_pixel_size(800, 800), sixel),
            ("cell dimensions", |t| t.set_cell_dimensions(8, 40), sixel),
            (
                "insecure sequences",
                |t| t.set_disable_insecure_sequences(true),
                sixel,
            ),
            (
                "OSC data length",
                |t| t.set_max_osc_data_length(8),
                b"\x1b]4;1;#010203\x07x",
            ),
            ("sixel limits", |t| t.set_sixel_limits(4, 6, 10), sixel),
            (
                "code point widths",
                |t| t.set_codepoint_widths(true),
                "\u{1f468}\u{200d}\u{1f469}x".as_bytes(),
            ),
            (
                "cell borders",
                |t| t.set_cell_borders(true),
                b"\x1bP1+bcell-border;pen;5;8;p3;0;1\x1b\\abc",
            ),
            (
                "ambiguous width",
                |t| t.set_ambiguous_width(AmbiguousWidth::Wide),
                "\u{b1}x".as_bytes(),
            ),
            (
                "normalization form",
                |t| t.set_normalization_form(NormalizationForm::NFD),
                "\u{e9}x".as_bytes(),
            ),
        ];
        let state = |t: &Terminal| {
            let cells: Vec<_> = t
                .grid()
                .row(0)
                .unwrap()
                .iter()
                .map(|c| (c.get_grapheme(), c.border_id() != 0))
                .collect();
            let images: Vec<_> = t
                .all_graphics()
                .iter()
                .map(|g| (g.width, g.height))
                .collect();
            let cursor = (t.cursor().col, t.cursor().row);
            (cursor, cells, images, t.program_color_sequences())
        };

        for (name, configure, bytes) in cases {
            let mut live = Terminal::new(20, 5);
            configure(&mut live);
            let mut mgr = SnapshotManager::with_defaults();
            mgr.take_snapshot(&live);
            live.process(bytes);
            mgr.record_input(bytes);

            let frame = mgr.reconstruct_at(0, bytes.len()).unwrap();
            assert_eq!(state(&frame), state(&live), "{name}");
            let session = crate::terminal::replay::ReplaySession::new(&mgr).unwrap();
            assert_eq!(
                state(session.current_frame()),
                state(&live),
                "{name}: session"
            );
        }
    }

    /// r3-core-04: each entry is rebuilt with the colours the terminal had
    /// when the entry was taken.
    #[test]
    fn a_frame_has_the_colours_of_its_entry() {
        let colours = |t: &Terminal| {
            let cell = t.resolve_cell_colors(&t.grid().row(0).unwrap()[0]);
            (cell.fg, cell.bg, t.program_color_sequences())
        };
        let mut live = Terminal::new(20, 5);
        let mut mgr = SnapshotManager::with_defaults();
        let mut expected = Vec::new();
        let steps: [&[u8]; 3] = [
            b"\x1b]4;1;#010203\x07\x1b]4;200;#040506\x07\x1b[31mR",
            // Recorded bytes change them again, over a pushed copy.
            b"\x1b[#P\x1b]4;1;#111213\x07\x1b]11;#f0f1f2\x07",
            b"\x1b[#Q",
        ];
        live.process(b"\x1b]10;#101112\x07");
        for bytes in steps {
            mgr.take_snapshot(&live);
            live.process(bytes);
            mgr.record_input(bytes);
            expected.push(colours(&live));
        }
        // A colour the host changes between two snapshots.
        live.set_ansi_palette_color(1, crate::color::Color::Rgb(9, 9, 9))
            .unwrap();
        mgr.take_snapshot(&live);
        expected.push(colours(&live));

        let check = |mgr: &SnapshotManager, expected: &[_]| {
            let mut session = crate::terminal::replay::ReplaySession::new(mgr).unwrap();
            for (index, want) in expected.iter().enumerate() {
                let len = mgr.get_entry(index).unwrap().input_bytes.len();
                let frame = mgr.reconstruct_at(index, len).unwrap();
                assert_eq!(&colours(&frame), want, "entry {index}");
                session.seek_to(index, len);
                assert_eq!(&colours(session.current_frame()), want, "session {index}");
            }
        };
        check(&mgr, &expected);
        mgr.set_max_memory(mgr.memory_usage() - 1);
        check(&mgr, &expected[expected.len() - mgr.entry_count()..]);
    }

    /// r3-core-09: a frame opens no temp file that the live terminal refused.
    #[test]
    fn a_frame_leaves_kitty_file_media_off() {
        use base64::Engine;
        let file = tempfile::Builder::new()
            .prefix("tty-graphics-protocol-")
            .tempfile()
            .unwrap();
        std::fs::write(file.path(), [0u8; 3]).unwrap();
        let path = base64::engine::general_purpose::STANDARD
            .encode(file.path().to_str().unwrap().as_bytes());
        let bytes = format!("\x1b_Ga=T,t=t,f=24,s=1,v=1;{path}\x1b\\");

        let mut live = Terminal::new(20, 5);
        live.set_allow_file_media(crate::graphics::kitty::FileMediaMode::Off);
        let mut mgr = SnapshotManager::with_defaults();
        mgr.take_snapshot(&live);
        live.process(bytes.as_bytes());
        mgr.record_input(bytes.as_bytes());

        let frame = mgr.reconstruct_at(0, bytes.len()).unwrap();
        assert!(file.path().exists(), "the replay deleted the temp file");
        assert!(frame.all_graphics().is_empty());
    }
}
