//! Shared Terminal access + method macros (ARC-003 / QA-001).
//!
//! `PyTerminal` owns a `Terminal` directly; `PyPtyTerminal` holds one behind an
//! `Arc<RwLock<Terminal>>` (via `PtySession`; ARC-009 — Python read queries take
//! a shared read lock, mutators take a write lock). Historically every shared
//! method was hand-duplicated between the two — ~155 copies that drift on every PR.
//!
//! The crate-private `TerminalAccess` trait abstracts the "give me the terminal" step (returning a
//! `Deref<Target=Terminal>` guard for each type's native form), and the macros
//! below emit the shared `#[pymethods]` definitions ONCE, invoked per type.
//! Behavior is preserved (the macros use the clean `Terminal`-method form;
//! `parking_lot` locks never fail, so no lock-fallback path is needed).
//!
//! # Module map
//!
//! Layout of this file, top to bottom:
//!
//! - `TerminalAccess`: the trait both wrappers implement. Every macro below
//!   reaches the terminal only through `term_ref()` (read) or each class's
//!   inherent `term_mut()` (write), which is why one macro body serves both.
//!   A macro with setters takes `mut` for `PyTerminal`: `PyPtyTerminal` is
//!   frozen, so its methods all take `&self`.
//! - [`WordSelectionBounds`], [`ScrollbackCell`]: shared return-type aliases.
//! - The `impl_*` macros, in source order (table below).
//! - `PixelResize` plus the `pub(crate) use { ... }` block at the bottom,
//!   which re-exports every macro so callers write
//!   `crate::python_bindings::common::impl_terminal_X!(Ty)` (ARC-117; the
//!   macros are not `#[macro_export]`).
//!
//! Each `impl_terminal_*` macro expands to its own `#[pymethods] impl $ty`
//! block (pyo3 rejects macro items inside an existing block), so invoke them
//! at module level next to the pyclass. `PyTerminal`
//! (`python_bindings/terminal/mod.rs`) and `PyPtyTerminal`
//! (`python_bindings/pty.rs`) invoke the same set; a method that appears in a
//! macro must not also be written by hand on either class (the hand-written
//! impl blocks keep a `// name: provided by impl_terminal_X!` marker where one
//! used to live).
//!
//! | Macro | Python surface it drives |
//! |---|---|
//! | `impl_repr` | `__repr__` from a closure body (enum and config pyclasses) |
//! | `impl_terminal_simple_getters` | trivial read-only getters: `cursor_color`, `cursor_visible`, `bracketed_paste`, clipboard permission flags |
//! | `impl_terminal_query_getters` | read-only state: `title`, `size`, `cursor_position`, `scrollback`, `keyboard_flags`, `insert_mode`, `default_fg`/`default_bg`, `mouse_mode` |
//! | `impl_terminal_color_setters` | rendering-hint colors: `set_link_color`, `set_bold_color`, `set_cursor_guide_color`, `set_badge_color`, `set_match_color` |
//! | `impl_terminal_state_setters` | core config setters: `set_clipboard`, clipboard read/write gates, `set_default_fg`/`set_default_bg`, width and normalization config |
//! | `impl_terminal_static_helpers` | pure `ansi_utils` wrappers that never touch the terminal: `strip_ansi`, `measure_text_width`, `parse_color` |
//! | `impl_terminal_sixel_graphics` | Sixel limits and graphics queries: `graphics`, `graphics_at_row`, `graphics_count`, `clear_graphics`, `get_sixel_limits` |
//! | `impl_terminal_kitty_file_media` | the Kitty file-media gate: `set_allow_file_media`, `get_allow_file_media` (SEC-114) |
//! | `impl_terminal_badge_session` | badge format and session variables: `badge_format`, `set_badge_format`, `evaluate_badge`, `get_badge_session_variable` |
//! | `impl_terminal_progress_notifications` | OSC 9;4 progress, OSC 9/777 notifications, and the device-reply drain: `drain_responses`, `take_notifications` |
//! | `impl_terminal_recording` | session recording: `start_recording`, `stop_recording`, `record_output`, `record_input`, `record_resize` (`&mut self` receivers) |
//! | `impl_terminal_cell_line_queries` | per-cell and per-line reads: `get_fg_color`, `get_bg_color`, `get_attributes`, `get_hyperlink`, `get_line_cells` |
//! | `impl_terminal_content_misc` | `content` / `__str__`, `clipboard`, `cursor_style`, shell-integration and focus/paste event sequences |
//! | `impl_terminal_search_select` | search and selection: `find_text`, `find_next`, `select_word`, `select_semantic_region`, `scrollback_line` |
//! | `impl_terminal_debug_snapshots` | `debug_snapshot_*` and `debug_log_snapshot` |
//! | `impl_terminal_file_transfer` | file-transfer API: `get_active_transfers`, `get_transfer`, `take_completed_transfer`, `cancel_file_transfer` |
//! | `impl_terminal_exports` | `export_text`, `export_styled`, `export_html`, `export_asciicast`, animation ticks, keyboard-flag stack, `get_line`, `get_char`, `create_snapshot` |
//! | `impl_terminal_screenshot_methods` | `screenshot`, `screenshot_to_file`, `screenshot_config`, `screenshot_to_file_config` (QA-004) |
//! | `impl_terminal_resize_pixels` | `resize_pixels`, taking the per-class docstring as a macro argument and delegating to `PixelResize` |
//!
//! Adding a shared method: put it in the macro whose row above matches, add
//! its Python docstring there, and regenerate the stubs (`make stubs`). Adding
//! a method that exists on only one class stays in that class's own
//! `*_api.rs` file or `pty.rs`.

use crate::terminal::Terminal;

/// Unified read access to the underlying [`Terminal`] for both Python
/// wrapper types. Writes go through each class's own inherent `term_mut`.
///
/// `term_ref` returns an opaque `Deref` so each impl can return its native
/// borrow form (`&Terminal` for `PyTerminal`, an `RwLock` read guard for
/// `PyPtyTerminal`) while callers see a uniform `Deref<Target = Terminal>`.
pub(crate) trait TerminalAccess {
    /// Shared (immutable) access to the terminal.
    fn term_ref(&self) -> impl std::ops::Deref<Target = Terminal>;

    /// Full-buffer plain-text export. A lock-shared wrapper overrides this to
    /// build the text from a copy taken under the lock (ARC-004).
    fn export_text_full(&self) -> String {
        self.term_ref().export_text()
    }
    /// Full-buffer styled export; see [`Self::export_text_full`].
    fn export_styled_full(&self) -> String {
        self.term_ref().export_styled()
    }
    /// Scrollback as text; see [`Self::export_text_full`].
    fn scrollback_full(&self) -> Vec<String> {
        self.term_ref().scrollback()
    }
}

/// Word-selection bounds: ((start_col, start_row), (end_col, end_row)).
///
/// `pub` (not `pub(crate)`): referenced via `$crate::...` from
/// `impl_terminal_exports!`'s expansion sites in other modules (QA-114).
pub type WordSelectionBounds = ((usize, usize), (usize, usize));

/// One scrollback cell: (grapheme, fg rgb, bg rgb, attributes).
pub type ScrollbackCell = (
    String,
    (u8, u8, u8),
    (u8, u8, u8),
    crate::python_bindings::types::PyAttributes,
);

/// `__reduce__` for a fieldless pyclass enum: pickle and copy look the member
/// up by name on the class. The derived `Debug` name is the attribute name.
macro_rules! impl_enum_reduce {
    ($ty:ty) => {
        #[pyo3::pymethods]
        impl $ty {
            fn __reduce__<'py>(
                &self,
                py: pyo3::Python<'py>,
            ) -> pyo3::PyResult<(
                pyo3::Bound<'py, pyo3::PyAny>,
                (pyo3::Bound<'py, pyo3::types::PyType>, String),
            )> {
                use pyo3::types::{PyAnyMethods, PyModule};
                use pyo3::PyTypeInfo;
                let getattr = PyModule::import(py, "builtins")?.getattr("getattr")?;
                Ok((getattr, (<$ty>::type_object(py), format!("{self:?}"))))
            }
        }
    };
}
pub(crate) use impl_enum_reduce;

/// Emit a pyclass `__repr__` dunder from a body closure (QA-008: the six
/// hand-written `fn __repr__(&self) -> String` impls differed only in the
/// body). Generates its own `#[pymethods]` block — pyo3 rejects macro
/// items inside an existing one — so invoke at module level, beside the
/// pyclass's own block. The closure form is macro-hygiene: the body is
/// written at the call site, so its receiver must be a closure parameter
/// (`|s| ...s.field...`), not `self`. Bodies returning `PyResult`
/// (PtyTerminal's live state read) stay hand-written.
macro_rules! impl_repr {
    ($ty:ty, |$slf:ident| $($body:tt)*) => {
        #[pymethods]
        impl $ty {
            fn __repr__(&self) -> String {
                (|$slf: &Self| $($body)*)(self)
            }
        }
    };
}

/// Emit a small set of simple read-only getters for `$ty`, using
/// `TerminalAccess::term_ref`. Validates the shared-method macro pattern
/// (ARC-003/QA-001); the same shape scales to the full duplicated set.
macro_rules! impl_terminal_simple_getters {
    ($ty:ty) => {
        #[pymethods]
        impl $ty {
            /// Get the cursor color (OSC 12)
            ///
            /// Returns:
            ///     tuple[int, int, int]: Cursor color as (r, g, b), 0-255 each
            fn cursor_color(&self) -> pyo3::PyResult<(u8, u8, u8)> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.cursor_color().to_rgb())
            }

            /// Whether the cursor is visible (DECTCE)
            ///
            /// Returns:
            ///     bool: True if the cursor is visible
            fn cursor_visible(&self) -> pyo3::PyResult<bool> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.cursor().visible)
            }

            /// Whether bracketed-paste mode is active
            ///
            /// Returns:
            ///     bool: True if pastes are wrapped in bracketed-paste markers
            fn bracketed_paste(&self) -> pyo3::PyResult<bool> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.bracketed_paste())
            }

            /// Whether OSC 52 clipboard reads are allowed
            ///
            /// Returns:
            ///     bool: True if applications may read the clipboard via OSC 52
            fn allow_clipboard_read(&self) -> pyo3::PyResult<bool> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.allow_clipboard_read())
            }

            /// Whether OSC 52 clipboard writes are allowed
            ///
            /// Returns:
            ///     bool: True if applications may set the clipboard via OSC 52 (default)
            ///
            /// Example:
            ///     >>> term.allow_clipboard_write()
            ///     True
            fn allow_clipboard_write(&self) -> pyo3::PyResult<bool> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.allow_clipboard_write())
            }

            /// Whether OSC 7 directory-tracking sequences are accepted
            ///
            /// Returns:
            ///     bool: True if OSC 7 updates the tracked working directory
            fn accept_osc7(&self) -> pyo3::PyResult<bool> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.accept_osc7())
            }
        }
    };
}

/// Emit a batch of read-only query/state getters for `$ty`, using
/// `TerminalAccess::term_ref`. (ARC-003/QA-001 scaling batch 1.)
macro_rules! impl_terminal_query_getters {
    ($ty:ty) => {
        #[pymethods]
        impl $ty {
            // size and cursor_position are NOT in the shared batch: the
            // plain terminal serves them from the read lock, while the PTY
            // wrapper serves them from PtySession's wait-free geometry
            // mirror (ENH-023) — each impl block defines its own pair.

            /// Get the terminal title
            ///
            /// Returns:
            ///     Current terminal title string
            fn title(&self) -> pyo3::PyResult<String> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.title().to_string())
            }

            /// Get current Kitty Keyboard Protocol flags
            ///
            /// Returns:
            ///     Current keyboard protocol flags (u16)
            ///     Flags: 1=disambiguate, 2=report events, 4=alternate keys, 8=report all, 16=associated text
            fn keyboard_flags(&self) -> pyo3::PyResult<u16> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.keyboard_flags())
            }

            /// Get insert mode (IRM - Mode 4) state
            ///
            /// Returns:
            ///     True if insert mode is enabled (characters are inserted), False if replace mode (default)
            fn insert_mode(&self) -> pyo3::PyResult<bool> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.insert_mode())
            }

            /// Get line feed/new line mode (LNM - Mode 20) state
            ///
            /// Returns:
            ///     True if LNM is enabled (LF does CR+LF), False if LF only (default)
            fn line_feed_new_line_mode(&self) -> pyo3::PyResult<bool> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.line_feed_new_line_mode())
            }

            /// Get default foreground color (OSC 10)
            ///
            /// Returns RGB tuple (r, g, b) where each component is 0-255.
            ///
            /// Returns:
            ///     Tuple of (r, g, b) integers
            fn default_fg(&self) -> pyo3::PyResult<(u8, u8, u8)> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.resolve_color(&t.default_fg()))
            }

            /// Get default background color (OSC 11)
            ///
            /// Returns RGB tuple (r, g, b) where each component is 0-255.
            ///
            /// Returns:
            ///     Tuple of (r, g, b) integers
            fn default_bg(&self) -> pyo3::PyResult<(u8, u8, u8)> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.resolve_color(&t.default_bg()))
            }

            /// Get faint/dim text alpha multiplier
            ///
            /// This value is applied to SGR 2 (dim/faint) text during rendering.
            /// A value of 0.5 means 50% opacity (the default).
            ///
            /// Returns:
            ///     Alpha multiplier between 0.0 and 1.0
            fn faint_text_alpha(&self) -> pyo3::PyResult<f32> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.faint_text_alpha())
            }

            /// Get scrollback content as a list of strings
            ///
            /// Returns:
            ///     List of scrollback lines
            fn scrollback(&self) -> pyo3::PyResult<Vec<String>> {
                Ok($crate::python_bindings::common::TerminalAccess::scrollback_full(self))
            }

            /// Check if alternate screen is active
            ///
            /// Returns:
            ///     True if alternate screen is active
            fn is_alt_screen_active(&self) -> pyo3::PyResult<bool> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.is_alt_screen_active())
            }

            /// Get mouse tracking mode
            ///
            /// Returns:
            ///     String representing the mouse mode: "off", "normal", "button", "any"
            fn mouse_mode(&self) -> pyo3::PyResult<String> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                let mode = match t.mouse_mode() {
                    $crate::mouse::MouseMode::Off => "off",
                    $crate::mouse::MouseMode::X10 => "x10",
                    $crate::mouse::MouseMode::Normal => "normal",
                    $crate::mouse::MouseMode::ButtonEvent => "button",
                    $crate::mouse::MouseMode::AnyEvent => "any",
                };
                Ok(mode.to_string())
            }

            /// Check if focus tracking is enabled
            ///
            /// Returns:
            ///     True if focus tracking is enabled
            fn focus_tracking(&self) -> pyo3::PyResult<bool> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.focus_tracking())
            }

            /// Check if synchronized updates mode is enabled (DEC 2026)
            ///
            /// Returns:
            ///     True if synchronized updates mode is enabled
            fn synchronized_updates(&self) -> pyo3::PyResult<bool> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.synchronized_updates())
            }

            /// Get the Unicode width configuration
            ///
            /// Returns:
            ///     WidthConfig: The current width configuration
            fn width_config(
                &self,
            ) -> pyo3::PyResult<$crate::python_bindings::enums::PyWidthConfig> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok((*t.width_config()).into())
            }

            /// Get the configured answerback string (ENQ response)
            ///
            /// Returns:
            ///     The current answerback string or None if disabled (default)
            fn answerback_string(&self) -> pyo3::PyResult<Option<String>> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.answerback_string().map(std::string::ToString::to_string))
            }

            /// Get the current working directory reported via OSC 7,
            /// or None if no directory has been reported yet.
            ///
            /// Returns:
            ///     Optional string with current directory path
            fn current_directory(&self) -> pyo3::PyResult<Option<String>> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.current_directory().map(|s| s.to_string()))
            }

            /// Get the display width of a single character
            ///
            /// Args:
            ///     c: A single character to measure
            ///
            /// Returns:
            ///     int: The display width in cells (0, 1, or 2)
            fn char_width(&self, c: &str) -> pyo3::PyResult<usize> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                if let Some(ch) = c.chars().next() {
                    Ok(t.char_width(ch))
                } else {
                    Ok(0)
                }
            }

            /// Count non-whitespace lines in visible screen
            ///
            /// Returns:
            ///     Number of lines containing non-whitespace characters
            fn count_non_whitespace_lines(&self) -> pyo3::PyResult<usize> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.count_non_whitespace_lines())
            }

            /// Get the host-supplied window position in pixels
            ///
            /// Returns:
            ///     Tuple of (x, y) in pixels; defaults to (0, 0) if never set
            ///     via `set_window_position()`
            fn window_position(&self) -> pyo3::PyResult<(i32, i32)> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.window_position())
            }

            /// Get the host-supplied window iconified/minimized state
            ///
            /// Returns:
            ///     True if the window is iconified/minimized; defaults to
            ///     False if never set via `set_window_iconified()`
            fn window_iconified(&self) -> pyo3::PyResult<bool> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.window_iconified())
            }
        }
    };
}

/// Emit the custom rendering-hint color setters for `$ty`, using
/// each class's `term_mut`. (ARC-003/QA-001 scaling batch 2.)
macro_rules! impl_terminal_color_setters {
    ($ty:ty $(, $m:tt)?) => {
        #[pymethods]
        impl $ty {
            /// Set link/hyperlink color
            ///
            /// Args:
            ///     r: Red component (0-255)
            ///     g: Green component (0-255)
            ///     b: Blue component (0-255)
            fn set_link_color(& $($m)? self, r: u8, g: u8, b: u8) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_link_color($crate::color::Color::Rgb(r, g, b));
                Ok(())
            }

            /// Set bold text color (when use_bold_color is enabled)
            ///
            /// Args:
            ///     r: Red component (0-255)
            ///     g: Green component (0-255)
            ///     b: Blue component (0-255)
            fn set_bold_color(& $($m)? self, r: u8, g: u8, b: u8) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_bold_color($crate::color::Color::Rgb(r, g, b));
                Ok(())
            }

            /// Set cursor guide color (vertical line following cursor)
            ///
            /// Args:
            ///     r: Red component (0-255)
            ///     g: Green component (0-255)
            ///     b: Blue component (0-255)
            fn set_cursor_guide_color(& $($m)? self, r: u8, g: u8, b: u8) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_cursor_guide_color($crate::color::Color::Rgb(r, g, b));
                Ok(())
            }

            /// Set badge color
            ///
            /// Args:
            ///     r: Red component (0-255)
            ///     g: Green component (0-255)
            ///     b: Blue component (0-255)
            fn set_badge_color(& $($m)? self, r: u8, g: u8, b: u8) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_badge_color($crate::color::Color::Rgb(r, g, b));
                Ok(())
            }

            /// Set match/search highlight color
            ///
            /// Args:
            ///     r: Red component (0-255)
            ///     g: Green component (0-255)
            ///     b: Blue component (0-255)
            fn set_match_color(& $($m)? self, r: u8, g: u8, b: u8) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_match_color($crate::color::Color::Rgb(r, g, b));
                Ok(())
            }

            /// Set selection background color
            ///
            /// Args:
            ///     r: Red component (0-255)
            ///     g: Green component (0-255)
            ///     b: Blue component (0-255)
            fn set_selection_bg_color(& $($m)? self, r: u8, g: u8, b: u8) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_selection_bg_color($crate::color::Color::Rgb(r, g, b));
                Ok(())
            }

            /// Set selection foreground/text color
            ///
            /// Args:
            ///     r: Red component (0-255)
            ///     g: Green component (0-255)
            ///     b: Blue component (0-255)
            fn set_selection_fg_color(& $($m)? self, r: u8, g: u8, b: u8) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_selection_fg_color($crate::color::Color::Rgb(r, g, b));
                Ok(())
            }

            /// Enable/disable custom bold color
            ///
            /// When enabled, bold text uses set_bold_color() instead of bright ANSI variant.
            ///
            /// Args:
            ///     use_bold: Whether to use custom bold color
            fn set_use_bold_color(& $($m)? self, use_bold: bool) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_use_bold_color(use_bold);
                Ok(())
            }

            /// Enable/disable custom underline color
            ///
            /// When enabled, underlined text uses a custom underline color.
            ///
            /// Args:
            ///     use_underline: Whether to use custom underline color
            fn set_use_underline_color(& $($m)? self, use_underline: bool) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_use_underline_color(use_underline);
                Ok(())
            }

            /// Set bold brightening mode
            ///
            /// When enabled, bold text with ANSI colors 0-7 is brightened to 8-15.
            /// This is a legacy terminal behavior that some applications rely on.
            ///
            /// Args:
            ///     enabled: True to enable bold brightening, False to disable
            fn set_bold_brightening(& $($m)? self, enabled: bool) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_bold_brightening(enabled);
                Ok(())
            }
        }
    };
}

/// Emit core state/config setters for `$ty`, using its `term_mut`.
/// (ARC-003/QA-001 scaling batch 3.)
macro_rules! impl_terminal_state_setters {
    ($ty:ty $(, $m:tt)?) => {
        #[pymethods]
        impl $ty {
            /// Set clipboard content programmatically
            ///
            /// This bypasses OSC 52 sequences and directly sets the clipboard.
            /// Useful for integration with system clipboard or testing.
            ///
            /// Args:
            ///     content: Content to set (None to clear)
            fn set_clipboard(& $($m)? self, content: Option<String>) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_clipboard(content);
                Ok(())
            }

            /// Set whether clipboard read operations are allowed
            ///
            /// When disabled (default), OSC 52 queries are silently ignored for security.
            /// When enabled, terminal applications can query clipboard contents.
            ///
            /// Args:
            ///     allow: True to allow clipboard read, False to block (default)
            fn set_allow_clipboard_read(& $($m)? self, allow: bool) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_allow_clipboard_read(allow);
                Ok(())
            }

            /// Set whether clipboard write operations are allowed
            ///
            /// When enabled (default), OSC 52 writes store their decoded payload as the
            /// terminal clipboard content. When disabled, OSC 52 writes are silently
            /// ignored, so untrusted terminal output cannot place text on the clipboard.
            /// Survives RIS (ESC c) like the other embedder security flags.
            ///
            /// Args:
            ///     allow: True to allow clipboard writes (default), False to block them
            ///
            /// Returns:
            ///     None
            ///
            /// Example:
            ///     >>> term.set_allow_clipboard_write(False)
            ///     >>> term.allow_clipboard_write()
            ///     False
            fn set_allow_clipboard_write(& $($m)? self, allow: bool) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_allow_clipboard_write(allow);
                Ok(())
            }

            /// Set default foreground color (OSC 10)
            ///
            /// Args:
            ///     r: Red component (0-255)
            ///     g: Green component (0-255)
            ///     b: Blue component (0-255)
            fn set_default_fg(& $($m)? self, r: u8, g: u8, b: u8) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_default_fg($crate::color::Color::Rgb(r, g, b));
                Ok(())
            }

            /// Set default background color (OSC 11)
            ///
            /// Args:
            ///     r: Red component (0-255)
            ///     g: Green component (0-255)
            ///     b: Blue component (0-255)
            fn set_default_bg(& $($m)? self, r: u8, g: u8, b: u8) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_default_bg($crate::color::Color::Rgb(r, g, b));
                Ok(())
            }

            /// Set cursor color (OSC 12)
            ///
            /// Args:
            ///     r: Red component (0-255)
            ///     g: Green component (0-255)
            ///     b: Blue component (0-255)
            fn set_cursor_color(& $($m)? self, r: u8, g: u8, b: u8) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_cursor_color($crate::color::Color::Rgb(r, g, b));
                Ok(())
            }

            /// Set faint/dim text alpha multiplier
            ///
            /// This value is applied to SGR 2 (dim/faint) text during rendering.
            /// Values are clamped to the range 0.0-1.0. NaN keeps the current
            /// value.
            ///
            /// Args:
            ///     alpha: Alpha multiplier (0.0 = fully transparent, 1.0 = fully opaque)
            ///
            /// Example:
            ///     >>> term.set_faint_text_alpha(0.3)  # 30% opacity for dim text
            fn set_faint_text_alpha(& $($m)? self, alpha: f32) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_faint_text_alpha(alpha);
                Ok(())
            }

            /// Set cursor style (DECSCUSR)
            ///
            /// Has the effect of the CSI <n> SP q escape sequence.
            ///
            /// Args:
            ///     style: CursorStyle enum value (e.g., CursorStyle.BlinkingBlock)
            fn set_cursor_style(
                & $($m)? self,
                style: $crate::python_bindings::enums::PyCursorStyle,
            ) -> pyo3::PyResult<()> {
                // Set directly: bytes fed to the parser would land inside a
                // sequence the program has half written.
                self.term_mut().set_cursor_style(match style {
                        $crate::python_bindings::enums::PyCursorStyle::BlinkingBlock => crate::cursor::CursorStyle::BlinkingBlock,
                        $crate::python_bindings::enums::PyCursorStyle::SteadyBlock => crate::cursor::CursorStyle::SteadyBlock,
                        $crate::python_bindings::enums::PyCursorStyle::BlinkingUnderline => crate::cursor::CursorStyle::BlinkingUnderline,
                        $crate::python_bindings::enums::PyCursorStyle::SteadyUnderline => crate::cursor::CursorStyle::SteadyUnderline,
                        $crate::python_bindings::enums::PyCursorStyle::BlinkingBar => crate::cursor::CursorStyle::BlinkingBar,
                        $crate::python_bindings::enums::PyCursorStyle::SteadyBar => crate::cursor::CursorStyle::SteadyBar,
                });
                Ok(())
            }

            /// Manually flush the synchronized update buffer
            ///
            /// This is useful for flushing buffered updates without disabling synchronized mode.
            /// Note: The buffer is automatically flushed when synchronized mode is disabled via CSI ? 2026 l
            fn flush_synchronized_updates(slf: &pyo3::Bound<'_, Self>) -> pyo3::PyResult<()> {
                // Observers run after the borrow and the lock are released,
                // so they can call the terminal.
                let batch = <Self as $crate::python_bindings::common::DeferredFlush>::flush_deferred(slf)?;
                $crate::python_bindings::observer::deliver(batch)
            }

            /// Set the answerback string sent in response to ENQ (0x05)
            ///
            /// The answerback payload is sent whenever the terminal receives the ENQ
            /// control character. Default is None (disabled) for security. Use with
            /// caution in untrusted sessions.
            ///
            /// Args:
            ///     answerback: Custom string to return, or None to disable
            fn set_answerback_string(& $($m)? self, answerback: Option<String>) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_answerback_string(answerback);
                Ok(())
            }

            /// Set the Unicode width configuration
            ///
            /// This controls how character widths are calculated, particularly for:
            /// - East Asian Ambiguous characters (Greek, Cyrillic, symbols)
            /// - Unicode version-specific width tables
            ///
            /// Args:
            ///     config: WidthConfig with unicode_version and ambiguous_width settings
            fn set_width_config(
                & $($m)? self,
                config: $crate::python_bindings::enums::PyWidthConfig,
            ) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_width_config(config.into());
                Ok(())
            }

            /// Set the treatment of East Asian Ambiguous width characters
            ///
            /// This is a convenience method to just change the ambiguous width setting
            /// without modifying the Unicode version.
            ///
            /// Args:
            ///     width: AmbiguousWidth.Narrow (1 cell) or AmbiguousWidth.Wide (2 cells)
            fn set_ambiguous_width(
                & $($m)? self,
                width: $crate::python_bindings::enums::PyAmbiguousWidth,
            ) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_ambiguous_width(width.into());
                Ok(())
            }

            /// Set the Unicode version for width calculation tables
            ///
            /// This is a convenience method to just change the Unicode version setting
            /// without modifying the ambiguous width treatment.
            ///
            /// Args:
            ///     version: UnicodeVersion enum value (e.g., UnicodeVersion.Auto)
            fn set_unicode_version(
                & $($m)? self,
                version: $crate::python_bindings::enums::PyUnicodeVersion,
            ) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_unicode_version(version.into());
                Ok(())
            }

            /// Set whether OSC 7 directory tracking sequences are accepted
            ///
            /// When disabled (default), OSC 7 sequences are silently ignored —
            /// the reported cwd is remote-emitted program output (audit finding
            /// SEC-005), so directory tracking is opt-in.
            /// When enabled, the shell's cwd reports update the tracked directory.
            ///
            /// Args:
            ///     accept: True to accept OSC 7, False to ignore (default)
            fn set_accept_osc7(& $($m)? self, accept: bool) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_accept_osc7(accept);
                Ok(())
            }

            /// Set the host-supplied window position for XTWINOPS reports (`CSI 13 t`)
            ///
            /// The terminal core is headless and has no window of its own; GUI
            /// hosts should call this whenever the real OS window moves so that
            /// `CSI 13 t` queries report the terminal's actual on-screen position
            /// instead of the origin default.
            ///
            /// Args:
            ///     x: Window X position in pixels (may be negative on multi-monitor setups)
            ///     y: Window Y position in pixels (may be negative on multi-monitor setups)
            ///
            /// Example:
            ///     >>> term.set_window_position(100, 50)
            fn set_window_position(& $($m)? self, x: i32, y: i32) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_window_position(x, y);
                Ok(())
            }

            /// Set the host-supplied iconified/minimized state for XTWINOPS reports (`CSI 11 t`)
            ///
            /// GUI hosts should call this whenever the real OS window is
            /// minimized/restored so that `CSI 11 t` queries report the correct
            /// state instead of always reporting non-iconified.
            ///
            /// Args:
            ///     iconified: True if the window is iconified/minimized
            ///
            /// Example:
            ///     >>> term.set_window_iconified(True)
            fn set_window_iconified(& $($m)? self, iconified: bool) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_window_iconified(iconified);
                Ok(())
            }
        }
    };
}

/// Emit pure-function static utility helpers for `$ty`. These do not access
/// the terminal at all (they wrap `crate::ansi_utils`); they are duplicated
/// only for API symmetry. (ARC-003/QA-001 batch: static helpers.)
macro_rules! impl_terminal_static_helpers {
    ($ty:ty) => {
        #[pymethods]
        impl $ty {
            /// Strip ANSI escape sequences from text
            ///
            /// Args:
            ///     text: Text containing ANSI codes
            ///
            /// Returns:
            ///     Text with all ANSI sequences removed
            #[staticmethod]
            fn strip_ansi(text: &str) -> pyo3::PyResult<String> {
                Ok($crate::ansi_utils::strip_ansi(text))
            }

            /// Measure text width without ANSI codes
            ///
            /// Accounts for wide characters (CJK, emoji) and strips ANSI sequences.
            ///
            /// Args:
            ///     text: Text to measure
            ///
            /// Returns:
            ///     Display width in columns
            #[staticmethod]
            fn measure_text_width(text: &str) -> pyo3::PyResult<usize> {
                Ok($crate::ansi_utils::measure_text_width(text))
            }

            /// Parse color from string (hex, rgb, or name)
            ///
            /// Supported formats:
            /// - Hex: "#RRGGBB" or "#RGB"
            /// - RGB: "rgb(r, g, b)"
            /// - Names: "red", "blue", "green", etc.
            ///
            /// Args:
            ///     color_string: Color specification
            ///
            /// Returns:
            ///     RGB tuple (r, g, b) or None if invalid
            #[staticmethod]
            fn parse_color(color_string: &str) -> pyo3::PyResult<Option<(u8, u8, u8)>> {
                if let Some(color) = $crate::ansi_utils::parse_color(color_string) {
                    Ok(Some(color.to_rgb()))
                } else {
                    Ok(None)
                }
            }
        }
    };
}

/// Emit the Sixel resource-limit / graphics-query methods for `$ty`.
/// (ARC-003/QA-001 batch: sixel + graphics.)
macro_rules! impl_terminal_sixel_graphics {
    ($ty:ty $(, $m:tt)?) => {
        #[pymethods]
        impl $ty {
            /// Get graphics that overlap the specified row
            ///
            /// Args:
            ///     row: Row index (0-based)
            ///
            /// Returns:
            ///     List of graphics that overlap the given row
            fn graphics_at_row(
                &self,
                row: usize,
            ) -> pyo3::PyResult<Vec<$crate::python_bindings::types::PyGraphic>> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                let graphics = t.graphics_at_row(row);
                Ok(graphics
                    .iter()
                    .map(|g| $crate::python_bindings::types::PyGraphic::from(*g))
                    .collect())
            }

            /// Get total number of graphics
            ///
            /// Returns:
            ///     Total count of Sixel graphics
            fn graphics_count(&self) -> pyo3::PyResult<usize> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.graphics_count())
            }

            /// Get all graphics
            ///
            /// Returns:
            ///     List of all Sixel graphics
            fn graphics(&self) -> pyo3::PyResult<Vec<$crate::python_bindings::types::PyGraphic>> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                let graphics = t.all_graphics();
                Ok(graphics
                    .iter()
                    .map($crate::python_bindings::types::PyGraphic::from)
                    .collect())
            }

            /// Clear all graphics
            fn clear_graphics(& $($m)? self) -> pyo3::PyResult<()> {
                // A statement of its own: the terminal is unlocked after it.
                self.term_mut().clear_graphics();
                self.content_changed();
                Ok(())
            }

            /// Get Sixel resource limits (max width, height, repeat)
            ///
            /// Returns:
            ///     Tuple of (max_width_px, max_height_px, max_repeat)
            fn get_sixel_limits(&self) -> pyo3::PyResult<(usize, usize, usize)> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                let limits = t.sixel_limits();
                Ok((limits.max_width, limits.max_height, limits.max_repeat))
            }

            /// Set Sixel resource limits (max width, height, repeat)
            ///
            /// Args:
            ///     max_width: Maximum Sixel bitmap width in pixels
            ///     max_height: Maximum Sixel bitmap height in pixels
            ///     max_repeat: Maximum repeat count for !Pn sequences
            ///
            /// Limits are clamped to safe hard maxima at the Rust layer.
            fn set_sixel_limits(
                & $($m)? self,
                max_width: usize,
                max_height: usize,
                max_repeat: usize,
            ) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_sixel_limits(max_width, max_height, max_repeat);
                Ok(())
            }

            /// Get maximum number of graphics retained per screen
            ///
            /// The limit holds for the primary and the alternate screen each,
            /// and counts the graphics of every protocol, not only Sixel.
            ///
            /// Returns:
            ///     Maximum number of in-memory graphics per screen
            fn get_sixel_graphics_limit(&self) -> pyo3::PyResult<usize> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.max_sixel_graphics())
            }

            /// Set maximum number of graphics retained per screen
            ///
            /// Args:
            ///     max_graphics: Maximum number of in-memory graphics per screen
            ///
            /// The limit holds for the primary and the alternate screen each,
            /// and counts the graphics of every protocol, not only Sixel.
            /// Lowering it drops the oldest graphics of a screen that holds more.
            /// The value is clamped to a safe range.
            fn set_sixel_graphics_limit(& $($m)? self, max_graphics: usize) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_max_sixel_graphics(max_graphics);
                Ok(())
            }

            /// Get count of graphics dropped due to limits
            ///
            /// Returns:
            ///     Number of graphics that have been dropped because of size or count
            ///     limits. Sixel and Kitty graphics share one store and this counter,
            ///     so it includes Kitty graphics evicted by the memory budget.
            fn get_dropped_sixel_graphics(&self) -> pyo3::PyResult<usize> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.dropped_sixel_graphics())
            }

            /// Get Sixel statistics as a dictionary
            ///
            /// Returns:
            ///     {
            ///       "max_width_px": int,
            ///       "max_height_px": int,
            ///       "max_repeat": int,
            ///       "max_graphics": int,
            ///       "current_graphics": int,
            ///       "dropped_graphics": int,
            ///     }
            fn get_sixel_stats(&self) -> pyo3::PyResult<std::collections::HashMap<String, usize>> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                let (limits, max_graphics, current_graphics, dropped_graphics) = t.sixel_stats();
                let mut stats = std::collections::HashMap::new();
                stats.insert("max_width_px".to_string(), limits.max_width);
                stats.insert("max_height_px".to_string(), limits.max_height);
                stats.insert("max_repeat".to_string(), limits.max_repeat);
                stats.insert("max_graphics".to_string(), max_graphics);
                stats.insert("current_graphics".to_string(), current_graphics);
                stats.insert("dropped_graphics".to_string(), dropped_graphics);
                Ok(stats)
            }
        }
    };
}

/// Emit the Kitty file-media gate for `$ty`. (SEC-114: `PtyTerminal` — the
/// class that runs untrusted programs — had no way to change the mode; the
/// definitions moved here from `PyTerminal`'s image_api so both classes emit
/// them from one definition.)
macro_rules! impl_terminal_kitty_file_media {
    ($ty:ty $(, $m:tt)?) => {
        #[pymethods]
        impl $ty {
            /// Control whether Kitty graphics may load image payloads from
            /// filesystem paths (the `t=f` file and `t=t` temp-file media).
            ///
            /// Terminal output is untrusted input: before this gate a single
            /// `t=t` escape naming a path could delete that file. The default
            /// ``"temp_only"`` allows only the spec's gated form — a
            /// ``*tty-graphics-protocol*`` file inside an allowed temp root,
            /// deleted only after it decodes as an image. ``"all"`` re-enables
            /// unrestricted ``t=f`` reads; ``"off"`` refuses both media.
            ///
            /// Args:
            ///     mode: One of ``"off"``, ``"temp_only"`` (default), ``"all"``
            ///
            /// Raises:
            ///     ValueError: If mode is not one of the accepted names
            ///
            /// Example:
            ///     >>> terminal.set_allow_file_media("all")
            ///     >>> terminal.set_allow_file_media("off")
            fn set_allow_file_media(& $($m)? self, mode: &str) -> pyo3::PyResult<()> {
                let parsed = $crate::graphics::kitty::FileMediaMode::from_name(mode).ok_or_else(
                    || {
                        pyo3::exceptions::PyValueError::new_err(format!(
                            "Invalid file media mode {:?}: expected \"off\", \"temp_only\", or \"all\"",
                            mode
                        ))
                    },
                )?;
                let mut t = self.term_mut();
                t.set_allow_file_media(parsed);
                Ok(())
            }

            /// Get the current Kitty file-media mode.
            ///
            /// Returns:
            ///     str: ``"off"``, ``"temp_only"``, or ``"all"`` — see
            ///     :meth:`set_allow_file_media`
            ///
            /// Example:
            ///     >>> terminal.get_allow_file_media()
            ///     'temp_only'
            fn get_allow_file_media(&self) -> pyo3::PyResult<String> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.allow_file_media().as_str().to_string())
            }
        }
    };
}

/// Emit badge / session-variable methods for `$ty`. (ARC-003/QA-001 batch:
/// badge API.) `set_badge_color` already lives in `impl_terminal_color_setters!`.
macro_rules! impl_terminal_badge_session {
    ($ty:ty $(, $m:tt)?) => {
        #[pymethods]
        impl $ty {
            /// Get the current badge format template
            ///
            /// Returns the badge format string if one has been set via OSC 1337 SetBadgeFormat.
            /// The format may contain `\(variable)` placeholders for session variables.
            ///
            /// Returns:
            ///     Optional string containing the badge format template, or None if not set
            fn badge_format(&self) -> pyo3::PyResult<Option<String>> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.badge_format().map(|s| s.to_string()))
            }

            /// Set the badge format template
            ///
            /// This method is typically called when processing OSC 1337 SetBadgeFormat sequences.
            /// The format string should contain `\(variable)` placeholders.
            ///
            /// Args:
            ///     format: The badge format template string, or None to clear
            fn set_badge_format(& $($m)? self, format: Option<String>) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_badge_format(format);
                Ok(())
            }

            /// Clear the badge format
            ///
            /// Removes any previously set badge format template.
            fn clear_badge_format(& $($m)? self) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.clear_badge_format();
                Ok(())
            }

            /// Evaluate the current badge format with session variables
            ///
            /// Returns the evaluated badge string with all variables substituted,
            /// or None if no badge format is set.
            ///
            /// Returns:
            ///     Evaluated badge string with variables replaced, or None
            fn evaluate_badge(&self) -> pyo3::PyResult<Option<String>> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.evaluate_badge())
            }

            /// Get a session variable value by name
            ///
            /// Session variables are used for badge format evaluation.
            /// Supports both `session.variable` and just `variable` syntax.
            ///
            /// Args:
            ///     name: Variable name (e.g., "username", "hostname", "session.path")
            ///
            /// Returns:
            ///     Variable value as string, or None if not set
            fn get_badge_session_variable(&self, name: &str) -> pyo3::PyResult<Option<String>> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.session_variables().get(name))
            }

            /// Set a session variable for badge format evaluation
            ///
            /// Sets a custom session variable that can be referenced in badge formats.
            ///
            /// Args:
            ///     name: Variable name
            ///     value: Variable value
            fn set_badge_session_variable(
                & $($m)? self,
                name: &str,
                value: &str,
            ) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.session_variables_mut().set_custom(name, value);
                Ok(())
            }

            /// Get all session variables as a dictionary
            ///
            /// Returns all session variables that can be used in badge evaluation,
            /// including built-in variables like columns, rows, bell_count, etc.
            ///
            /// Returns:
            ///     Dictionary mapping variable names to their string values
            fn get_badge_session_variables(
                &self,
            ) -> pyo3::PyResult<std::collections::HashMap<String, String>> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                let vars = t.session_variables();
                let mut result = std::collections::HashMap::new();

                // Add built-in variables
                if let Some(hostname) = &vars.hostname {
                    result.insert("hostname".to_string(), hostname.clone());
                }
                if let Some(username) = &vars.username {
                    result.insert("username".to_string(), username.clone());
                }
                if let Some(path) = &vars.path {
                    result.insert("path".to_string(), path.clone());
                }
                if let Some(job) = &vars.job {
                    result.insert("job".to_string(), job.clone());
                }
                if let Some(last_command) = &vars.last_command {
                    result.insert("last_command".to_string(), last_command.clone());
                }
                if let Some(profile_name) = &vars.profile_name {
                    result.insert("profile_name".to_string(), profile_name.clone());
                }
                if let Some(tty) = &vars.tty {
                    result.insert("tty".to_string(), tty.clone());
                }
                if let Some(selection) = &vars.selection {
                    result.insert("selection".to_string(), selection.clone());
                }
                if let Some(tmux_pane_title) = &vars.tmux_pane_title {
                    result.insert("tmux_pane_title".to_string(), tmux_pane_title.clone());
                }
                if let Some(session_name) = &vars.session_name {
                    result.insert("session_name".to_string(), session_name.clone());
                }
                if let Some(title) = &vars.title {
                    result.insert("title".to_string(), title.clone());
                }

                // Always include dimension and bell count
                result.insert("columns".to_string(), vars.columns.to_string());
                result.insert("rows".to_string(), vars.rows.to_string());
                result.insert("bell_count".to_string(), vars.bell_count.to_string());

                // Add custom variables
                for (k, v) in &vars.custom {
                    result.insert(k.clone(), v.clone());
                }

                Ok(result)
            }
        }
    };
}

/// Emit progress-bar (OSC 9;4) and notification (OSC 9 / OSC 777) methods
/// plus device-query response drainers for `$ty`. (ARC-003/QA-001 batch.)
macro_rules! impl_terminal_progress_notifications {
    ($ty:ty $(, $m:tt)?) => {
        #[pymethods]
        impl $ty {
            /// Drain and return pending device query responses
            ///
            /// Device queries like DA (Device Attributes) and DSR (Device Status Report)
            /// generate responses that are buffered. This method retrieves and clears them.
            ///
            /// Returns:
            ///     Bytes containing all pending responses
            fn drain_responses(& $($m)? self) -> pyo3::PyResult<Vec<u8>> {
                Ok(self.take_responses())
            }

            /// Check if there are pending device query responses
            ///
            /// Returns:
            ///     True if there are responses waiting to be retrieved
            fn has_pending_responses(&self) -> pyo3::PyResult<bool> {
                Ok(self.responses_pending())
            }

            /// Check if there are pending notifications
            ///
            /// Returns:
            ///     True if there are notifications waiting to be retrieved
            fn has_notifications(&self) -> pyo3::PyResult<bool> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.has_notifications())
            }

            /// Get all pending notifications
            ///
            /// Returns a list of tuples: [(title, message), ...]
            /// For OSC 9 notifications, title will be empty string.
            /// Clears the notification queue after retrieval.
            ///
            /// Returns:
            ///     List of (title, message) tuples
            fn take_notifications(& $($m)? self) -> pyo3::PyResult<Vec<(String, String)>> {
                let mut t = self.term_mut();
                let notifications = t.take_notifications();
                Ok(notifications
                    .into_iter()
                    .map(|n| (n.title, n.message))
                    .collect())
            }

            /// Get all pending notifications (alias for take_notifications)
            ///
            /// Returns a list of tuples: [(title, message), ...]
            /// Clears the notification queue after retrieval.
            ///
            /// Returns:
            ///     List of (title, message) tuples
            fn drain_notifications(& $($m)? self) -> pyo3::PyResult<Vec<(String, String)>> {
                self.take_notifications()
            }

            /// Get all pending notifications with full Kitty OSC 99 metadata.
            ///
            /// Unlike `take_notifications` (which returns only (title, message)
            /// tuples), this returns `Notification` objects exposing the `id`,
            /// `urgency`, and `actions` fields carried by OSC 99 sequences.
            /// Clears the notification queue after retrieval.
            ///
            /// Returns:
            ///     List of Notification objects
            ///
            /// Example:
            ///     >>> for n in term.take_notifications_detailed():
            ///     ...     print(n.title, n.urgency, n.actions)
            fn take_notifications_detailed(
                & $($m)? self,
            ) -> pyo3::PyResult<Vec<$crate::python_bindings::types::PyNotification>> {
                let mut t = self.term_mut();
                let notifications = t.take_notifications();
                Ok(notifications
                    .iter()
                    .map($crate::python_bindings::types::PyNotification::from)
                    .collect())
            }

            /// Get the current progress bar state
            ///
            /// Returns the progress bar state set via OSC 9;4 sequences.
            /// The progress bar has a state (hidden, normal, indeterminate, warning, error)
            /// and a percentage (0-100) for states that support it.
            ///
            /// Returns:
            ///     ProgressBar object with state and progress fields
            fn progress_bar(
                &self,
            ) -> pyo3::PyResult<$crate::python_bindings::types::PyProgressBar> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.progress_bar().into())
            }

            /// Check if the progress bar is currently active (visible)
            ///
            /// Returns:
            ///     True if the progress bar is in any state other than Hidden
            fn has_progress(&self) -> pyo3::PyResult<bool> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.has_progress())
            }

            /// Get the current progress percentage (0-100)
            ///
            /// Returns the progress percentage. Only meaningful when the progress bar
            /// state is Normal, Warning, or Error.
            ///
            /// Returns:
            ///     Progress percentage (0-100)
            fn progress_value(&self) -> pyo3::PyResult<u8> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.progress_value())
            }

            /// Get the current progress bar state enum
            ///
            /// Returns:
            ///     ProgressState enum value (Hidden, Normal, Indeterminate, Warning, Error)
            fn progress_state(
                &self,
            ) -> pyo3::PyResult<$crate::python_bindings::enums::PyProgressState> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.progress_state().into())
            }

            /// Manually set the progress bar state
            ///
            /// This can be used to programmatically control the progress bar
            /// without receiving OSC 9;4 sequences.
            ///
            /// Args:
            ///     state: ProgressState enum value
            ///     progress: Progress percentage (0-100, clamped if out of range)
            fn set_progress(
                & $($m)? self,
                state: $crate::python_bindings::enums::PyProgressState,
                progress: u8,
            ) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_progress(state.into(), progress);
                Ok(())
            }

            /// Clear/hide the progress bar
            ///
            /// Equivalent to receiving OSC 9;4;0 (hidden state).
            fn clear_progress(& $($m)? self) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.clear_progress();
                Ok(())
            }
        }
    };
}

/// Emit session-recording methods for `$ty`. (ARC-003/QA-001 batch: recording.)
/// NOTE: the pty.rs copies were declared `&self` despite mutating recording
/// state (an artifact of the lock-from-shared-ref pattern); the canonical
/// `&mut self` form from `mod.rs`/`recording_api.rs` is used here, which is
/// the correct receiver since these mutate terminal state. Python-visible
/// behavior is unchanged (PyO3 does not enforce `&mut self` at the Python
/// level — the GIL already provides exclusive access).
macro_rules! impl_terminal_recording {
    ($ty:ty $(, $m:tt)?) => {
        #[pymethods]
        impl $ty {
            /// Start recording a terminal session
            ///
            /// Args:
            ///     title: Optional session title
            fn start_recording(& $($m)? self, title: Option<String>) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.start_recording(title);
                Ok(())
            }

            /// Stop recording and return the session
            ///
            /// Returns:
            ///     RecordingSession object if recording was active, None otherwise
            fn stop_recording(
                & $($m)? self,
            ) -> pyo3::PyResult<Option<$crate::python_bindings::types::PyRecordingSession>> {
                let mut t = self.term_mut();
                Ok(t.stop_recording()
                    .map($crate::python_bindings::types::PyRecordingSession::from))
            }

            /// Record output data
            ///
            /// Args:
            ///     data: Output data bytes
            fn record_output(& $($m)? self, data: &[u8]) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.record_output(data);
                Ok(())
            }

            /// Record input data
            ///
            /// Args:
            ///     data: Input data bytes
            fn record_input(& $($m)? self, data: &[u8]) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.record_input(data);
                Ok(())
            }

            /// Record terminal resize
            ///
            /// Args:
            ///     cols: Number of columns
            ///     rows: Number of rows
            fn record_resize(& $($m)? self, cols: usize, rows: usize) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.record_resize(cols, rows);
                Ok(())
            }

            /// Add a marker/bookmark to the recording
            ///
            /// Args:
            ///     label: Marker label
            fn record_marker(& $($m)? self, label: String) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.record_marker(label);
                Ok(())
            }

            /// Get current recording session
            ///
            /// Returns:
            ///     RecordingSession object if recording is active, None otherwise
            fn get_recording_session(
                &self,
            ) -> pyo3::PyResult<Option<$crate::python_bindings::types::PyRecordingSession>> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.get_recording_session()
                    .map($crate::python_bindings::types::PyRecordingSession::from))
            }

            /// Check if currently recording
            ///
            /// Returns:
            ///     True if recording is active
            fn is_recording(&self) -> pyo3::PyResult<bool> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.is_recording())
            }
        }
    };
}

/// Emit cell / color / line query methods for `$ty`. (ARC-003/QA-001 batch:
/// cell & line queries.) All read-only, using `TerminalAccess::term_ref`.
macro_rules! impl_terminal_cell_line_queries {
    ($ty:ty) => {
        #[pymethods]
        impl $ty {
            /// Get a cell's foreground color at the specified position
            ///
            /// Args:
            ///     col: Column index (0-based)
            ///     row: Row index (0-based)
            ///
            /// Returns:
            ///     Tuple of (r, g, b) values, or None if out of bounds
            fn get_fg_color(
                &self,
                col: $crate::python_bindings::conversions::Pos,
                row: $crate::python_bindings::conversions::Pos,
            ) -> pyo3::PyResult<Option<(u8, u8, u8)>> {
                let col = col.0;
                let row = row.0;
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                if let Some(cell) = t.active_grid().get(col, row) {
                    Ok(Some(t.resolve_cell_colors(cell).fg))
                } else {
                    Ok(None)
                }
            }

            /// Get a cell's background color at the specified position
            ///
            /// Args:
            ///     col: Column index (0-based)
            ///     row: Row index (0-based)
            ///
            /// Returns:
            ///     Tuple of (r, g, b) values, or None if out of bounds
            fn get_bg_color(
                &self,
                col: $crate::python_bindings::conversions::Pos,
                row: $crate::python_bindings::conversions::Pos,
            ) -> pyo3::PyResult<Option<(u8, u8, u8)>> {
                let col = col.0;
                let row = row.0;
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                if let Some(cell) = t.active_grid().get(col, row) {
                    Ok(Some(t.resolve_cell_colors(cell).bg))
                } else {
                    Ok(None)
                }
            }

            /// Get a cell's underline color at the specified position (SGR 58)
            ///
            /// Args:
            ///     col: Column index (0-based)
            ///     row: Row index (0-based)
            ///
            /// Returns:
            ///     Tuple of (r, g, b) values, or None if no underline color set or out of bounds
            fn get_underline_color(
                &self,
                col: $crate::python_bindings::conversions::Pos,
                row: $crate::python_bindings::conversions::Pos,
            ) -> pyo3::PyResult<Option<(u8, u8, u8)>> {
                let col = col.0;
                let row = row.0;
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                if let Some(cell) = t.active_grid().get(col, row) {
                    Ok(cell.underline_color().map(|c| t.resolve_color(&c)))
                } else {
                    Ok(None)
                }
            }

            /// Get cell attributes at the specified position
            ///
            /// Args:
            ///     col: Column index (0-based)
            ///     row: Row index (0-based)
            ///
            /// Returns:
            ///     Attributes | None: Style flags, underline style, hyperlink ID and
            ///     border masks, or None if out of bounds
            fn get_attributes(
                &self,
                col: $crate::python_bindings::conversions::Pos,
                row: $crate::python_bindings::conversions::Pos,
            ) -> pyo3::PyResult<Option<$crate::python_bindings::types::PyAttributes>> {
                let col = col.0;
                let row = row.0;
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                if let Some(cell) = t.active_grid().get(col, row) {
                    Ok(Some(
                        $crate::python_bindings::types::PyAttributes::from_cell(&t, cell),
                    ))
                } else {
                    Ok(None)
                }
            }

            /// Get hyperlink URL at the specified position
            ///
            /// Args:
            ///     col: Column index (0-based)
            ///     row: Row index (0-based)
            ///
            /// Returns:
            ///     URL string if the cell has a hyperlink, or None if no hyperlink or out of bounds
            fn get_hyperlink(
                &self,
                col: $crate::python_bindings::conversions::Pos,
                row: $crate::python_bindings::conversions::Pos,
            ) -> pyo3::PyResult<Option<String>> {
                let col = col.0;
                let row = row.0;
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                if let Some(cell) = t.active_grid().get(col, row) {
                    if let Some(id) = cell.flags().hyperlink_id {
                        return Ok(t.get_hyperlink_url(id.get()));
                    }
                }
                Ok(None)
            }

            /// Check if a line wraps to the next row
            ///
            /// Args:
            ///     row: Row index (0-based)
            ///
            /// Returns:
            ///     True if the line wraps to the next row, False otherwise
            fn is_line_wrapped(
                &self,
                row: $crate::python_bindings::conversions::Pos,
            ) -> pyo3::PyResult<bool> {
                let row = row.0;
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.active_grid().is_line_wrapped(row))
            }

            /// Get all cell data for a row in a single atomic operation
            ///
            /// This method retrieves all cell information for an entire row atomically,
            /// preventing race conditions in multi-threaded scenarios.
            ///
            /// Args:
            ///     row: Row index (0-based)
            ///
            /// Returns:
            ///     List of tuples (char, (fg_r, fg_g, fg_b), (bg_r, bg_g, bg_b), attributes) for each column,
            ///     or empty list if row is out of bounds
            fn get_line_cells(
                &self,
                row: $crate::python_bindings::conversions::Pos,
            ) -> pyo3::PyResult<$crate::python_bindings::types::LineCellData> {
                let row = row.0;
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                let grid = t.active_grid();
                let rows = grid.rows();

                if row >= rows {
                    return Ok(Vec::new());
                }

                let cols = grid.cols();
                let result = (0..cols)
                    .filter_map(|col| {
                        grid.get(col, row).map(|cell| {
                            let colors = t.resolve_cell_colors(cell);
                            (
                                cell.get_grapheme(),
                                colors.fg,
                                colors.bg,
                                $crate::python_bindings::types::PyAttributes::from_cell(&t, cell),
                            )
                        })
                    })
                    .collect();

                Ok(result)
            }

            /// Get word at cursor position
            ///
            /// Args:
            ///     col: Column position (0-indexed)
            ///     row: Row position (0-indexed)
            ///     word_chars: Optional custom word characters (default: "/-+\\~_." iTerm2-compatible)
            ///
            /// Returns:
            ///     Word at position or None if not on a word
            #[pyo3(signature = (col, row, word_chars = None))]
            fn get_word_at(
                &self,
                col: $crate::python_bindings::conversions::Pos,
                row: $crate::python_bindings::conversions::Pos,
                word_chars: Option<&str>,
            ) -> pyo3::PyResult<Option<String>> {
                let col = col.0;
                let row = row.0;
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.get_word_at(col, row, word_chars))
            }

            /// Get URL at cursor position
            ///
            /// Detects URLs with schemes: http://, https://, ftp://, file://, mailto:, ssh://
            ///
            /// Args:
            ///     col: Column position (0-indexed)
            ///     row: Row position (0-indexed)
            ///
            /// Returns:
            ///     URL at position or None if not on a URL
            ///
            /// Reads a soft-wrapped line as one line, so every row a URL wraps
            /// over finds it.
            fn get_url_at(
                &self,
                col: $crate::python_bindings::conversions::Pos,
                row: $crate::python_bindings::conversions::Pos,
            ) -> pyo3::PyResult<Option<String>> {
                let col = col.0;
                let row = row.0;
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.get_url_at(col, row))
            }

            /// Get full logical line following wrapping
            ///
            /// Args:
            ///     row: Row position (0-indexed)
            ///
            /// Returns:
            ///     Complete unwrapped line or None if row is invalid
            fn get_line_unwrapped(
                &self,
                row: $crate::python_bindings::conversions::Pos,
            ) -> pyo3::PyResult<Option<String>> {
                let row = row.0;
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.get_line_unwrapped(row))
            }
        }
    };
}

/// Emit content, clipboard, cursor-style, shell-integration, insecure-sequence,
/// and focus/paste event-sequence methods for `$ty`. (ARC-003/QA-001 batch.)
macro_rules! impl_terminal_content_misc {
    ($ty:ty $(, $m:tt)?) => {
        #[pymethods]
        impl $ty {
            /// Get the terminal content as a string
            ///
            /// Returns:
            ///     String representation of the terminal buffer
            fn content(&self) -> pyo3::PyResult<String> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.content())
            }

            fn __str__(&self) -> pyo3::PyResult<String> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.content())
            }

            /// Get the current clipboard content
            ///
            /// Returns:
            ///     Clipboard content as string, or None if empty
            fn clipboard(&self) -> pyo3::PyResult<Option<String>> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.clipboard().map(|s| s.to_string()))
            }

            /// Get the current cursor style
            ///
            /// Returns:
            ///     CursorStyle enum value
            fn cursor_style(
                &self,
            ) -> pyo3::PyResult<$crate::python_bindings::enums::PyCursorStyle> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.cursor().style().into())
            }

            /// Get focus in event sequence
            ///
            /// Returns:
            ///     Bytes for focus in event (if focus tracking is enabled)
            fn get_focus_in_event(&self) -> pyo3::PyResult<Vec<u8>> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.report_focus_in())
            }

            /// Get focus out event sequence
            ///
            /// Returns:
            ///     Bytes for focus out event (if focus tracking is enabled)
            fn get_focus_out_event(&self) -> pyo3::PyResult<Vec<u8>> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.report_focus_out())
            }

            /// Get bracketed paste start sequence
            ///
            /// Returns:
            ///     Bytes for paste start (if bracketed paste is enabled)
            fn get_paste_start(&self) -> pyo3::PyResult<Vec<u8>> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.bracketed_paste_start().to_vec())
            }

            /// Get bracketed paste end sequence
            ///
            /// Returns:
            ///     Bytes for paste end (if bracketed paste is enabled)
            fn get_paste_end(&self) -> pyo3::PyResult<Vec<u8>> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.bracketed_paste_end().to_vec())
            }

            /// Get shell integration state
            ///
            /// Returns:
            ///     Dictionary with shell integration info
            fn shell_integration_state(
                &self,
            ) -> pyo3::PyResult<$crate::python_bindings::types::PyShellIntegration> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                let si = t.shell_integration();
                Ok($crate::python_bindings::types::PyShellIntegration {
                    in_prompt: si.in_prompt(),
                    in_command_input: si.in_command_input(),
                    in_command_output: si.in_command_output(),
                    current_command: si.command().map(|s| s.to_string()),
                    last_exit_code: si.exit_code(),
                    cwd: si.cwd().map(|s| s.to_string()),
                    hostname: si.hostname().map(|s| s.to_string()),
                    username: si.username().map(|s| s.to_string()),
                })
            }

            /// Check if insecure sequences are disabled
            ///
            /// Returns:
            ///     True if insecure sequences are blocked, False otherwise
            fn disable_insecure_sequences(&self) -> pyo3::PyResult<bool> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.disable_insecure_sequences())
            }

            /// Set whether to filter potentially insecure escape sequences
            ///
            /// When enabled, certain sequences that could pose security risks are blocked:
            /// - OSC 52 (clipboard operations - can leak data)
            /// - OSC 8 (hyperlinks - can be used for phishing)
            /// - OSC 9/99/777 (notifications - can be annoying/misleading)
            /// - OSC 4, 10-12, 104 and 110-112 color changes
            /// - Sixel graphics (can consume excessive memory)
            /// - OSC 1337 File/MultipartFile/FilePart/FileEnd/RequestUpload (inline
            ///   images, file transfers, upload requests)
            ///
            /// When disabled (default), all standard sequences are processed normally.
            ///
            /// Args:
            ///     disable: True to block insecure sequences, False to allow (default)
            fn set_disable_insecure_sequences(& $($m)? self, disable: bool) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_disable_insecure_sequences(disable);
                Ok(())
            }

            /// Get the maximum total OSC data length in bytes (QA-012/SEC-003)
            ///
            /// Sequences exceeding this cap are rejected as a memory-exhaustion
            /// guard. Defaults to 1 MiB; raise it for larger inline images.
            ///
            /// Returns:
            ///     int: Current cap in bytes
            fn max_osc_data_length(&self) -> pyo3::PyResult<usize> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.max_osc_data_length())
            }

            /// Set the maximum total OSC data length in bytes (QA-012)
            ///
            /// Sequences exceeding this are rejected as a memory-exhaustion guard.
            /// Must stay large enough for inline images (iTerm2/Kitty base64) if used.
            ///
            /// Args:
            ///     max: New cap in bytes (e.g. 16 * 1024 * 1024 for 16 MiB)
            fn set_max_osc_data_length(& $($m)? self, max: usize) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_max_osc_data_length(max);
                Ok(())
            }
        }
    };
}

/// Emit search / selection / scrollback-line-query methods for `$ty`.
/// (ARC-003/QA-001 batch: search & selection.)
macro_rules! impl_terminal_search_select {
    ($ty:ty $(, $m:tt)?) => {
        #[pymethods]
        impl $ty {
            /// Find all occurrences of text in the visible screen
            ///
            /// Reads a soft-wrapped line as one line; row and col are where the item
            /// starts.
            ///
            /// Args:
            ///     pattern: Text to search for
            ///     case_sensitive: Whether search is case-sensitive (default: True)
            ///
            /// Returns:
            ///     List of (col, row) positions where pattern was found
            #[pyo3(signature = (pattern, case_sensitive = true))]
            fn find_text(
                &self,
                pattern: &str,
                case_sensitive: bool,
            ) -> pyo3::PyResult<Vec<(usize, usize)>> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.find_text(pattern, case_sensitive)
                    .into_iter()
                    .map(|m| (m.col, m.row as usize))
                    .collect())
            }

            /// Find next occurrence of text from given position
            ///
            /// Reads a soft-wrapped line as one line; row and col are where the item
            /// starts.
            ///
            /// Args:
            ///     pattern: Text to search for
            ///     from_col: Starting column position
            ///     from_row: Starting row position
            ///     case_sensitive: Whether search is case-sensitive (default: True)
            ///
            /// Returns:
            ///     (col, row) of next match, or None if not found
            #[pyo3(signature = (pattern, from_col, from_row, case_sensitive = true))]
            fn find_next(
                &self,
                pattern: &str,
                from_col: usize,
                from_row: usize,
                case_sensitive: bool,
            ) -> pyo3::PyResult<Option<(usize, usize)>> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.find_next(pattern, from_col, from_row, case_sensitive)
                    .map(|m| (m.col, m.row as usize)))
            }

            /// Find matching bracket/parenthesis at cursor position
            ///
            /// Supports: (), [], {}, <>
            ///
            /// Args:
            ///     col: Column position (0-indexed)
            ///     row: Row position (0-indexed)
            ///
            /// Returns:
            ///     (col, row) position of matching bracket, or None
            fn find_matching_bracket(
                &self,
                col: $crate::python_bindings::conversions::Pos,
                row: $crate::python_bindings::conversions::Pos,
            ) -> pyo3::PyResult<Option<(usize, usize)>> {
                let col = col.0;
                let row = row.0;
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.find_matching_bracket(col, row))
            }

            /// Get word boundaries at cursor position for smart selection
            ///
            /// Args:
            ///     col: Column position (0-indexed)
            ///     row: Row position (0-indexed)
            ///     word_chars: Optional custom word characters
            ///
            /// Returns:
            ///     ((start_col, start_row), (end_col, end_row)) or None if not on a word
            #[pyo3(signature = (col, row, word_chars = None))]
            fn select_word(
                & $($m)? self,
                col: $crate::python_bindings::conversions::Pos,
                row: $crate::python_bindings::conversions::Pos,
                word_chars: Option<&str>,
            ) -> pyo3::PyResult<Option<$crate::python_bindings::common::WordSelectionBounds>> {
                let col = col.0;
                let row = row.0;
                let mut t = self.term_mut();
                Ok(t.select_word(col, row, word_chars))
            }

            /// Select text within semantic delimiters
            ///
            /// Extracts content between matching delimiters around cursor.
            /// Supports: (), [], {}, <>, "", '', ``
            ///
            /// Args:
            ///     col: Column position (0-indexed)
            ///     row: Row position (0-indexed)
            ///     delimiters: String of delimiters to check (e.g., "()[]{}\"'")
            ///
            /// Returns:
            ///     Content between delimiters, or None if not inside delimiters
            fn select_semantic_region(
                & $($m)? self,
                col: usize,
                row: usize,
                delimiters: &str,
            ) -> pyo3::PyResult<Option<String>> {
                let mut t = self.term_mut();
                Ok(t.select_semantic_region(col, row, Some(delimiters)))
            }

            /// Get a specific line from the scrollback buffer with full cell data
            ///
            /// Args:
            ///     index: Scrollback line index (0 = oldest, scrollback_len()-1 = most recent)
            ///
            /// Returns:
            ///     List of tuples (char, (fg_r, fg_g, fg_b), (bg_r, bg_g, bg_b), attributes),
            ///     or None if index is out of bounds
            fn scrollback_line(
                &self,
                index: $crate::python_bindings::conversions::Pos,
            ) -> pyo3::PyResult<Option<Vec<$crate::python_bindings::common::ScrollbackCell>>> {
                let index = index.0;
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                let grid = t.grid();
                if let Some(line) = grid.scrollback_line(index) {
                    let cells: Vec<_> = line
                        .iter()
                        .map(|cell| {
                            let colors = t.resolve_cell_colors(cell);
                            (
                                cell.get_grapheme(),
                                colors.fg,
                                colors.bg,
                                $crate::python_bindings::types::PyAttributes::from_cell(&t, cell),
                            )
                        })
                        .collect();
                    Ok(Some(cells))
                } else {
                    Ok(None)
                }
            }
        }
    };
}

/// Emit debug-snapshot methods for `$ty`. (ARC-003/QA-001 batch: debug.)
macro_rules! impl_terminal_debug_snapshots {
    ($ty:ty) => {
        #[pymethods]
        impl $ty {
            /// Get a debug snapshot of the current buffer state
            ///
            /// Returns:
            ///     String containing a formatted view of the buffer
            fn debug_snapshot_buffer(&self) -> pyo3::PyResult<String> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                let grid = t.active_grid();
                Ok(grid.debug_snapshot())
            }

            /// Get a debug snapshot of the grid
            ///
            /// Returns:
            ///     String containing a formatted view of the grid
            fn debug_snapshot_grid(&self) -> pyo3::PyResult<String> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.grid().debug_snapshot())
            }

            /// Get a debug snapshot of the primary screen buffer
            ///
            /// Returns:
            ///     String containing a formatted view of the primary buffer
            fn debug_snapshot_primary(&self) -> pyo3::PyResult<String> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.grid().debug_snapshot())
            }

            /// Get a debug snapshot of the alternate screen buffer
            ///
            /// Returns:
            ///     String containing a formatted view of the alternate buffer
            fn debug_snapshot_alt(&self) -> pyo3::PyResult<String> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.alt_grid().debug_snapshot())
            }

            /// Log a debug snapshot with a label
            ///
            /// Args:
            ///     label: Description of this snapshot
            fn debug_log_snapshot(&self, label: &str) -> pyo3::PyResult<()> {
                use $crate::debug;
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                let grid = t.active_grid();
                let snapshot = grid.debug_snapshot();
                debug::log_buffer_snapshot(label, grid.rows(), grid.cols(), &snapshot);
                Ok(())
            }
        }
    };
}

/// Emit file-transfer API methods for `$ty`. (ARC-003/QA-001 batch: file transfer.)
/// Uses `transfer_to_py_dict` defined in `python_bindings::terminal::mod` (pub(crate),
/// visible to both the `terminal::*` submodules and the sibling `pty` module).
macro_rules! impl_terminal_file_transfer {
    ($ty:ty $(, $m:tt)?) => {
        #[pymethods]
        impl $ty {
            /// Get all active (in-progress) file transfers
            ///
            /// Returns a list of dictionaries, each describing an active transfer.
            ///
            /// Returns:
            ///     List of transfer dictionaries
            #[pyo3(text_signature = "($self)")]
            fn get_active_transfers(&self) -> pyo3::PyResult<Vec<pyo3::Py<pyo3::types::PyDict>>> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                let transfers = t.get_active_transfers();
                pyo3::Python::attach(|py| {
                    let mut result = Vec::with_capacity(transfers.len());
                    for transfer in &transfers {
                        result.push($crate::python_bindings::terminal::transfer_to_py_dict(
                            py, transfer, false,
                        )?);
                    }
                    Ok(result)
                })
            }

            /// Get all completed file transfers (includes failed and cancelled)
            ///
            /// Returns:
            ///     List of transfer dictionaries
            #[pyo3(text_signature = "($self)")]
            fn get_completed_transfers(
                &self,
            ) -> pyo3::PyResult<Vec<pyo3::Py<pyo3::types::PyDict>>> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                let transfers = t.get_completed_transfers();
                pyo3::Python::attach(|py| {
                    let mut result = Vec::with_capacity(transfers.len());
                    for transfer in &transfers {
                        result.push($crate::python_bindings::terminal::transfer_to_py_dict(
                            py, transfer, false,
                        )?);
                    }
                    Ok(result)
                })
            }

            /// Get a specific active transfer by ID
            ///
            /// Args:
            ///     transfer_id: The unique transfer identifier
            ///
            /// Returns:
            ///     Transfer dictionary if found, None otherwise
            #[pyo3(text_signature = "($self, transfer_id)")]
            fn get_transfer(
                &self,
                transfer_id: u64,
            ) -> pyo3::PyResult<Option<pyo3::Py<pyo3::types::PyDict>>> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                match t.get_transfer(transfer_id) {
                    Some(transfer) => pyo3::Python::attach(|py| {
                        Ok(Some(
                            $crate::python_bindings::terminal::transfer_to_py_dict(
                                py, &transfer, false,
                            )?,
                        ))
                    }),
                    None => Ok(None),
                }
            }

            /// Take a completed transfer by ID, removing it from the completed buffer
            ///
            /// Args:
            ///     transfer_id: The unique transfer identifier
            ///
            /// Returns:
            ///     Transfer dictionary with "data" key (bytes) if found, None otherwise
            #[pyo3(text_signature = "($self, transfer_id)")]
            fn take_completed_transfer(
                & $($m)? self,
                transfer_id: u64,
            ) -> pyo3::PyResult<Option<pyo3::Py<pyo3::types::PyDict>>> {
                // The guard drops here: building the dict can run Python code.
                let transfer = self.term_mut().take_completed_transfer(transfer_id);
                match transfer {
                    Some(transfer) => pyo3::Python::attach(|py| {
                        Ok(Some(
                            $crate::python_bindings::terminal::transfer_to_py_dict(
                                py, &transfer, true,
                            )?,
                        ))
                    }),
                    None => Ok(None),
                }
            }

            /// Cancel an active file transfer
            ///
            /// Args:
            ///     transfer_id: The unique transfer identifier
            ///
            /// Returns:
            ///     True if the transfer was found and cancelled, False otherwise
            #[pyo3(text_signature = "($self, transfer_id)")]
            fn cancel_file_transfer(& $($m)? self, transfer_id: u64) -> pyo3::PyResult<bool> {
                let mut t = self.term_mut();
                Ok(t.cancel_file_transfer(transfer_id))
            }

            /// Send upload data in response to an UploadRequested event
            ///
            /// A PtyTerminal writes the answer to the child, as write() does,
            /// and raises like it before a spawn. A Terminal puts it in
            /// drain_responses().
            ///
            /// Args:
            ///     data: Raw file data bytes to upload
            #[pyo3(text_signature = "($self, data)")]
            fn send_upload_data(
                & $($m)? self,
                py: pyo3::Python<'_>,
                data: &[u8],
            ) -> pyo3::PyResult<()> {
                self.answer_upload(py, &crate::terminal::file_transfer::upload_response(data))
            }

            /// Cancel an upload request
            #[pyo3(text_signature = "($self)")]
            fn cancel_upload(& $($m)? self, py: pyo3::Python<'_>) -> pyo3::PyResult<()> {
                self.answer_upload(py, &[crate::terminal::file_transfer::UPLOAD_CANCEL])
            }

            /// Set the maximum allowed file transfer size in bytes
            ///
            /// Args:
            ///     max_bytes: Maximum transfer size in bytes
            #[pyo3(text_signature = "($self, max_bytes)")]
            fn set_max_transfer_size(& $($m)? self, max_bytes: usize) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_max_transfer_size(max_bytes);
                Ok(())
            }

            /// Get the current maximum allowed file transfer size in bytes
            ///
            /// Returns:
            ///     Maximum transfer size in bytes (default: 50 MB)
            #[pyo3(text_signature = "($self)")]
            fn get_max_transfer_size(&self) -> pyo3::PyResult<usize> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.get_max_transfer_size())
            }
        }
    };
}

/// Emit text/html export + animation-tick methods for `$ty`.
/// (ARC-003/QA-001 batch: exports + animations.)
macro_rules! impl_terminal_exports {
    ($ty:ty $(, $m:tt)?) => {
        #[pymethods]
        impl $ty {
            /// Export entire buffer (scrollback + current screen) as plain text
            ///
            /// Returns:
            ///     String containing all text content
            fn export_text(&self) -> pyo3::PyResult<String> {
                Ok($crate::python_bindings::common::TerminalAccess::export_text_full(self))
            }

            /// Export entire buffer (scrollback + current screen) with ANSI styling
            ///
            /// Returns:
            ///     String containing text content with ANSI escape codes
            fn export_styled(&self) -> pyo3::PyResult<String> {
                Ok($crate::python_bindings::common::TerminalAccess::export_styled_full(self))
            }

            /// Export terminal content as HTML
            ///
            /// Args:
            ///     include_styles: Whether to include full HTML document with CSS (default: True)
            ///
            /// Returns:
            ///     HTML string with terminal content and styling
            ///
            /// When include_styles is True, returns a complete HTML document.
            /// When False, returns just the styled content (useful for embedding).
            #[pyo3(signature = (include_styles = true))]
            fn export_html(&self, include_styles: bool) -> pyo3::PyResult<String> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.export_html(include_styles))
            }

            /// Update all Kitty graphics animations and trigger refresh if frames changed
            ///
            /// This method should be called regularly (e.g., 60Hz) to advance animation frames.
            /// It returns a list of image IDs whose frames changed, allowing frontends to
            /// selectively refresh only graphics that were updated.
            ///
            /// Returns:
            ///     List of image IDs that changed frames
            fn update_animations(& $($m)? self) -> pyo3::PyResult<Vec<u32>> {
                let mut t = self.term_mut();
                Ok(t.update_animations())
            }

            /// Export recording to asciicast v2 format
            ///
            /// Args:
            ///     session: RecordingSession from stop_recording()
            ///
            /// Returns:
            ///     Asciicast format string
            #[pyo3(signature = (session=None))]
            fn export_asciicast(
                &self,
                session: Option<&$crate::python_bindings::types::PyRecordingSession>,
                _py: pyo3::Python,
            ) -> pyo3::PyResult<String> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                if let Some(session) = session {
                    Ok(t.export_asciicast(&session.inner))
                } else if let Some(active) = t.get_recording_session() {
                    Ok(t.export_asciicast(active))
                } else {
                    Err(pyo3::exceptions::PyValueError::new_err(
                        "No active recording session (pass session=stop_recording())",
                    ))
                }
            }

            /// Export recording to asciicast v3 format
            ///
            /// v3 uses a nested `term` header object, relative per-event intervals,
            /// and `"COLSxROWS"` resize data. A `g` graphics event is emitted per
            /// graphic in the store (live placements and scrollback promotions)
            /// carrying protocol, geometry, position and base64 RGBA pixels.
            ///
            /// Args:
            ///     session: RecordingSession from stop_recording()
            ///
            /// Returns:
            ///     Asciicast v3 format string
            #[pyo3(signature = (session=None))]
            fn export_asciicast_v3(
                &self,
                session: Option<&$crate::python_bindings::types::PyRecordingSession>,
                _py: pyo3::Python,
            ) -> pyo3::PyResult<String> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                if let Some(session) = session {
                    Ok(t.export_asciicast_v3(&session.inner))
                } else if let Some(active) = t.get_recording_session() {
                    Ok(t.export_asciicast_v3(active))
                } else {
                    Err(pyo3::exceptions::PyValueError::new_err(
                        "No active recording (pass session=stop_recording())",
                    ))
                }
            }

            /// Export recording to JSON format
            ///
            /// Returns:
            ///     JSON format string
            #[pyo3(signature = (session=None))]
            fn export_json(
                &self,
                session: Option<&$crate::python_bindings::types::PyRecordingSession>,
                _py: pyo3::Python,
            ) -> pyo3::PyResult<String> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                if let Some(session) = session {
                    Ok(t.export_json(&session.inner))
                } else if let Some(active) = t.get_recording_session() {
                    Ok(t.export_json(active))
                } else {
                    Err(pyo3::exceptions::PyValueError::new_err(
                        "No active recording session (pass session=stop_recording())",
                    ))
                }
            }

            /// Get the number of scrollback lines
            ///
            /// Returns:
            ///     Number of lines in scrollback buffer
            fn scrollback_len(&self) -> pyo3::PyResult<usize> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok(t.grid().scrollback_len())
            }

            /// Get a specific line from the terminal buffer
            ///
            /// Args:
            ///     row: Row index (0-based)
            ///
            /// Returns:
            ///     String content of the specified row, or None if row is out of bounds
            fn get_line(
                &self,
                row: $crate::python_bindings::conversions::Pos,
            ) -> pyo3::PyResult<Option<String>> {
                let row = row.0;
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                if let Some(line) = t.active_grid().row(row) {
                    Ok(Some(
                        line.iter()
                            .filter(|cell| !cell.flags().wide_char_spacer())
                            .map(|cell| cell.get_grapheme())
                            .collect::<Vec<String>>()
                            .join(""),
                    ))
                } else {
                    Ok(None)
                }
            }

            /// Get a cell's character at the specified position (includes combining characters/modifiers)
            ///
            /// Args:
            ///     col: Column index (0-based)
            ///     row: Row index (0-based)
            ///
            /// Returns:
            ///     Character (grapheme cluster) at the position, or None if out of bounds
            fn get_char(
                &self,
                col: $crate::python_bindings::conversions::Pos,
                row: $crate::python_bindings::conversions::Pos,
            ) -> pyo3::PyResult<Option<String>> {
                let col = col.0;
                let row = row.0;
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                if let Some(cell) = t.active_grid().get(col, row) {
                    Ok(Some(cell.get_grapheme()))
                } else {
                    Ok(None)
                }
            }

            /// Create atomic snapshot of current screen state
            ///
            /// Captures all lines, cursor state, and screen identity atomically.
            /// The snapshot is immutable and will not change even if the terminal
            /// state changes (e.g., alternate screen switches).
            ///
            /// Returns:
            ///     ScreenSnapshot with all terminal state
            fn create_snapshot(
                &self,
            ) -> pyo3::PyResult<$crate::python_bindings::types::PyScreenSnapshot> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);

                // Get current grid (will be either primary or alternate)
                let grid = t.active_grid();
                let rows = grid.rows();
                let cols = grid.cols();

                // Capture all lines while holding terminal reference
                let mut lines = Vec::with_capacity(rows);
                let mut wrapped_lines = Vec::with_capacity(rows);
                for row in 0..rows {
                    let mut line = Vec::with_capacity(cols);
                    for col in 0..cols {
                        if let Some(cell) = grid.get(col, row) {
                            // Palette, OSC 10/11 defaults and bold
                            // brightening: the shared resolver (ARC-101).
                            let colors = t.resolve_cell_colors(cell);
                            line.push((
                                cell.get_grapheme(),
                                colors.fg,
                                colors.bg,
                                $crate::python_bindings::types::PyAttributes::from_cell(&t, cell),
                            ));
                        } else {
                            // Empty cell
                            line.push((
                                " ".to_string(),
                                (0, 0, 0),
                                (0, 0, 0),
                                $crate::python_bindings::types::PyAttributes::default(),
                            ));
                        }
                    }
                    lines.push(line);
                    wrapped_lines.push(grid.is_line_wrapped(row));
                }

                let cursor = t.cursor();

                Ok($crate::python_bindings::types::PyScreenSnapshot {
                    lines,
                    wrapped_lines,
                    cursor_pos: (cursor.col, cursor.row),
                    cursor_visible: cursor.visible,
                    cursor_style: cursor.style.into(),
                    is_alt_screen: t.is_alt_screen_active(),
                    generation: 0, // Terminal doesn't have generation tracking
                    size: (cols, rows),
                })
            }

            /// Get terminal statistics
            ///
            /// Returns:
            ///     Dictionary with statistics: cols, rows, scrollback_lines, total_cells,
            ///     non_whitespace_lines, graphics_count, estimated_memory_bytes
            fn get_stats(&self) -> pyo3::PyResult<std::collections::HashMap<String, usize>> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                let stats = t.get_stats();
                let mut result = std::collections::HashMap::new();
                result.insert("cols".to_string(), stats.cols);
                result.insert("rows".to_string(), stats.rows);
                result.insert("scrollback_lines".to_string(), stats.scrollback_lines);
                result.insert("total_cells".to_string(), stats.total_cells);
                result.insert(
                    "non_whitespace_lines".to_string(),
                    stats.non_whitespace_lines,
                );
                result.insert("graphics_count".to_string(), stats.graphics_count);
                result.insert(
                    "estimated_memory_bytes".to_string(),
                    stats.estimated_memory_bytes,
                );
                result.insert("hyperlink_count".to_string(), stats.hyperlink_count);
                result.insert(
                    "hyperlink_memory_bytes".to_string(),
                    stats.hyperlink_memory_bytes,
                );
                result.insert("color_stack_depth".to_string(), stats.color_stack_depth);
                result.insert("title_stack_depth".to_string(), stats.title_stack_depth);
                result.insert(
                    "keyboard_stack_depth".to_string(),
                    stats.keyboard_stack_depth,
                );
                result.insert(
                    "response_buffer_size".to_string(),
                    stats.response_buffer_size,
                );
                result.insert("dirty_row_count".to_string(), stats.dirty_row_count);
                result.insert("pending_bell_events".to_string(), stats.pending_bell_events);
                result.insert(
                    "pending_terminal_events".to_string(),
                    stats.pending_terminal_events,
                );
                Ok(result)
            }

            /// Get scrollback usage
            ///
            /// Returns:
            ///     Tuple of (used_lines, max_capacity)
            fn get_scrollback_usage(&self) -> pyo3::PyResult<(usize, usize)> {
                let t = $crate::python_bindings::common::TerminalAccess::term_ref(self);
                Ok((t.get_scrollback_usage(), t.grid().max_scrollback()))
            }

            /// Set keyboard protocol flags (Kitty keyboard protocol)
            ///
            /// Args:
            ///     flags: Flags to set (1=disambiguate, 2=report events, 4=alternate keys, 8=report all, 16=associated text)
            ///     mode: 1=replace the flags, 2=add to the current flags, 3=report
            ///         them without changing; any other value replaces (default: 1).
            ///         Pass flags=0 to disable.
            ///
            /// Has the effect of CSI = flags ; mode u. The report of mode 3 is
            /// returned by drain_responses().
            #[pyo3(signature = (flags, mode=1))]
            fn set_keyboard_flags(& $($m)? self, flags: u16, mode: u8) -> pyo3::PyResult<()> {
                let report = {
                    let mut t = self.term_mut();
                    match mode {
                        3 => Some(t.keyboard_flags_reply()),
                        2 => {
                            let added = t.keyboard_flags() | flags;
                            t.set_keyboard_flags(added);
                            None
                        }
                        _ => {
                            t.set_keyboard_flags(flags);
                            None
                        }
                    }
                };
                if let Some(report) = report {
                    self.push_host_reply(report.as_bytes());
                }
                Ok(())
            }

            /// Query current keyboard flags (Kitty keyboard protocol)
            ///
            /// Returns:
            ///     None. The answer (CSI ? flags u) is returned by drain_responses()
            fn query_keyboard_flags(& $($m)? self) -> pyo3::PyResult<()> {
                let reply = self.term_mut().keyboard_flags_reply();
                self.push_host_reply(reply.as_bytes());
                Ok(())
            }

            /// Push current keyboard flags to stack and set new flags
            ///
            /// Args:
            ///     flags: New flags to set
            ///
            /// Has the effect of CSI > flags u.
            fn push_keyboard_flags(& $($m)? self, flags: u16) -> pyo3::PyResult<()> {
                self.term_mut().push_keyboard_flags(flags);
                Ok(())
            }

            /// Pop keyboard flags from stack
            ///
            /// Args:
            ///     count: Number of flags to pop from stack (default: 1)
            ///
            /// Has the effect of CSI < count u: 0 pops one entry, and a pop
            /// that finds no entry resets the flags.
            #[pyo3(signature = (count=1))]
            fn pop_keyboard_flags(& $($m)? self, count: usize) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                // One past the stack already resets the flags.
                let count = count.clamp(1, t.keyboard_stack().len() + 1);
                t.pop_keyboard_flags(count);
                Ok(())
            }

            /// Query default foreground color (OSC 10)
            ///
            /// Answers as an OSC 10 ; ? ST query would, in drain_responses().
            /// Response format: ESC ] 10 ; rgb:rrrr/gggg/bbbb ESC \
            fn query_default_fg(& $($m)? self) -> pyo3::PyResult<()> {
                let reply = self.term_mut().dynamic_color_reply("10");
                if let Some(reply) = reply {
                    self.push_host_reply(reply.as_bytes());
                }
                Ok(())
            }

            /// Query default background color (OSC 11)
            ///
            /// Answers as an OSC 11 ; ? ST query would, in drain_responses().
            /// Response format: ESC ] 11 ; rgb:rrrr/gggg/bbbb ESC \
            fn query_default_bg(& $($m)? self) -> pyo3::PyResult<()> {
                let reply = self.term_mut().dynamic_color_reply("11");
                if let Some(reply) = reply {
                    self.push_host_reply(reply.as_bytes());
                }
                Ok(())
            }

            /// Query cursor color (OSC 12)
            ///
            /// Answers as an OSC 12 ; ? ST query would, in drain_responses().
            /// Response format: ESC ] 12 ; rgb:rrrr/gggg/bbbb ESC \
            fn query_cursor_color(& $($m)? self) -> pyo3::PyResult<()> {
                let reply = self.term_mut().dynamic_color_reply("12");
                if let Some(reply) = reply {
                    self.push_host_reply(reply.as_bytes());
                }
                Ok(())
            }

            /// Set ANSI palette color (0-15)
            ///
            /// Args:
            ///     index: Palette index (0-15)
            ///     r: Red component (0-255)
            ///     g: Green component (0-255)
            ///     b: Blue component (0-255)
            ///
            /// Raises:
            ///     ValueError: If index is not in range 0-15
            fn set_ansi_palette_color(
                & $($m)? self,
                index: usize,
                r: u8,
                g: u8,
                b: u8,
            ) -> pyo3::PyResult<()> {
                let mut t = self.term_mut();
                t.set_ansi_palette_color(index, $crate::color::Color::Rgb(r, g, b))
                    .map_err(pyo3::PyErr::new::<pyo3::exceptions::PyValueError, _>)?;
                Ok(())
            }
        }
    };
}

/// Render one snapshot to encoded bytes with the GIL released (QA-003): the
/// render can process an entire grid plus scrollback, and no Python object
/// is touched during it — the same contract the PTY write paths hold
/// (`write_pty`). A free function, not a helper method: every fn
/// in a `#[pymethods]` block is exported to Python.
pub(crate) fn render_snapshot_detached(
    py: pyo3::Python<'_>,
    snap: &crate::screenshot::TerminalRenderSnapshot,
    config: crate::screenshot::ScreenshotConfig,
) -> pyo3::PyResult<Vec<u8>> {
    py.detach(move || {
        use crate::screenshot::ScreenshotError;
        crate::screenshot::render_terminal_from_snapshot(snap, config).map_err(|e| match e {
            e @ ScreenshotError::InvalidConfig(_) => pyo3::PyErr::from(e),
            e => pyo3::exceptions::PyRuntimeError::new_err(format!("Screenshot error: {}", e)),
        })
    })
}

/// Emit the screenshot surface for `$ty` (QA-004).
///
/// `screenshot`/`screenshot_to_file`/`screenshot_config`/
/// `screenshot_to_file_config` were duplicated verbatim across
/// `PyTerminal` and `PyPtyTerminal`; both now share this macro, which
/// reaches the terminal through `TerminalAccess::term_ref` — the same
/// axis the other shared-method macros abstract. When `bold_brightening`
/// or `background_color` are not given, the terminal's own theme values
/// are used (both docstrings already documented that default).
macro_rules! impl_terminal_screenshot_methods {
    ($ty:ty) => {
        #[pymethods]
        impl $ty {
            /// Take a screenshot of the current visible buffer
            ///
            /// Args:
            ///     format: Image format ("png", "jpeg", "svg", "bmp"). Default: "png"
            ///     font_path: Path to TTF/OTF font file. Default: None (use embedded JetBrains Mono)
            ///     font_size: Font size in pixels. Default: 14.0
            ///     include_scrollback: Draw the scrollback above the view, oldest
            ///         line first; the image grows with it. Default: False
            ///     padding: Padding around content in pixels. Default: 10
            ///     quality: JPEG quality (1-100). Default: 90
            ///     render_cursor: Render cursor in screenshot. Default: False
            ///     cursor_color: RGB tuple for cursor color. Default: None (white)
            ///     sixel_mode: Sixel rendering mode ('disabled', 'pixels', 'halfblocks'). Default: 'halfblocks'
            ///     scrollback_offset: Number of lines to scroll back from current position. Default: 0
            ///     link_color: RGB tuple for link color. Default: None (use theme color)
            ///     bold_color: RGB tuple for bold text. Default: None (use theme color)
            ///     use_bold_color: Use custom bold color. Default: None (use theme setting)
            ///     bold_brightening: Enable bold brightening (ANSI 0-7 -> 8-15). Default: None (use theme setting)
            ///     background_color: Background color RGB tuple. Default: None (use terminal's default background)
            ///     faint_text_alpha: Alpha multiplier for faint/dim text (0.0-1.0). Default: None (the terminal's setting)
            ///     minimum_contrast: Minimum contrast adjustment (0.0-1.0). Default: 0.5 (moderate contrast adjustment)
            ///
            /// Returns:
            ///     Bytes of the image in the specified format
            ///
            /// Note:
            ///     Fonts: Embedded JetBrains Mono + Noto Emoji (monochrome) are used by default.
            ///     System emoji/CJK fonts are automatically used as fallback when available.
            ///
            /// Raises:
            ///     ValueError: If a setting is out of range (font_size 1-512, line and
            ///         character multipliers 0.1-10, padding up to 4096, 100 million
            ///         pixels for raster formats and for SVG with include_scrollback,
            ///         and 65,535 pixels per side for JPEG) or a name is not
            ///         recognized
            ///     RuntimeError: If rendering fails
            #[pyo3(signature = (
                                                                        format = "png",
                                                                        font_path = None,
                                                                        font_size = 14.0,
                                                                        include_scrollback = false,
                                                                        padding = 10,
                                                                        quality = 90,
                                                                        render_cursor = false,
                                                                        cursor_color = None,
                                                                        sixel_mode = "halfblocks",
                                                                        scrollback_offset = 0,
                                                                        link_color = None,
                                                                        bold_color = None,
                                                                        use_bold_color = None,
                                                                        bold_brightening = None,
                                                                        background_color = None,
                                                                        faint_text_alpha = None,
                                                                        minimum_contrast = 0.5
                                                                    ))]
            #[allow(
                clippy::too_many_arguments,
                reason = "Python keyword arguments, one per screenshot option; a struct would change the Python API"
            )]
            fn screenshot(
                slf: &pyo3::Bound<'_, Self>,
                format: &str,
                font_path: Option<String>,
                font_size: f32,
                include_scrollback: bool,
                padding: u32,
                quality: u8,
                render_cursor: bool,
                cursor_color: Option<(u8, u8, u8)>,
                sixel_mode: &str,
                scrollback_offset: usize,
                link_color: Option<(u8, u8, u8)>,
                bold_color: Option<(u8, u8, u8)>,
                use_bold_color: Option<bool>,
                bold_brightening: Option<bool>,
                background_color: Option<(u8, u8, u8)>,
                faint_text_alpha: Option<f32>,
                minimum_contrast: f64,
            ) -> pyo3::PyResult<Vec<u8>> {
                use $crate::screenshot::{ImageFormat, ScreenshotConfig};

                let img_format = match format.to_lowercase().as_str() {
                    "png" => ImageFormat::Png,
                    "jpeg" | "jpg" => ImageFormat::Jpeg,
                    "svg" => ImageFormat::Svg,
                    "bmp" => ImageFormat::Bmp,
                    _ => {
                        return Err(pyo3::exceptions::PyValueError::new_err(format!(
                            "Invalid format: {}. Use png, jpeg, svg, or bmp",
                            format
                        )))
                    }
                };

                // Theme settings from the terminal are the defaults when the
                // corresponding args are not explicitly provided. The object
                // borrow and the read guard live only inside this block: the
                // render below releases the GIL, and a borrow held over it
                // refuses every `&mut self` method on other threads (ARC-004).
                let (term_bg_color, snap) = {
                    let this = slf.try_borrow()?;
                    let t = $crate::python_bindings::common::TerminalAccess::term_ref(&*this);
                    (
                        t.default_bg().to_rgb(),
                        t.render_snapshot_for(
                            &ScreenshotConfig {
                                include_scrollback,
                                ..Default::default()
                            },
                            scrollback_offset,
                        ),
                    )
                };

                let config = ScreenshotConfig {
                    format: img_format,
                    font_path: font_path.map(std::path::PathBuf::from),
                    font_size,
                    include_scrollback,
                    padding_px: padding,
                    quality: quality.min(100),
                    render_cursor,
                    cursor_color: cursor_color.unwrap_or((255, 255, 255)),
                    sixel_render_mode: $crate::python_bindings::conversions::parse_sixel_mode(
                        sixel_mode,
                    )?,
                    link_color,
                    bold_color,
                    use_bold_color,
                    bold_brightening,
                    background_color: background_color.or(Some(term_bg_color)),
                    minimum_contrast: $crate::python_bindings::screenshot_config::unit_or(
                        minimum_contrast,
                        0.5,
                    ),
                    faint_text_alpha: $crate::python_bindings::screenshot_config::unit_interval(
                        faint_text_alpha,
                    ),
                    ..Default::default()
                };

                $crate::python_bindings::common::render_snapshot_detached(slf.py(), &snap, config)
            }

            /// Take a screenshot and save to file
            ///
            /// The image format is auto-detected from the file extension if not specified.
            ///
            /// Args:
            ///     path: Output file path
            ///     format: Image format (optional, auto-detected from extension)
            ///     font_path: Path to TTF/OTF font file. Default: None (use embedded JetBrains Mono)
            ///     font_size: Font size in pixels. Default: 14.0
            ///     include_scrollback: Draw the scrollback above the view, oldest
            ///         line first; the image grows with it. Default: False
            ///     padding: Padding around content in pixels. Default: 10
            ///     quality: JPEG quality (1-100). Default: 90
            ///     render_cursor: Render cursor in screenshot. Default: False
            ///     cursor_color: RGB tuple for cursor color. Default: None (white)
            ///     sixel_mode: Sixel rendering mode ('disabled', 'pixels', 'halfblocks'). Default: 'halfblocks'
            ///     scrollback_offset: Number of lines to scroll back from current position. Default: 0
            ///     link_color: RGB tuple for link color. Default: None (use theme color)
            ///     bold_color: RGB tuple for bold text. Default: None (use theme color)
            ///     use_bold_color: Use custom bold color. Default: None (use theme setting)
            ///     bold_brightening: Enable bold brightening (ANSI 0-7 -> 8-15). Default: None (use theme setting)
            ///     background_color: Background color RGB tuple. Default: None (use terminal's default background)
            ///     faint_text_alpha: Alpha multiplier for faint/dim text (0.0-1.0). Default: None (the terminal's setting)
            ///     minimum_contrast: Minimum contrast adjustment (0.0-1.0). Default: 0.5 (moderate contrast adjustment)
            ///
            /// Returns:
            ///     None
            ///
            /// Note:
            ///     Fonts: Embedded JetBrains Mono + Noto Emoji (monochrome) are used by default.
            ///     System emoji/CJK fonts are automatically used as fallback when available.
            ///
            /// Raises:
            ///     ValueError: If a setting is out of range (font_size 1-512, line and
            ///         character multipliers 0.1-10, padding up to 4096, 100 million
            ///         pixels for raster formats and for SVG with include_scrollback,
            ///         and 65,535 pixels per side for JPEG) or a name is not
            ///         recognized
            ///     RuntimeError: If rendering fails
            ///     OSError: If the file cannot be written
            #[pyo3(signature = (
                                                                        path,
                                                                        format = None,
                                                                        font_path = None,
                                                                        font_size = 14.0,
                                                                        include_scrollback = false,
                                                                        padding = 10,
                                                                        quality = 90,
                                                                        render_cursor = false,
                                                                        cursor_color = None,
                                                                        sixel_mode = "halfblocks",
                                                                        scrollback_offset = 0,
                                                                        link_color = None,
                                                                        bold_color = None,
                                                                        use_bold_color = None,
                                                                        bold_brightening = None,
                                                                        background_color = None,
                                                                        faint_text_alpha = None,
                                                                        minimum_contrast = 0.5
                                                                    ))]
            #[allow(
                clippy::too_many_arguments,
                reason = "Python keyword arguments, one per screenshot option; a struct would change the Python API"
            )]
            fn screenshot_to_file(
                slf: &pyo3::Bound<'_, Self>,
                path: &str,
                format: Option<&str>,
                font_path: Option<String>,
                font_size: f32,
                include_scrollback: bool,
                padding: u32,
                quality: u8,
                render_cursor: bool,
                cursor_color: Option<(u8, u8, u8)>,
                sixel_mode: &str,
                scrollback_offset: usize,
                link_color: Option<(u8, u8, u8)>,
                bold_color: Option<(u8, u8, u8)>,
                use_bold_color: Option<bool>,
                bold_brightening: Option<bool>,
                background_color: Option<(u8, u8, u8)>,
                faint_text_alpha: Option<f32>,
                minimum_contrast: f64,
            ) -> pyo3::PyResult<()> {
                use std::path::Path;

                // Auto-detect format from file extension if not provided
                let detected_format = format
                    .or_else(|| Path::new(path).extension().and_then(|s| s.to_str()))
                    .unwrap_or("png");

                let bytes = Self::screenshot(
                    slf,
                    detected_format,
                    font_path,
                    font_size,
                    include_scrollback,
                    padding,
                    quality,
                    render_cursor,
                    cursor_color,
                    sixel_mode,
                    scrollback_offset,
                    link_color,
                    bold_color,
                    use_bold_color,
                    bold_brightening,
                    background_color,
                    faint_text_alpha,
                    minimum_contrast,
                )?;

                std::fs::write(path, bytes).map_err(|e| {
                    pyo3::exceptions::PyIOError::new_err(format!("Failed to write file: {}", e))
                })
            }

            /// Take a screenshot using a reusable `ScreenshotConfig` (QA-005).
            ///
            /// Avoids repeating 16+ keyword args on every call. Build a config once
            /// and pass it here:
            /// ```python
            /// cfg = ScreenshotConfig(format="png", font_size=16.0, render_cursor=True)
            /// term.screenshot_config(cfg, scrollback_offset=0)
            /// ```
            ///
            /// Args:
            ///     config: A `ScreenshotConfig` (keyword-arg constructor).
            ///     scrollback_offset: Lines to scroll back from current position.
            ///
            /// Raises:
            ///     ValueError: If a setting is out of range (font_size 1-512, line and
            ///         character multipliers 0.1-10, padding up to 4096, 100 million
            ///         pixels for raster formats and for SVG with include_scrollback,
            ///         and 65,535 pixels per side for JPEG) or a name is not
            ///         recognized
            ///     RuntimeError: If rendering fails
            #[pyo3(signature = (config, scrollback_offset=0))]
            fn screenshot_config(
                slf: &pyo3::Bound<'_, Self>,
                config: &$crate::python_bindings::screenshot_config::PyScreenshotConfig,
                scrollback_offset: usize,
            ) -> pyo3::PyResult<Vec<u8>> {
                let cfg = config.to_screenshot_config()?;
                let snap = {
                    let this = slf.try_borrow()?;
                    let t = $crate::python_bindings::common::TerminalAccess::term_ref(&*this);
                    t.render_snapshot_for(&cfg, scrollback_offset)
                };
                $crate::python_bindings::common::render_snapshot_detached(slf.py(), &snap, cfg)
            }

            /// Take a screenshot to a file using a reusable `ScreenshotConfig` (QA-005).
            ///
            /// Raises:
            ///     ValueError: If a setting is out of range (font_size 1-512, line and
            ///         character multipliers 0.1-10, padding up to 4096, 100 million
            ///         pixels for raster formats and for SVG with include_scrollback,
            ///         and 65,535 pixels per side for JPEG) or a name is not
            ///         recognized
            ///     RuntimeError: If rendering fails
            ///     OSError: If the file cannot be written
            #[pyo3(signature = (path, config, scrollback_offset=0))]
            fn screenshot_to_file_config(
                slf: &pyo3::Bound<'_, Self>,
                path: &str,
                config: &$crate::python_bindings::screenshot_config::PyScreenshotConfig,
                scrollback_offset: usize,
            ) -> pyo3::PyResult<()> {
                let bytes = Self::screenshot_config(slf, config, scrollback_offset)?;
                std::fs::write(path, bytes).map_err(|e| {
                    pyo3::exceptions::PyIOError::new_err(format!("Failed to write file: {}", e))
                })
            }
        }
    };
}

/// The type-specific half of `flush_synchronized_updates`.
pub(crate) trait DeferredFlush: pyo3::PyClass {
    /// Apply the buffered update and return its undelivered observer events,
    /// with the object no longer borrowed or locked.
    fn flush_deferred(
        slf: &pyo3::Bound<'_, Self>,
    ) -> pyo3::PyResult<crate::terminal::ObserverDispatchBatch>;
}

/// The type-specific half of `resize_pixels` (ARC-006): `PyTerminal` resizes
/// the grid and records the pixel size; `PyPtyTerminal` also narrows to the
/// PTY's `u16` winsize fields and signals the child.
pub(crate) trait PixelResize: pyo3::PyClass {
    /// Resize to `cols`×`rows` with a `pixel_width`×`pixel_height` text area.
    /// Called after the shared non-zero dimension check. Returns observer
    /// callbacks to run once the object is no longer borrowed.
    fn apply_pixel_resize(
        slf: &pyo3::Bound<'_, Self>,
        cols: usize,
        rows: usize,
        pixel_width: usize,
        pixel_height: usize,
    ) -> pyo3::PyResult<Option<crate::terminal::ObserverDispatchBatch>>;
}

/// Emit the `resize_pixels` pymethod for `$ty` once: the Python signature and
/// the shared dimension check, delegating to `PixelResize`. The docstring
/// is passed per type so each class keeps its own wording.
macro_rules! impl_terminal_resize_pixels {
    ($ty:ty, $(#[$doc:meta])*) => {
        #[pymethods]
        impl $ty {
            $(#[$doc])*
            #[pyo3(signature = (cols, rows, pixel_width, pixel_height))]
            fn resize_pixels(
                slf: &pyo3::Bound<'_, Self>,
                cols: usize,
                rows: usize,
                pixel_width: usize,
                pixel_height: usize,
            ) -> pyo3::PyResult<()> {
                $crate::python_bindings::conversions::check_positive_dims(cols, rows)?;
                let batch = <Self as $crate::python_bindings::common::PixelResize>::apply_pixel_resize(
                    slf,
                    cols,
                    rows,
                    pixel_width,
                    pixel_height,
                )?;
                match batch {
                    Some(batch) => $crate::python_bindings::observer::deliver(batch),
                    None => Ok(()),
                }
            }
        }
    };
}

// ARC-117: crate-private re-exports instead of #[macro_export], which put
// these macros in the public crate-root API although they expand to
// pub(crate) items (`TerminalAccess`). Invoke them as
// `crate::python_bindings::common::impl_terminal_X!(Ty)`.
pub(crate) use {
    impl_repr, impl_terminal_badge_session, impl_terminal_cell_line_queries,
    impl_terminal_color_setters, impl_terminal_content_misc, impl_terminal_debug_snapshots,
    impl_terminal_exports, impl_terminal_file_transfer, impl_terminal_kitty_file_media,
    impl_terminal_progress_notifications, impl_terminal_query_getters, impl_terminal_recording,
    impl_terminal_resize_pixels, impl_terminal_screenshot_methods, impl_terminal_search_select,
    impl_terminal_simple_getters, impl_terminal_sixel_graphics, impl_terminal_state_setters,
    impl_terminal_static_helpers,
};
