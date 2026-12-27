//! Terminal access and read-only queries: locks, text export,
//! screenshots, geometry, and scrollback.

use super::*;

/// The search `wait_for_text(scrollback=True)` repeats after each update: the
/// history and the screen in printed order with wrapped lines joined, as
/// `export_text()` gives them, except that the spaces in front of the cursor
/// are searched too. A search after the first reads only the screen
/// and the history added since, so its cost does not grow with the history.
#[doc(hidden)]
pub struct HistorySearch {
    needle: String,
    /// Width and lines scrolled at the last search.
    seen: Option<(usize, usize)>,
}

impl HistorySearch {
    pub fn new(needle: String) -> Self {
        Self { needle, seen: None }
    }

    /// Read all of the history at the next search. A cleared and refilled
    /// history cannot be told from one that only grew.
    pub fn restart(&mut self) {
        self.seen = None;
    }

    pub fn found_in(&mut self, terminal: &Terminal) -> bool {
        let history = terminal.grid();
        let screen = terminal.active_grid();
        let len = history.scrollback_len();
        let scrolled = history.total_lines_scrolled();
        let mut from = match self.seen {
            Some((cols, before)) if cols == history.cols() && scrolled >= before => {
                len - (scrolled - before).min(len)
            }
            _ => 0,
        };
        self.seen = Some((history.cols(), scrolled));
        // Back to where a match ending in the new rows could begin.
        let mut lines = self.needle.matches('\n').count() + 1;
        while from > 0 {
            if !history.is_scrollback_wrapped(from - 1) {
                if lines == 0 {
                    break;
                }
                lines -= 1;
            }
            from -= 1;
        }

        let mut text = String::new();
        for index in from..len {
            let Some(cells) = history.scrollback_line_without_pad(index) else {
                continue;
            };
            text.push_str(&crate::text_utils::cells_to_plain_text(cells));
            if !history.is_scrollback_wrapped(index) {
                end_line(&mut text, 0);
            }
        }
        // The alternate screen does not continue the history's last line.
        if !std::ptr::eq(history, screen) && !text.is_empty() && !text.ends_with('\n') {
            end_line(&mut text, 0);
        }
        self.screen_holds(&mut text, terminal, false)
            || self.screen_holds(&mut text, terminal, true)
    }

    /// Whether the needle is on the active screen with the spaces in front of
    /// the cursor kept, as a prompt such as `login: ` prints them. Every other
    /// line is trimmed.
    pub fn on_screen(&self, terminal: &Terminal) -> bool {
        self.screen_holds(&mut String::new(), terminal, true)
    }

    /// Whether `text` followed by the active screen holds the needle. Leaves
    /// `text` as it was.
    fn screen_holds(&self, text: &mut String, terminal: &Terminal, keep_cursor: bool) -> bool {
        let history_len = text.len();
        let screen = terminal.active_grid();
        let cursor = terminal.cursor();
        // Bytes of `text` that no trim removes.
        let mut keep = 0;
        for row in 0..screen.rows() {
            let Some(cells) = screen.row_without_pad(row) else {
                continue;
            };
            let start = text.len();
            text.push_str(&crate::text_utils::cells_to_plain_text(cells));
            if keep_cursor && row == cursor.row {
                // With a wrap pending the cursor's own cell is written too.
                let column = cursor.col + usize::from(terminal.pending_wrap);
                let before = &cells[..column.min(cells.len())];
                keep = start + crate::text_utils::cells_to_plain_text(before).len();
            }
            if row + 1 < screen.rows() && !screen.is_line_wrapped(row) {
                end_line(text, keep);
            }
        }
        trim_line(text, keep.max(history_len));
        let found = text.contains(&self.needle);
        text.truncate(history_len);
        found
    }
}

fn is_pad(c: char) -> bool {
    c.is_whitespace() && c != '\n'
}

/// Trim the line's trailing whitespace, never below `keep` bytes.
fn trim_line(text: &mut String, keep: usize) {
    text.truncate(text.trim_end_matches(is_pad).len().max(keep));
}

/// [`trim_line`], then end the line.
fn end_line(text: &mut String, keep: usize) {
    trim_line(text, keep);
    text.push('\n');
}

impl PtySession {
    /// Get an owned, shared handle to the underlying terminal.
    ///
    /// This returns an `Arc` clone, so the handle can outlive the current
    /// borrow of `self`. Use it for long-lived subscribers: a background task,
    /// an observer, or a struct field that keeps the terminal reachable after
    /// this call returns. For a single quick read or write, prefer
    /// [`with_terminal`](Self::with_terminal) /
    /// [`with_terminal_mut`](Self::with_terminal_mut), or
    /// [`terminal_ref`](Self::terminal_ref) when a borrowed handle is enough.
    ///
    /// Holding the `Arc` is cheap. Holding a guard taken from it is not:
    ///
    /// - The background PTY reader thread takes the **write** lock while it
    ///   runs [`Terminal::process`] on PTY output. A read guard held for a long
    ///   time stalls output processing, and a write guard held for a long time
    ///   also blocks every reader.
    /// - Never hold the lock (read or write) while calling into Python. A
    ///   Python callback that re-enters the terminal, or another thread that
    ///   holds the GIL while waiting for this lock, deadlocks.
    ///
    /// Take a guard, copy out what you need, and drop it before doing anything
    /// slow or calling back into Python.
    pub fn terminal(&self) -> Arc<RwLock<Terminal>> {
        Arc::clone(&self.terminal)
    }

    /// Run `f` with shared read access to the terminal and return its result.
    ///
    /// The read lock is held only for the duration of `f`, so the guard cannot
    /// escape the closure. Prefer this over [`terminal`](Self::terminal) or
    /// [`terminal_ref`](Self::terminal_ref) in new code that needs a
    /// short-lived read. Keep `f` short: it blocks the PTY reader thread's
    /// write lock while it runs, and it must not call into Python.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use par_term_emu_core::pty_session::PtySession;
    ///
    /// let session = PtySession::new(80, 24, 1000);
    /// let (cols, rows) = session.with_terminal(|term| term.size());
    /// assert_eq!((cols, rows), (80, 24));
    /// ```
    pub fn with_terminal<R>(&self, f: impl FnOnce(&Terminal) -> R) -> R {
        let guard = self.terminal.read();
        f(&guard)
    }

    /// Run `f` with exclusive write access to the terminal and return its result.
    ///
    /// The write lock is held only for the duration of `f`, so the guard cannot
    /// escape the closure. While `f` runs, the PTY reader thread and every
    /// reader are blocked, so keep it short and never call into Python from it.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use par_term_emu_core::pty_session::PtySession;
    ///
    /// let session = PtySession::new(80, 24, 1000);
    /// session.with_terminal_mut(|term| term.process(b"hello"));
    /// ```
    pub fn with_terminal_mut<R>(&self, f: impl FnOnce(&mut Terminal) -> R) -> R {
        let mut guard = self.terminal.write();
        let result = f(&mut guard);
        // A caller may have moved the cursor or resized through the closure;
        // keep the wait-free mirror honest before the guard drops.
        self.geometry.publish(&guard);
        result
    }

    /// Exclusive terminal access as a guard that republishes the wait-free
    /// geometry mirror when dropped (QA-195), for callers that cannot use
    /// the [`with_terminal_mut`](Self::with_terminal_mut) closure form (the
    /// Python bindings' macro layer). Mutating through the raw
    /// [`terminal`](Self::terminal) lock instead leaves `size()` and
    /// `cursor_position()` stale until the next PTY output. The same rules
    /// apply as for any write guard: keep it short and never hold it
    /// across a call into Python.
    pub fn terminal_write(&self) -> TerminalWriteGuard<'_> {
        TerminalWriteGuard {
            guard: self.terminal.write(),
            geometry: &self.geometry,
        }
    }

    /// [`terminal_write`](Self::terminal_write) as a handle of its own, for a
    /// caller that keeps the session behind a lock and must not wait for that
    /// lock to change the terminal.
    #[doc(hidden)]
    pub fn terminal_writer(&self) -> TerminalWriter {
        TerminalWriter {
            terminal: Arc::clone(&self.terminal),
            geometry: Arc::clone(&self.geometry),
            applied: Arc::clone(&self.applied_output_callback),
        }
    }

    /// Get a borrowed reference to the underlying terminal `Arc`.
    ///
    /// Unlike [`terminal`](Self::terminal), this does not clone the `Arc`, so a
    /// locked guard derived from it borrows `self` directly (no temporary `Arc`
    /// to outlive). Used by the shared Python-binding accessors (ARC-003/QA-001).
    pub fn terminal_ref(&self) -> &Arc<RwLock<Terminal>> {
        &self.terminal
    }

    /// Get the terminal content as a string
    pub fn content(&self) -> String {
        let term = self.terminal.read();
        term.content()
    }

    /// Export entire buffer (scrollback + current screen) as plain text
    ///
    /// This exports all buffer contents with:
    /// - No styling, colors, or graphics (Sixel, etc.)
    /// - Trailing spaces trimmed from each line
    /// - Wrapped lines properly handled (no newline between wrapped segments)
    /// - Empty lines preserved
    ///
    /// The read lock is held only to copy the grids (ARC-004); the text is
    /// built after it drops, so a long export does not stall PTY ingestion.
    pub fn export_text(&self) -> String {
        let snapshot = self.terminal.read().text_export_snapshot();
        snapshot.export_text()
    }

    /// Export entire buffer (scrollback + current screen) with ANSI styling
    ///
    /// This exports all buffer contents with:
    /// - Full ANSI escape sequences for colors and text attributes
    /// - Trailing spaces trimmed from each line
    /// - Wrapped lines properly handled (no newline between wrapped segments)
    /// - Efficient escape sequence generation (only emits changes)
    ///
    /// Built from a copy taken under the read lock, like
    /// [`export_text`](Self::export_text) (ARC-004).
    pub fn export_styled(&self) -> String {
        let snapshot = self.terminal.read().text_export_snapshot();
        snapshot.export_styled()
    }

    /// Take a screenshot of the current visible buffer
    ///
    /// Renders the terminal's visible screen buffer to an image using the provided configuration.
    ///
    /// # Arguments
    /// * `config` - Screenshot configuration (font, size, format, etc.)
    /// * `scrollback_offset` - Number of lines to scroll back from current position (default: 0)
    ///
    /// # Returns
    /// * `Ok(Vec<u8>)` - Image bytes in the configured format
    /// * `Err(ScreenshotError)` - If rendering or encoding fails
    #[cfg(feature = "screenshot")]
    pub fn screenshot(
        &self,
        config: crate::screenshot::ScreenshotConfig,
        scrollback_offset: usize,
    ) -> crate::screenshot::ScreenshotResult<Vec<u8>> {
        // The read lock is held only to copy the render state (ARC-004);
        // rendering and encoding run on the detached snapshot.
        let snapshot = self
            .terminal
            .read()
            .render_snapshot_for(&config, scrollback_offset);
        crate::screenshot::render_terminal_from_snapshot(&snapshot, config)
    }

    /// Take a screenshot and save to file
    ///
    /// Convenience method to render and save a screenshot directly to a file.
    ///
    /// # Arguments
    /// * `path` - Output file path
    /// * `config` - Screenshot configuration
    /// * `scrollback_offset` - Number of lines to scroll back from current position (default: 0)
    ///
    /// # Returns
    /// * `Ok(())` - Success
    /// * `Err(ScreenshotError)` - If rendering, encoding, or writing fails
    #[cfg(feature = "screenshot")]
    pub fn screenshot_to_file(
        &self,
        path: &std::path::Path,
        config: crate::screenshot::ScreenshotConfig,
        scrollback_offset: usize,
    ) -> crate::screenshot::ScreenshotResult<()> {
        // The read lock is held only to copy the render state (ARC-004).
        let snapshot = self
            .terminal
            .read()
            .render_snapshot_for(&config, scrollback_offset);
        crate::screenshot::save_terminal_from_snapshot(&snapshot, path, config)
    }

    /// Get the current cursor position `(col, row)`
    ///
    /// Wait-free (ENH-023): served from an atomic mirror the reader thread
    /// and resize paths refresh while holding the terminal write lock. The
    /// value is individually consistent but may briefly lag the terminal by
    /// one in-flight `process()` batch; for a size/cursor pair consistent
    /// with each other use [`snapshot_geometry`](Self::snapshot_geometry).
    pub fn cursor_position(&self) -> (usize, usize) {
        self.geometry.cursor()
    }

    /// Get the terminal size
    ///
    /// Wait-free (ENH-023): served from an atomic mirror refreshed on every
    /// resize and by the reader thread — `resize` is visible immediately,
    /// with no `process()` call needed. See
    /// [`cursor_position`](Self::cursor_position) for the consistency
    /// contract.
    pub fn size(&self) -> (usize, usize) {
        self.geometry.size()
    }

    /// Size and cursor position read under the terminal read lock, so the
    /// pair is mutually consistent — the escape hatch for callers that
    /// cannot tolerate [`size`](Self::size) and
    /// [`cursor_position`](Self::cursor_position) straddling a resize.
    ///
    /// Returns `((cols, rows), (cursor_col, cursor_row))`.
    pub fn snapshot_geometry(&self) -> ((usize, usize), (usize, usize)) {
        let term = self.terminal.read();
        let (cols, rows) = term.size();
        let cursor = term.cursor();
        ((cols, rows), (cursor.col, cursor.row))
    }

    /// Get a specific line from the active terminal buffer
    ///
    /// This returns a line from whichever screen buffer is currently active
    /// (primary or alternate).
    pub fn get_line(&self, row: usize) -> Option<String> {
        let term = self.terminal.read();
        term.active_grid()
            .row(row)
            .map(|line| line.iter().map(|cell| cell.c).collect())
    }

    /// Get scrollback content
    ///
    /// Built from a copy taken under the read lock, like
    /// [`export_text`](Self::export_text) (ARC-004).
    pub fn scrollback(&self) -> Vec<String> {
        let snapshot = self.terminal.read().text_export_snapshot();
        snapshot.scrollback()
    }

    /// Get the number of scrollback lines
    pub fn scrollback_len(&self) -> usize {
        let term = self.terminal.read();
        term.active_grid().scrollback_len()
    }

    /// Get the current bell event count
    ///
    /// This counter increments each time the terminal receives a bell character (BEL/\x07).
    /// Applications can poll this to detect bell events for visual bell implementations.
    ///
    /// # Returns
    /// The total number of bell events received since terminal creation
    pub fn bell_count(&self) -> u64 {
        self.terminal.read().bell_count()
    }
}
