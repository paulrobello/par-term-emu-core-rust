# API Reference

Complete Python API documentation for par-term-emu-core-rust.

## Table of Contents

- [Terminal Class](#terminal-class)
  - [Core Methods](#core-methods)
  - [Terminal State](#terminal-state)
  - [Cursor Control](#cursor-control)
  - [Keyboard Protocol](#keyboard-protocol-kitty)
  - [Clipboard Operations](#clipboard-operations-osc-52)
  - [Clipboard History](#clipboard-history)
  - [Scrollback Buffer](#scrollback-buffer)
  - [Cell Inspection](#cell-inspection)
  - [Terminal Modes](#terminal-modes)
  - [VT Conformance Level](#vt-conformance-level)
  - [Bell Volume Control](#bell-volume-control-vt520)
  - [Scrolling and Margins](#scrolling-and-margins)
  - [Tab Stops](#tab-stops)
  - [Colors and Appearance](#colors-and-appearance)
  - [Theme Colors](#theme-colors)
  - [Text Rendering Options](#text-rendering-options)
  - [Shell Integration](#shell-integration-osc-133--osc-7)
  - [Paste Operations](#paste-operations)
  - [Focus Events](#focus-events)
  - [Terminal Responses](#terminal-responses)
  - [Notifications](#notifications-osc-9777)
  - [Graphics](#graphics)
  - [Snapshots](#snapshots)
  - [Testing](#testing)
  - [Export Functions](#export-functions)
  - [Screenshots](#screenshots)
  - [Session Recording](#session-recording)
  - [Advanced Search and Regex](#advanced-search-and-regex)
  - [Mouse Tracking and Events](#mouse-tracking-and-events)
  - [Bookmarks](#bookmarks)
  - [Triggers & Automation](#triggers--automation)
  - [Shell Integration Extended](#shell-integration-extended)
  - [Semantic Zones](#semantic-zones)
  - [Semantic Snapshot](#semantic-snapshot)
  - [Clipboard Extended](#clipboard-extended)
  - [Graphics Extended](#graphics-extended)
  - [File Transfer](#file-transfer)
  - [Rendering and Damage Tracking](#rendering-and-damage-tracking)
  - [Performance and Benchmarking](#performance-and-benchmarking)
  - [Tmux Control Mode](#tmux-control-mode)
  - [Session Management](#session-management)
  - [Advanced Text Operations](#advanced-text-operations)
  - [Testing and Compliance](#testing-and-compliance)
  - [Unicode Normalization](#unicode-normalization)
  - [Character Width Configuration](#character-width-configuration)
  - [Progress Bar (OSC 9;4)](#progress-bar-osc-94)
  - [Utility Methods](#utility-methods)
  - [Debug and Snapshot Methods](#debug-and-snapshot-methods)
  - [Text Extraction and Selection](#text-extraction-and-selection)
  - [Content Search](#content-search)
  - [Buffer Statistics](#buffer-statistics)
  - [Static Utility Methods](#static-utility-methods)
  - [Color Conversion Methods](#color-conversion-methods)
  - [Observer API](#observer-api)
- [Observer Convenience Functions](#observer-convenience-functions)
- [PtyTerminal Class](#ptyterminal-class)
  - [PTY-Specific Methods](#pty-specific-methods)
  - [Process Management](#process-management)
  - [I/O Operations](#io-operations)
  - [Update Tracking](#update-tracking)
  - [Appearance Settings](#appearance-settings-pty-specific)
  - [Macro Playback](#macro-playback-pty-specific)
  - [Coprocess Management](#coprocess-management)
  - [Context Manager Support](#context-manager-support)
- [Color Utilities](#color-utilities)
- [Data Classes](#data-classes)
  - [Attributes](#attributes)
  - [ShellIntegration](#shellintegration)
  - [Graphic](#graphic)
  - [ImagePlacement](#imageplacement)
  - [ImageDimension](#imagedimension)
  - [ScreenSnapshot](#screensnapshot)
  - [Notification](#notification)
  - [NotificationConfig](#notificationconfig)
  - [NotificationEvent](#notificationevent)
  - [RecordingSession](#recordingsession)
  - [RecordingEvent](#recordingevent)
  - [Selection](#selection)
  - [ClipboardEntry](#clipboardentry)
  - [ScrollbackStats](#scrollbackstats)
  - [Macro](#macro)
  - [MacroEvent](#macroevent)
  - [BenchmarkResult](#benchmarkresult)
  - [BenchmarkSuite](#benchmarksuite)
  - [ComplianceTest](#compliancetest)
  - [ComplianceReport](#compliancereport)
  - [CommandExecution](#commandexecution)
  - [CwdChange](#cwdchange)
  - [DamageRegion](#damageregion)
  - [DetectedItem](#detecteditem)
  - [EscapeSequenceProfile](#escapesequenceprofile)
  - [FrameTiming](#frametiming)
  - [ImageProtocol](#imageprotocol)
  - [ImageFormat](#imageformat)
  - [InlineImage](#inlineimage)
  - [JoinedLines](#joinedlines)
  - [LineDiff](#linediff)
  - [MouseEncoding](#mouseencoding)
  - [MouseEvent](#mouseevent)
  - [MousePosition](#mouseposition)
  - [ScreenshotConfig](#screenshotconfig)
  - [PerformanceMetrics](#performancemetrics)
  - [ProfilingData](#profilingdata)
  - [RegexMatch](#regexmatch)
  - [RenderingHint](#renderinghint)
  - [ShellIntegrationStats](#shellintegrationstats)
  - [SnapshotDiff](#snapshotdiff)
  - [TmuxNotification](#tmuxnotification)
  - [Trigger](#trigger)
  - [TriggerAction](#triggeraction)
  - [TriggerMatch](#triggermatch)
  - [NormalizationForm](#normalizationform)
  - [UnicodeVersion](#unicodeversion)
  - [AmbiguousWidth](#ambiguouswidth)
  - [WidthConfig](#widthconfig)
  - [ProgressBar](#progressbar)
  - [CoprocessConfig](#coprocessconfig)
  - [ColorHSL](#colorhsl)
  - [ColorHSV](#colorhsv)
  - [ColorPalette](#colorpalette)
  - [Bookmark](#bookmark)
  - [ClipboardHistoryEntry](#clipboardhistoryentry)
  - [ClipboardSyncEvent](#clipboardsyncevent)
  - [SearchMatch](#searchmatch)
- [Enumerations](#enumerations)
  - [CursorStyle](#cursorstyle)
  - [UnderlineStyle](#underlinestyle)
  - [ProgressState](#progressstate)
  - [SelectionMode](#selectionmode)
  - [Named Progress Bars (OSC 934)](#named-progress-bars-osc-934)
- [StreamingServer Class](#streamingserver-class)
- [StreamingConfig Class](#streamingconfig-class)
- [Streaming Functions](#streaming-functions)
  - [encode_server_message](#encode_server_message)
  - [decode_server_message](#decode_server_message)
  - [encode_client_message](#encode_client_message)
  - [decode_client_message](#decode_client_message)
- [Instant Replay](#instant-replay)
  - [Snapshot Capture (Rust)](#snapshot-capture-rust)
  - [SnapshotManager](#snapshotmanager)
  - [ReplaySession](#replaysession)
  - [Python Binding](#instant-replay-python-binding)
- [C-Compatible FFI](#c-compatible-ffi)
- [See Also](#see-also)

## Terminal Class

A grid is at most 65535 cells per side and 4,000,000 cells in total; larger sizes raise `ValueError`.

The main terminal emulator class for processing ANSI sequences.

### Constructor

```python
Terminal(cols: int, rows: int, scrollback: int = 10000)
```

Create a new terminal with specified dimensions.

**Parameters:**
- `cols`: Number of columns (width)
- `rows`: Number of rows (height)
- `scrollback`: Maximum number of scrollback lines (default: 10000)

### Core Methods

#### Input Processing
- `process(data: bytes)`: Process byte data (can contain ANSI sequences)
- `process_str(text: str)`: Process a string (convenience method)

#### Terminal State
- `content() -> str`: Get terminal content as a string
- `size() -> tuple[int, int]`: Get terminal dimensions (cols, rows)
- `resize(cols: int, rows: int)`: Resize the terminal. Only the visible screen is reflowed — scrollback lines keep the width they scrolled off at (renderers pad short history lines). All cell attributes are preserved. The alternate screen (if active) is never reflowed — each row is truncated or padded in place instead, matching xterm/tmux behavior, since full-screen apps redraw the alt screen themselves on resize. A shorter screen keeps the cursor's line: rows below the cursor go first, then rows leave from the top, into scrollback on the primary screen and nowhere on the alternate one. The cursor follows its text through the reflow: after a width change it sits on the same column of the same logical line, or on the first row when the reflow pushed its own row into the scrollback, so a shell that redraws its prompt after the resize rewrites the prompt's row and no other.
- `reset()`: Reset terminal to default state (RIS). Clears screen/scrollback/cursor/SGR/modes/graphics/title and marks every row dirty, but embedder configuration survives: security policy (`accept_osc7`, `disable_insecure_sequences`, `max_osc_data_length`), file-media and clipboard policy and limits, graphics limits, answerback string, theme colors (OSC 4 palette drift resets to the configured palette), unicode config, observers, event subscriptions, triggers, macros, notification config, badge format, active recordings, tmux control flags, pixel dimensions, and profiling (ARC-058)
- `title() -> str`: Get terminal title
- `set_title(title: str)`: Set terminal title programmatically
- `window_position() -> tuple[int, int]`: Get the host-supplied window position in pixels `(x, y)`; defaults to `(0, 0)` if never set
- `set_window_position(x: int, y: int)`: Set the host-supplied window position (GUI hosts call this on window move) so `CSI 13 t` / `CSI 13 ; 2 t` XTWINOPS queries report the real on-screen position instead of the origin default; `x`/`y` may be negative on multi-monitor setups, but negative values are clamped to 0 in the `CSI 13 t` reply since CSI parameters are unsigned
- `window_iconified() -> bool`: Get the host-supplied iconified/minimized state; defaults to `False` if never set
- `set_window_iconified(iconified: bool)`: Set the host-supplied iconified/minimized state (GUI hosts call this on minimize/restore) so `CSI 11 t` XTWINOPS queries report the real state instead of always reporting non-iconified

#### Badge Format (OSC 1337 SetBadgeFormat)
- `badge_format() -> str | None`: Get current badge format template
- `set_badge_format(format: str | None)`: Set badge format template with `\(variable)` placeholders
- `clear_badge_format()`: Clear badge format
- `evaluate_badge() -> str | None`: Evaluate badge format with session variables (the text is cut at 4096 bytes, at a character boundary)
- `get_badge_session_variable(name: str) -> str | None`: Get a session variable by name
- `set_badge_session_variable(name: str, value: str)`: Set a custom session variable
- `get_badge_session_variables() -> dict[str, str]`: Get all session variables

**Built-in Variables:** `hostname`, `username`, `path`, `job`, `last_command`, `profile_name`, `tty`, `columns`, `rows`, `bell_count`, `selection`, `tmux_pane_title`, `session_name`, `title`

**Example:**
```python
term.set_badge_format(r"\(env)::\(branch)")
term.set_badge_session_variable("env", "prod")
term.set_badge_session_variable("branch", "main")
badge = term.evaluate_badge()  # "prod::main"
```

> **Note:** Built-in variable names are resolved from live terminal state and cannot be overridden via `set_badge_session_variable` — a custom variable stored under a built-in name is shadowed by the built-in. Use names outside the built-in list for custom values.

#### User Variables (OSC 1337 SetUserVar)
- `get_user_var(name: str) -> str | None`: Get a user variable
- `get_user_vars() -> dict[str, str]`: Get all user variables as a dictionary

User variables are set automatically when the terminal processes `OSC 1337 ; SetUserVar=<name>=<base64_value> ST` sequences from shell integration scripts. A trigger's `set_variable` action sets them too, under the same limits (256 variables, 1 MiB). They are also accessible as badge session variables.

**Example:**
```python
# After shell sends SetUserVar sequences:
host = term.get_user_var("hostname")  # "server1"
user = term.get_user_var("username")  # "alice"
all_vars = term.get_user_vars()  # {"hostname": "server1", "username": "alice"}
```

#### Cursor Control
- `cursor_position() -> tuple[int, int]`: Get cursor position (col, row)
- `cursor_visible() -> bool`: Check if cursor is visible
- `cursor_style() -> CursorStyle`: Get cursor style (block, underline, bar)
- `cursor_color() -> tuple[int, int, int]`: Get cursor color (RGB)
- `set_cursor_style(style: CursorStyle)`: Set cursor style
- `set_cursor_color(r: int, g: int, b: int)`: Set cursor color (RGB)
- `query_cursor_color()`: Query cursor color (response in drain_responses())

#### Keyboard Protocol (Kitty)
- `keyboard_flags() -> int`: Get current Kitty Keyboard Protocol flags
- `set_keyboard_flags(flags: int, mode: int = 1)`: Set flags (mode: 1=replace, 2=add to the current flags, 3=report without changing, in `drain_responses()`; any other value replaces). Pass `flags=0` to disable
- `query_keyboard_flags()`: Query keyboard flags (response in drain_responses())
- `push_keyboard_flags(flags: int)`: Push flags to stack and set new flags
- `pop_keyboard_flags(count: int = 1)`: Pop flags from stack (0 pops one); a pop that finds the stack empty resets the flags to 0

These calls, `set_cursor_style()` and the colour queries change or read the terminal directly; nothing is fed to the parser, so output the program has half written is not disturbed. On `PtyTerminal` the answers to these queries are never typed into the child: `drain_responses()` returns them (at most 64 KiB kept; an answer that does not fit is dropped).

Each screen has its own keyboard flags and a stack of 4096 entries (a further push drops the oldest). Leaving the alternate screen drops its flags and brings back the main screen's.

#### modifyOtherKeys (XTerm Extension)
- `modify_other_keys_mode() -> int`: Get current mode (0=disabled, 1=special keys, 2=all keys)
- `set_modify_other_keys_mode(mode: int)`: Set mode directly (values > 2 clamped to 2)

**Sequences:**
- `CSI > 4 ; mode m` - Set mode via escape sequence
- `CSI ? 4 m` - Query mode (response: `CSI > 4 ; mode m` in drain_responses())

**Note:** Mode resets to 0 on terminal reset and when exiting alternate screen.

#### Key Encoding
- `encode_key(key: int, modifiers: int, codepoint: int = 0, left_option: int = 2, right_option: int = 2) -> bytes`: Encode a key event into the bytes a terminal application expects, honoring the terminal's negotiated input state (application cursor keys, kitty flags, modifyOtherKeys mode). `key` is a `TERM_KEY_*`-style value (1 = character key; functional codes 9 Tab, 13 Enter, 27 Escape, 127 Backspace, 57428..57435 arrows/Home/End, 57376..57387 F1..F12). `modifiers` bits: shift=1, alt=2, ctrl=4, super=8, hyper=16, meta=32, alt_right=64 (side info selecting `right_option`). `codepoint` is the typed form for plain text, the base form when ctrl/alt drive the encoding. Option-key modes: 0 normal (passthrough), 1 meta (8th bit on ASCII bases), 2 esc (ESC prefix). Both sides default to 2 (esc), the same default as C `ptec_terminal_encode_key` and Rust `KeyEncodeOptions::default()`. Kitty flag 1 or flag 8 (which implies flag 1) selects the Kitty encoding. With flag 8 clear, unmodified Enter, Tab and Backspace send CR, TAB and DEL as in the legacy encoding, and Escape and modified forms use `CSI u`. With flag 8 they send `CSI 13 u`, `CSI 9 u` and `CSI 127 u`; plain text keys are still sent as text, which differs from the protocol. Empty bytes mean the key has no encoding. Alt sends an ESC prefix on Escape, Enter, Tab and Backspace unless the Option mode is Normal. In the legacy encoding, Ctrl+2 sends NUL, Ctrl+3..Ctrl+7 send `0x1b`..`0x1f`, Ctrl+8 sends `0x7f` and Ctrl+/ sends `0x1f`, as xterm does; Ctrl+?, the other digits and Ctrl+Shift on these keys send the character. In the legacy encoding, Alt+Shift on an ASCII letter sends the capital; for digits and punctuation pass the shifted character, or Shift is lost.

```python
term = Terminal(80, 24)
term.encode_key(1, 4, ord("c"))  # b'\x03'  (Ctrl+C)
term.encode_key(57430, 0, 0)  # b'\x1b[A' (Up arrow)
term.encode_key(1, 2, ord("f"))  # b'\x1bf' (Alt+f, esc default)
term.encode_key(1, 2, ord("f"), left_option=0)  # b'f' (normal passthrough)
```

**Note:** Byte-identical to the C FFI's `ptec_terminal_encode_key_ex` and par-term's encoder (ENH-028), so a Python frontend sends the same bytes as the desktop app.

A `PtyTerminal` has neither `encode_key` nor `mouse_encoding` as a method. Two module functions read its terminal and give the same results; neither writes to the PTY:

- `pty_encode_key(terminal: PtyTerminal, key: int, modifiers: int, codepoint: int = 0, left_option: int = 2, right_option: int = 2) -> bytes`: `encode_key` under the modes the child program has set. Send the result with `terminal.write()`
- `pty_mouse_encoding(terminal: PtyTerminal) -> MouseEncoding`: the mouse report encoding the child program selected

```python
pty.write(pty_encode_key(pty, 57430, 0))  # Up: ESC[A, or ESC O A after CSI ? 1 h
```

#### Clipboard Operations (OSC 52)
- `clipboard() -> str | None`: Get clipboard content
- `set_clipboard(content: str | None)`: Set clipboard content programmatically
- `set_clipboard_with_slot(content: str, slot: str | None = None)`: Set clipboard content for specific slot
- `get_clipboard_from_slot(slot: str | None = None) -> str | None`: Get clipboard content from specific slot
- `allow_clipboard_read() -> bool`: Check if clipboard read is allowed
- `set_allow_clipboard_read(allow: bool)`: Set clipboard read permission (security flag)
- `allow_clipboard_write() -> bool`: Check if OSC 52 clipboard writes are allowed (default `True`)
- `set_allow_clipboard_write(allow: bool)`: Set clipboard write permission (security flag); `False` makes OSC 52 writes and the streaming server's clipboard set request no-ops so untrusted output cannot set the clipboard. Survives RIS
- `set_max_clipboard_sync_events(max: int)`: Limit clipboard event history
- `get_max_clipboard_sync_events() -> int`: Get clipboard event limit
- `set_max_clipboard_event_bytes(max_bytes: int)`: Truncate large clipboard payloads
- `get_max_clipboard_event_bytes() -> int`: Get clipboard payload size limit

#### Clipboard History
- `add_to_clipboard_history(slot: str, content: str, label: str | None = None)`: Add entry to clipboard history
- `get_clipboard_history(slot: str) -> list[ClipboardEntry]`: Get clipboard history for slot
- `get_latest_clipboard(slot: str) -> ClipboardEntry | None`: Get most recent clipboard entry for slot
- `clear_clipboard_history(slot: str)`: Clear history for specific slot
- `clear_all_clipboard_history()`: Clear all clipboard history
- `search_clipboard_history(query: str, slot: str | None = None) -> list[ClipboardEntry]`: Search clipboard history for entries containing `query` (case-sensitive substring match; searches all slots if `slot` is None)

The same family is available as a feature-scoped facade, [TerminalClipboard](#terminalclipboard) (ARC-002). New code should prefer the facade; the flat methods stay for compatibility.

#### Scrollback Buffer
- `scrollback() -> list[str]`: Get scrollback buffer as list of strings
- `scrollback_len() -> int`: Get number of scrollback lines
- `scrollback_line(index: int) -> list[tuple[char, tuple[int, int, int], tuple[int, int, int], Attributes]] | None`: Get specific scrollback line with full cell data (index 0 = oldest)
- `get_scrollback_usage() -> tuple[int, int]`: Get scrollback usage (used_lines, max_capacity)

#### Cell Inspection
- `get_line(row: int) -> str | None`: Get a specific line of the screen in use (the alternate screen while it is shown)
- `get_line_cells(row: int) -> list | None`: Get cells for a specific line with full metadata
- `get_char(col: int, row: int) -> str | None`: Get character at position
- `get_fg_color(col: int, row: int) -> tuple[int, int, int] | None`: Get foreground color (RGB)
- `get_bg_color(col: int, row: int) -> tuple[int, int, int] | None`: Get background color (RGB)
- `get_underline_color(col: int, row: int) -> tuple[int, int, int] | None`: Get underline color (RGB)
- `get_attributes(col: int, row: int) -> Attributes | None`: Get text attributes and cell border masks
- `get_hyperlink(col: int, row: int) -> str | None`: Get hyperlink URL at position (OSC 8)
- `is_line_wrapped(row: int) -> bool`: True when the row soft-wraps, that is, continues on the next row

#### Terminal Modes
- `is_alt_screen_active() -> bool`: Check if alternate screen buffer is active
- `bracketed_paste() -> bool`: Check if bracketed paste mode is enabled
- `set_bracketed_paste(enabled: bool)`: Enable/disable bracketed paste mode (wraps pasted content with ESC[200~/ESC[201~)
- `focus_tracking() -> bool`: Check if focus tracking mode is enabled
- `set_focus_tracking(enabled: bool)`: Enable/disable focus tracking mode (reports ESC[I / ESC[O focus events)
- `mouse_mode() -> str`: Get current mouse tracking mode
- `insert_mode() -> bool`: Check if insert mode is enabled
- `line_feed_new_line_mode() -> bool`: Check if line feed/new line mode is enabled
- `synchronized_updates() -> bool`: Check if synchronized updates mode is enabled (DEC 2026)
- `auto_wrap_mode() -> bool`: Check if auto-wrap mode is enabled
- `origin_mode() -> bool`: Check if origin mode (DECOM) is enabled
- `application_cursor() -> bool`: Check if application cursor key mode is enabled
- `application_keypad() -> bool`: Check if application keypad mode (DECPAM/DECPNM) is enabled

#### VT Conformance Level
- `conformance_level() -> int`: Get current conformance level (1-5 for VT100-VT520)
- `conformance_level_name() -> str`: Get conformance level name ("VT100", "VT220", etc.)
- `set_conformance_level(level: int, c1_mode: int = 2)`: Set conformance level (1-5 or 61-65). Sets the configured baseline that RIS (`ESC c`) restores; a program's DECSCL changes the live level only until the next RIS. `c1_mode` is accepted but ignored

#### Bell Volume Control (VT520)
- `warning_bell_volume() -> int`: Get warning bell volume (0-8)
- `set_warning_bell_volume(volume: int)`: Set warning bell volume (0=off, 1-8=volume levels). Sets the configured baseline that RIS (`ESC c`) restores; a program's DECSWBV changes the live volume only until the next RIS
- `margin_bell_volume() -> int`: Get margin bell volume (0-8)
- `set_margin_bell_volume(volume: int)`: Set margin bell volume (0=off, 1-8=volume levels). Sets the configured baseline that RIS (`ESC c`) restores; a program's DECSMBV changes the live volume only until the next RIS

#### Scrolling and Margins
- `scroll_region() -> tuple[int, int]`: Get vertical scroll region (top, bottom)
- `left_right_margins() -> tuple[int, int] | None`: Get horizontal margins if set

#### Tab Stops
- `get_tab_stops() -> list[int]`: Get column positions of all tab stops
- `set_tab_stop(col: int)`: Set a tab stop at the specified column
- `clear_tab_stop(col: int)`: Clear a tab stop at the specified column
- `clear_all_tab_stops()`: Clear all tab stops

#### Colors and Appearance
- `default_fg() -> tuple[int, int, int]`: Get default foreground color
- `default_bg() -> tuple[int, int, int]`: Get default background color
- `set_default_fg(r: int, g: int, b: int)`: Set default foreground color
- `set_default_bg(r: int, g: int, b: int)`: Set default background color
- `query_default_fg()`: Query default foreground color (response in drain_responses())
- `query_default_bg()`: Query default background color (response in drain_responses())
- `get_ansi_color(index: int) -> tuple[int, int, int] | None`: Get ANSI palette color (0-255)
- `get_ansi_palette() -> list[tuple[int, int, int]]`: Get all 16 ANSI colors (indices 0-15)
- `set_ansi_palette_color(index: int, r: int, g: int, b: int)`: Set ANSI palette color (index 0-15; other values raise `ValueError`)

#### Theme Colors
- `link_color() -> tuple[int, int, int]`: Get hyperlink color (OSC 8)
- `set_link_color(r: int, g: int, b: int)`: Set hyperlink color
- `bold_color() -> tuple[int, int, int]`: Get bold text color
- `set_bold_color(r: int, g: int, b: int)`: Set bold text color
- `cursor_guide_color() -> tuple[int, int, int]`: Get cursor guide/column color
- `set_cursor_guide_color(r: int, g: int, b: int)`: Set cursor guide color
- `badge_color() -> tuple[int, int, int]`: Get badge/notification color
- `set_badge_color(r: int, g: int, b: int)`: Set badge color
- `match_color() -> tuple[int, int, int]`: Get search match highlight color
- `set_match_color(r: int, g: int, b: int)`: Set search match color
- `selection_bg_color() -> tuple[int, int, int]`: Get selection background color
- `set_selection_bg_color(r: int, g: int, b: int)`: Set selection background color
- `selection_fg_color() -> tuple[int, int, int]`: Get selection foreground/text color
- `set_selection_fg_color(r: int, g: int, b: int)`: Set selection foreground color

#### Text Rendering Options
- `use_bold_color() -> bool`: Check if custom bold color is used instead of bright ANSI variant
- `set_use_bold_color(use_bold: bool)`: Enable/disable custom bold color
- `use_underline_color() -> bool`: Check if custom underline color is enabled
- `set_use_underline_color(use_underline: bool)`: Enable/disable custom underline color
- `bold_brightening() -> bool`: Check if bold text with colors 0-7 is brightened to 8-15
- `set_bold_brightening(enabled: bool)`: Enable/disable bold brightening (legacy behavior)
- `faint_text_alpha() -> float`: Get alpha multiplier for SGR 2 (dim/faint) text (0.0-1.0, default 0.5)
- `set_faint_text_alpha(alpha: float)`: Set alpha multiplier for dim text (clamped to 0.0-1.0; NaN is ignored and keeps the current value)

#### Shell Integration (OSC 133 & OSC 7)
- `current_directory() -> str | None`: Get current working directory (OSC 7)
- `accept_osc7() -> bool`: Check if OSC 7 (CWD) is accepted
- `set_accept_osc7(accept: bool)`: Set whether to accept OSC 7 sequences
- `shell_integration_state() -> ShellIntegration`: Get shell integration state
- `record_cwd_change(new_cwd: str, hostname: str | None = None, username: str | None = None)`: Manually record a CWD change (updates history + session variables; `hostname`/`username` default to `None` for localhost / when unknown)
- `disable_insecure_sequences() -> bool`: Check if insecure sequences are disabled
- `set_disable_insecure_sequences(disable: bool)`: Disable insecure/dangerous sequences: OSC 8/9/52/99/777, color changes, Sixel, and OSC 1337 inline images, file transfers and upload requests (see [SECURITY.md](SECURITY.md#insecure-sequence-filter)). Enabling it ends an open multipart transfer as failed
- `answerback_string() -> str | None`: Get the configured ENQ answerback payload (None if disabled)
- `set_answerback_string(answerback: str | None)`: Configure ENQ answerback string (None disables; default)
- `max_osc_data_length() -> int`: Current cap, in bytes, on a single OSC sequence's payload (memory-exhaustion guard; default 1 MiB, `DEFAULT_MAX_OSC_DATA_LENGTH`). Enforced incrementally — payload bytes past the cap are never fed to the parser and the sequence is dropped whole at dispatch. See [CONFIG_REFERENCE.md](CONFIG_REFERENCE.md) → Core Security Settings
- `set_max_osc_data_length(max: int)`: Raise/lower the OSC payload cap. Raise it if you push larger inline images (iTerm2 OSC 1337 / Kitty base64 in OSC); lower it for tighter memory bounds

#### Paste Operations
- `get_paste_start() -> bytes`: Get the bracketed paste start sequence (empty when bracketed paste is off)
- `get_paste_end() -> bytes`: Get the bracketed paste end sequence (empty when bracketed paste is off)
- `paste(content: str)`: Simulate bracketed paste. This feeds the emulator, not a program, and leaves the content as it is (see `PtyTerminal.paste` under [I/O Operations](#io-operations))

#### Focus Events
- `get_focus_in_event() -> bytes`: Get focus-in event sequence
- `get_focus_out_event() -> bytes`: Get focus-out event sequence

#### Terminal Responses
- `drain_responses() -> bytes`: Drain all pending terminal responses (DA, DSR, etc.). Replies generated by processed output are capped at 64 KiB (`MAX_RESPONSE_BYTES`) pending between drains; replies generated past the cap are dropped. Bytes the host pushes itself (uploads) are never dropped. On `PtyTerminal` the answers to the host's own queries (`query_*()`, a keyboard flag report) come first, and uploads go to the PTY instead.
- `has_pending_responses() -> bool`: Check if responses are pending

**Device Queries:**
- **Primary DA** (`CSI c` / `CSI 0 c`): Responds with `CSI ? {id} ; 1 ; 4 ; 6 ; 9 ; 15 ; 22 ; 52 c` where `{id}` is the conformance level identifier (1=VT100, 62=VT220, 63=VT320, 64=VT420, 65=VT520). Parameter 52 advertises OSC 52 clipboard support.
- **Secondary DA** (`CSI > c` / `CSI > 0 c`): Responds with `CSI > 82 ; 10000 ; 0 c` (82 = 'P' for par-term-emu).
- **XTVERSION** (`CSI > q`): Responds with `DCS > | par-term(version) ST` where `version` is the library version string.

#### Notifications (OSC 9/777)
- `drain_notifications() -> list[tuple[str, str]]`: Drain notifications (title, message)
- `take_notifications() -> list[tuple[str, str]]`: Take notifications (title, message). Alias of `drain_notifications()`; clears the notification queue after retrieval
- `take_notifications_detailed() -> list[Notification]`: Take pending notifications as `Notification` objects, exposing the Kitty OSC 99 `id`, `urgency`, and `actions` metadata. Non-breaking companion to `take_notifications()`/`drain_notifications()`, which are unchanged and still return `(title, message)` tuples. For OSC 9/777 notifications, `id` is `None`, `urgency` is `"normal"`, and `actions` is empty. Available on both `Terminal` and `PtyTerminal`.
- `has_notifications() -> bool`: Check if notifications are pending
- `set_max_notifications(max: int)`: Limit OSC 9/777 notification backlog
- `get_max_notifications() -> int`: Get notification buffer limit
- `get_notification_config() -> NotificationConfig`: Get current notification configuration
- `set_notification_config(config: NotificationConfig)`: Apply notification configuration
- `trigger_notification(trigger: str, alert: str, message: str | None)`: Manually trigger notification
- `register_custom_trigger(id: int, message: str)`: Register custom notification trigger
- `trigger_custom_notification(id: int, alert: str)`: Trigger custom notification
- `get_notification_events() -> list[NotificationEvent]`: Get notification events
- `mark_notification_delivered(index: int)`: Mark notification as delivered
- `clear_notification_events()`: Clear notification events
- `update_activity()`: Update activity tracking
- `check_silence()`: Check if silence threshold exceeded
- `check_activity()`: Queue an Activity event when `update_activity` was called since the last check (rate-limited by `activity_threshold`)
- `handle_bell_notification()`: Triggers configured bell alerts

#### Graphics
Multi-protocol graphics support: Sixel (DCS), iTerm2 Inline Images (OSC 1337), and Kitty Graphics Protocol (APC G).

- `resize_pixels(cols: int, rows: int, pixel_width: int, pixel_height: int)`: Resize terminal (cols/rows) and set the pixel dimensions of the text area in one call
- `graphics() -> list[Graphic]`: Get the graphics of the active screen (primary or alternate)
- `graphics_count() -> int`: Get the count of graphics on the active screen
- `graphics_at_row(row: int) -> list[Graphic]`: Get the active screen's graphics at a specific row
- `clear_graphics()`: Clear all graphics
- `export_graphics_json() -> str`: Export graphics as JSON for session persistence: placements, scrollback graphics, stored Kitty images (placed or not), virtual placements and animations, with base64-encoded pixel data. A pixel buffer that several of them share is written once
- `import_graphics_json(json: str) -> int`: Import graphics from a JSON string, within the store's limits. It first clears the existing graphics, stored images, animations and virtual placements, and returns the number of placements and scrollback graphics in the store at the end. Raises `RuntimeError` for invalid data, such as a zero cell size, and then changes nothing

**Supported Protocols:**
- **Sixel** (DCS): VT340 bitmap graphics via `DCS Pq ... ST`
- **iTerm2** (OSC 1337): Inline images via `OSC 1337 ; File=... ST`
- **Kitty** (APC G): Advanced graphics protocol with image reuse, animation, zlib compression (`o=z`), and Unicode placeholders

**Unicode Placeholders** (Kitty Protocol):
- The program prints U+10EEEE placeholder cells for a virtual placement (`U=1`); the terminal inserts none
- Metadata encoded in cell colors (image_id in foreground, placement_id in underline)
- Frontend detects placeholders and renders corresponding virtual placement
- Enables inline image display within text flow
- See `crates/par-term-emu-core/src/graphics/placeholder.rs` for encoding details

#### Snapshots
- `create_snapshot() -> ScreenSnapshot`: Create atomic snapshot of current screen state
- `flush_synchronized_updates()`: Flush synchronized updates buffer (DEC 2026)

#### Testing
- `simulate_mouse_event(button: int, col: int, row: int, pressed: bool) -> bytes`: Simulate a mouse event and return the generated escape sequence bytes. `button` is a numeric code (0=left, 1=middle, 2=right).

#### Export Functions
- `export_text() -> str`: Export entire buffer as plain text without styling
- `export_styled() -> str`: Export entire buffer with ANSI styling
- `export_html(include_styles: bool = True) -> str`: Export the current screen as HTML with colors and attributes, and OSC 8 `http`, `https` and `mailto` links as anchors (full document or content only)
- `export_scrollback(format: str = "plain", max_lines: int | None = None) -> str`: Export scrollback buffer. Format can be "plain", "html", or "ansi" ("ansi" preserves SGR colors/attributes per run). Raises `ValueError` for any other format. Lines are newest-first (the line directly above the screen leads). `max_lines` is a tail limit: it keeps the newest `max_lines` scrollback rows, so the result is a prefix of the full export (its first `max_lines` rows; "ansi" joins soft-wrapped rows into one line, head row first, so it can hold fewer lines, and a cut inside a wrapped line keeps only that line's newest rows). If max_lines is None, exports all scrollback.

#### Screenshots
- `screenshot(format="png", font_path=None, font_size=14.0, include_scrollback=False, padding=10, quality=90, render_cursor=False, cursor_color=None, sixel_mode="halfblocks", scrollback_offset=0, link_color=None, bold_color=None, use_bold_color=None, bold_brightening=None, background_color=None, faint_text_alpha=None, minimum_contrast=0.5) -> bytes`: Take screenshot and return image bytes
  - `use_bold_color`, `bold_brightening` and `faint_text_alpha` left as `None` take the terminal's setting.
  - Limits (otherwise `ValueError`): font size 1-512, padding up to 4096, and 100 million pixels for raster formats.
- `screenshot_to_file(path, format=None, font_path=None, font_size=14.0, include_scrollback=False, padding=10, quality=90, render_cursor=False, cursor_color=None, sixel_mode="halfblocks", scrollback_offset=0, link_color=None, bold_color=None, use_bold_color=None, bold_brightening=None, background_color=None, faint_text_alpha=None, minimum_contrast=0.5)`: Take screenshot and save to file
- `screenshot_config(config: ScreenshotConfig, scrollback_offset: int = 0) -> bytes`: Take a screenshot using a reusable `ScreenshotConfig` instead of repeating 16+ keyword args on every call (QA-005). Available on both `Terminal` and `PtyTerminal`.
- `screenshot_to_file_config(path: str, config: ScreenshotConfig, scrollback_offset: int = 0)`: Take a screenshot to a file using a reusable `ScreenshotConfig`. Available on both `Terminal` and `PtyTerminal`.

**Supported Formats:** PNG, JPEG, BMP, SVG (vector). HTML output is not a screenshot format — use `export_html()` for HTML export.

**`include_scrollback`:** the history is drawn above the view, oldest line first, and the image grows with it. With `scrollback_offset` the history ends where the view starts, and no images or cursor are drawn. The alternate screen has no history. History lines wider than the screen are clipped, and an image cut by a scroll region and later scrolled to the top row can be placed too high.

**Image stacking:** images are stacked by their z-index (Kitty `z=`; other images count as 0), equal ones in the order of arrival, and a negative z-index draws an image over the cell backgrounds and under the text. Unlike Kitty, equal z-indexes are not ordered by image id, and a z-index below -1,073,741,824 is still drawn over the cell backgrounds.

**Default colors:** a cell with the default background is drawn in `background_color`, or else in the terminal's default background (OSC 11, `set_default_bg`), and default text takes the default foreground (OSC 10, `set_default_fg`). As in the screen readback, a cell is default by value: `Named(Black)` background (so SGR 40 follows the theme) or `Named(White)` foreground, or the current default. The ANSI palette set by the terminal is not applied.

**Size limits:** an image of more than 100,000,000 pixels is refused (for SVG, when history is included), and JPEG also refuses a side over 65,535 pixels.

**SVG:** draws cell backgrounds and reverse video, and omits concealed text. It does not draw images, the cursor or cell borders, and uses the cell colors with bold brightening, the link color and the bold color, without the contrast or P3 adjustments. Faint text has the opacity `faint_text_alpha`. Underline, strikethrough and overline are drawn, on blanks too; every underline style is a straight line in the text color, and underline colors are not used.

**Example:**
```python
cfg = ScreenshotConfig(format="png", font_size=16.0, render_cursor=True)
data = term.screenshot_config(cfg, scrollback_offset=0)
term.screenshot_to_file_config("out.png", cfg)
```

See [ScreenshotConfig](#screenshotconfig) for the full list of constructor fields.

#### Session Recording
- `start_recording(title: str | None)`: Start recording session
- `stop_recording() -> RecordingSession | None`: Stop recording and return session
- `is_recording() -> bool`: Check if recording is active
- `get_recording_session() -> RecordingSession | None`: Get current session info
- `record_output(data: bytes)`: Record output event
- `record_input(data: bytes)`: Record input event
- `record_marker(label: str)`: Add marker/bookmark
- `record_resize(cols: int, rows: int)`: Record resize event
- `export_asciicast(session: RecordingSession | None = None) -> str`: Export to asciicast v2 format. Resize events are written as `"COLSxROWS"` and markers are exported
- `export_asciicast_v3(session: RecordingSession | None = None) -> str`: Export to asciicast v3 format — nested `term` header, relative per-event intervals, `"COLSxROWS"` resize data, and a `g` graphics event per graphic in the store (live placements plus scrollback promotions) carrying protocol, geometry, position, and base64 RGBA pixels
- `export_json(session: RecordingSession | None = None) -> str`: Export to JSON format

### Advanced Search and Regex

- `regex_search(pattern: str, case_insensitive: bool = False, multiline: bool = True, include_scrollback: bool = True, max_matches: int = 0, reverse: bool = False) -> list[RegexMatch]`: Search terminal content using regex pattern. `max_matches=0` means unlimited. Raises `ValueError` for an invalid regex pattern. The pattern runs on whole logical lines, so a match can cross a soft wrap, and `^` and `$` mean the ends of a logical line, not of each row. A match belongs to the row it starts in: that row decides its order and whether `include_scrollback` admits it. A line's unused cells are not text, so `$` matches behind the last printed character (triggers likewise); blanks the program printed stay, except default blanks at the end of a history line.
- `get_regex_matches() -> list[RegexMatch]`: Get current regex matches
- `clear_regex_matches()`: Clear regex match highlighting
- `next_regex_match(from_row: int, from_col: int)`: Find the next regex match from a position
- `prev_regex_match(from_row: int, from_col: int)`: Find the previous regex match from a position
- `get_current_regex_pattern() -> str | None`: Get active regex pattern

### Mouse Tracking and Events

- `mouse_encoding() -> MouseEncoding`: Get current mouse encoding mode
- `set_mouse_encoding(encoding: MouseEncoding)`: Set mouse encoding (Default, Utf8, Sgr, Urxvt)
- `get_mouse_events(count: int | None = None) -> list[MouseEvent]`: Get the most recent recorded mouse events
- `get_mouse_positions(count: int | None = None) -> list[MousePosition]`: Get the most recent mouse position history
- `get_last_mouse_position() -> MousePosition | None`: Get most recent mouse position
- `clear_mouse_history()`: Clear mouse event history
- `set_max_mouse_history(max: int)`: Set maximum mouse events to track
- `record_mouse_event(event_type: str, button: str, col: int, row: int, pixel_x: int | None, pixel_y: int | None, modifiers: int, timestamp: int)`: Record a mouse event. `event_type` must be one of `"press"`, `"release"`, `"move"`, `"drag"`, `"scrollup"`, `"scrolldown"`; `button` must be one of `"left"`, `"middle"`, `"right"`, `"none"`. Raises `ValueError` for an invalid `event_type` or `button` string.
- `get_max_mouse_history() -> int`: Get the maximum number of mouse events/positions retained

### Bookmarks

- `add_bookmark(row: int, label: str | None = None) -> int`: Add bookmark at row with optional label and return its id
- `remove_bookmark(id: int)`: Remove bookmark by ID (returns `True` if found)
- `get_bookmarks() -> list[Bookmark]`: Get all bookmarks. A bookmark moves with its line: its row goes negative when the line scrolls into the scrollback, and it is removed when a scroll or line edit discards the line. A resize and scrolls inside left/right margins do not move it.
- `clear_bookmarks()`: Remove all bookmarks

### Triggers & Automation

Register regex patterns to automatically match terminal output and execute actions.

#### Trigger Management

- `add_trigger(name: str, pattern: str, actions: list[TriggerAction]) -> int`: Register a trigger with a regex pattern and actions. Returns trigger ID. Raises `ValueError` for invalid regex or action types.
- `remove_trigger(trigger_id: int) -> bool`: Remove a trigger by ID. Returns `True` if found and removed.
- `set_trigger_enabled(trigger_id: int, enabled: bool) -> bool`: Enable or disable a trigger. Returns `True` if trigger exists.
- `list_triggers() -> list[Trigger]`: List all registered triggers.
- `get_trigger(trigger_id: int) -> Trigger | None`: Get trigger by ID, or `None` if not found.

#### Trigger Scanning & Matches

- `process_trigger_scans()`: Scan dirty rows for trigger matches. In Python, triggers belong to `Terminal`: `PtyTerminal` has no trigger methods, so call this after `process()`. It covers the rows still on screen: rows that scrolled off during `process()` were already scanned as they left, with their actions run and their matches queued for `poll_trigger_matches()`, even if this is never called.
- `poll_trigger_matches() -> list[TriggerMatch]`: Get and clear pending trigger matches.
- `poll_action_results() -> list[dict]`: Get and clear pending frontend action results (Notify, MarkLine, RunCommand, PlaySound, SendText, SplitPane). Each dict always contains a `"type"` key; `"split_pane"` dicts include `trigger_id`, `direction` (`"horizontal"`/`"vertical"`), `focus_new_pane`, `target` (`"active"`/`"source"`), and optionally `source_pane_id`.

#### Trigger Highlights

- `get_trigger_highlights() -> list[tuple]`: Get active highlight overlays as `(row, col_start, col_end, fg, bg)` tuples. Expired highlights are filtered. `row` is a screen row that moves with its line; the highlight is dropped when the line leaves the screen. Only the highlights of the screen shown are returned; blanking the alternate screen (1047, 1049) drops its highlights, mode 47 keeps them. A highlight ends when its text is erased or replaced.
- `clear_trigger_highlights()`: Remove all trigger highlight overlays.

#### Action Types

Actions are created using `TriggerAction(action_type, params)`:

| Action Type | Parameters | Description |
|-------------|-----------|-------------|
| `"highlight"` | `bg_r`, `bg_g`, `bg_b`, `fg_r`, `fg_g`, `fg_b`, `duration_ms` | Highlight matched text with colors |
| `"notify"` | `title`, `message` | Emit notification event for frontend (supports `$1`, `$2` capture substitution) |
| `"mark_line"` | `label`, `color` (r,g,b string) | Emit mark event for frontend (with optional color) |
| `"set_variable"` | `name`, `value` | Set a user variable (supports capture substitution), under the `SetUserVar` limits of 256 variables and 1 MiB; an empty name is skipped, and a change raises `user_var_changed` |
| `"run_command"` | `command`, `args` (comma-separated) | Emit command event for frontend |
| `"play_sound"` | `sound_id`, `volume` | Emit sound event for frontend |
| `"send_text"` | `text`, `delay_ms` | Emit text input event for frontend |
| `"split_pane"` | `direction` (`"horizontal"`/`"vertical"`), `focus_new_pane` (`"true"`/`"false"`), `target` (`"active"`/`"source"`), `command_type` (`"send_text"`/`"initial_command"`, optional), `command_text` (optional), `command_delay_ms` (optional), `command_args` (comma-separated, optional) | Emit split-pane event for frontend |
| `"stop"` | *(none)* | Stop processing remaining actions |

In a substitution `$0` is the whole match, and `$n` takes the longest run of digits that names a group (`$10` is group 10 if there is one, else group 1 then `0`). A `$` that names no group stays, and captured text is inserted as it is.

### Shell Integration Extended

Extended shell integration features beyond basic OSC 133:

- `get_command_history() -> list[CommandExecution]`: Get command execution history
- `clear_command_history()`: Clear command history
- `set_max_command_history(max: int)`: Set command history limit
- `start_command_execution(command: str)`: Mark start of command execution
- `end_command_execution(exit_code: int)`: Mark end of command with exit code (also captures the output zone's row range if an Output zone exists)
- `get_current_command() -> CommandExecution | None`: Get currently executing command
- `get_command_output(index: int) -> str | None`: Extract output text for a completed command by index (0 = most recent). Returns `None` if index is out of bounds or output has been evicted from scrollback
- `get_command_outputs() -> list[dict]`: Get all commands with extractable output text. Returns list of dicts with keys `command`, `cwd`, `exit_code`, `output`. Commands whose output has been evicted from scrollback are excluded
- `get_shell_integration_stats() -> ShellIntegrationStats`: Get shell integration statistics
- `get_cwd_changes() -> list[CwdChange]`: Get working directory change history (includes hostname/username)
- `clear_cwd_history()`: Clear CWD history
- `set_max_cwd_history(max: int)`: Set CWD history limit
- `record_cwd_change(new_cwd: str, hostname: str | None = None, username: str | None = None)`: Record working directory change (same method as documented under Shell Integration)
- `poll_events() -> list[dict]`: Returns `cwd_changed` events (`old_cwd`, `new_cwd`, `hostname`, `username`, `timestamp`) and `user_var_changed` events (`name`, `value`, `old_value` (optional)) when a user variable is set or changed, by OSC 1337 SetUserVar or a trigger's `set_variable` action. Shell integration events include the `cursor_line` field on both `poll_events()` and `poll_subscribed_events()`
- `poll_shell_integration_events() -> list[dict]`: Drain only shell integration events (keeping other events queued). Returns dicts with `event_type`, `command`, `exit_code`, `timestamp`, `cursor_line`. The `cursor_line` is the absolute cursor line (`scrollback_len + cursor_row`) captured at the exact moment each OSC 133 marker was parsed

### Semantic Zones

Semantic buffer zoning powered by OSC 133 FinalTerm shell integration markers. Zones partition the scrollback buffer into typed regions (prompt, command, output) that can be queried individually.

#### Zone Query Methods

- `get_zones() -> list[dict]`: Returns all semantic zones as a list of dictionaries. Each dict contains:
  - `zone_type` (str): `"prompt"`, `"command"`, or `"output"`
  - `abs_row_start` (int): Absolute row where zone starts
  - `abs_row_end` (int): Absolute row where zone ends (inclusive)
  - `command` (str | None): Command text (present for command and output zones)
  - `exit_code` (int | None): Exit code (present after the command finishes, on its output zone, or on its command zone when no `OSC 133;C` opened one)
  - `timestamp` (int | None): Unix milliseconds when zone was created

- `get_zone_at(abs_row: int) -> dict | None`: Returns the zone containing the given absolute row, or `None` if no zone covers that row. The returned dict has the same fields as `get_zones()`.

- `get_zone_text(abs_row: int) -> str | None`: Extracts text content from the zone containing the given absolute row. Returns `None` if no zone covers that row. Text is extracted from the grid rows spanned by the zone.

**Notes:**
- Absolute rows of zones, `zone_opened`/`zone_closed`/`zone_scrolled_out` events and `CommandExecution.output_start_row`/`output_end_row` count the lines since the start. The screen's first row is the number of lines scrolled so far, and the oldest stored line is that number minus `scrollback_len()`. Once the history has dropped a line, a row is no longer a buffer index: subtract the oldest stored row to get one. Clearing the scrollback (`CSI 3 J`) starts the count again at the screen's first row: zones and command output rows above it are dropped, and those on the screen are renumbered. `cursor_line` of shell integration events stays a buffer index (`scrollback_len + cursor_row`).
- `CSI 2 J` removes the zones of the screen and keeps those of the history. A zone that crosses into the screen ends on the newest history line.
- Rust hosts map a zone row to a retained line with `Grid::oldest_row()`: index `abs_row - oldest_row()` counts the history first (`Grid::scrollback_line`), then the screen (`Grid::row`). It also holds with no scrollback, where `total_lines_scrolled()` stays 0.
- Zones are only created on the primary screen buffer; alternate screen (e.g., vim, less) does not generate zones.
- Zones are automatically evicted when their rows scroll out of the scrollback buffer.
- A prompt redrawn on the same row keeps its Prompt and Command zone and sends no new zone events.
- An output zone ends on the last row the command wrote. When the cursor is at column 0 at `OSC 133;D`, that row is the one above the cursor, where the next prompt goes. Output without a last newline, and a command that printed nothing, share one row with the prompt, because a zone never ends before it starts.
- Zones move with their lines when a program inserts, deletes or scrolls lines on the primary screen. A zone whose lines are all deleted raises `zone_scrolled_out`.
- Zones are cleared on terminal reset.

**Example:**
```python
from par_term_emu_core_rust import Terminal

term = Terminal(80, 24)

# Simulate a shell integration cycle:
# OSC 133;A (prompt start), OSC 133;B (command start),
# OSC 133;C (command executed), OSC 133;D;0 (command finished, exit code 0)
term.process_str("\x1b]133;A\x07")
term.process_str("$ ")
term.process_str("\x1b]133;B\x07")
term.process_str("ls -la")
term.process_str("\x1b]133;C\x07")
term.process_str("\r\nfile1.txt\r\nfile2.txt\r\n")
term.process_str("\x1b]133;D;0\x07")

zones = term.get_zones()
# [
#   {"zone_type": "prompt", "abs_row_start": 0, "abs_row_end": 0, ...},
#   {"zone_type": "command", "abs_row_start": 0, "abs_row_end": 0, ...},
#   {"zone_type": "output", "abs_row_start": 0, "abs_row_end": 2, ...},
# ]

# Query a specific row
zone = term.get_zone_at(0)  # Returns the zone covering row 0

# Extract text from a zone
text = term.get_zone_text(1)  # Text from the output zone
```

### Semantic Snapshot

Structured terminal state extraction for AI/LLM consumption and external tooling. Returns a point-in-time view of terminal content, zones, commands, and metadata.

#### `get_semantic_snapshot(scope="visible", max_commands=10) -> dict`

Returns a structured snapshot as a Python dict.

**Args:**
- `scope` (`str`): Controls how much history is included:
  - `"visible"`: Only the visible screen (no scrollback, no command history)
  - `"recent"`: Last N commands with output + visible screen
  - `"full"`: Entire scrollback + all command/zone history
- `max_commands` (`int`): For `"recent"` scope, max commands to include (default: 10)

**Returns:** dict with keys:
- `timestamp` (`int`): Unix epoch milliseconds when snapshot was taken
- `cols`, `rows` (`int`): Terminal dimensions
- `title` (`str`): Terminal title (from OSC 0/2)
- `cursor_col`, `cursor_row` (`int`): Cursor position (0-indexed)
- `alt_screen_active` (`bool`): Whether alternate screen buffer is active
- `visible_text` (`str`): Plain text of visible screen
- `scrollback_text` (`str | None`): Scrollback text, oldest line first, with wrapped lines joined (`"full"` scope only)
- `zones` (`list[dict]`): Semantic zones with `id`, `zone_type`, `abs_row_start`, `abs_row_end`, `text`, `command`, `exit_code`, `timestamp`. When overlapping zones cover more than four times the buffer (scrollback plus screen rows), the oldest have an empty `text`
- `commands` (`list[dict]`): Command history with `command`, `cwd`, `start_time`, `end_time`, `exit_code`, `duration_ms`, `success`, `output`
- `cwd`, `hostname`, `username` (`str | None`): Current environment context
- `cwd_history` (`list[dict]`): CWD change records
- `scrollback_lines`, `total_zones`, `total_commands` (`int`): Summary counts

#### `get_semantic_snapshot_json(scope="visible", max_commands=10) -> str`

Returns the same snapshot data as a JSON string. More efficient when forwarding data as a string (e.g., to an LLM API).

**Example:**
```python
term = Terminal(80, 24)
term.process(b"Hello, World!\r\n")

# Get as Python dict
snap = term.get_semantic_snapshot(scope="visible")
print(snap["cols"])  # 80
print(snap["visible_text"])  # Contains "Hello, World!"

# Get as JSON string (more efficient for API forwarding)
json_str = term.get_semantic_snapshot_json(scope="recent", max_commands=5)

# Full snapshot with all history
full = term.get_semantic_snapshot(scope="full")
for cmd in full.get("commands", []):
    print(f"{cmd['command']} -> exit {cmd.get('exit_code')}")
```

### Clipboard Extended

Advanced clipboard features beyond basic OSC 52:

- `get_clipboard_sync_events() -> list[ClipboardSyncEvent]`: Get clipboard synchronization events
- `clear_clipboard_sync_events()`: Clear clipboard sync event log
- `set_max_clipboard_sync_history(max: int)`: Set clipboard sync history limit
- `get_clipboard_sync_history(target: str) -> list[ClipboardHistoryEntry]`: Get clipboard sync history for a target (`"clipboard"`, `"primary"`, `"secondary"`, or `"cutbuffer0"`, case-insensitive)
- `record_clipboard_sync(target: str, operation: str, content: str | None, is_remote: bool)`: Record a clipboard synchronization event (e.g. `record_clipboard_sync("clipboard", "set", "hello", False)`)

### TerminalClipboard

Feature-scoped facade over the clipboard family (ARC-002). `TerminalClipboard(term)` delegates every call to the terminal it wraps — `TerminalClipboard(term).history("clipboard")` is `term.get_clipboard_history("clipboard")`:

- `add(slot: str, content: str, label: str | None = None)`: Add entry to the slot's clipboard history (raises `ValueError` for an unrecognized slot name)
- `history(slot: str) -> list[ClipboardEntry]`: Get the slot's history, oldest-first
- `latest(slot: str) -> ClipboardEntry | None`: Get the most recent entry for the slot
- `clear(slot: str | None = None)`: Clear history for one slot, or all slots when `slot` is None
- `set(content: str, slot: str | None = None)`: Set clipboard content, writing it to the slot's history
- `get(slot: str | None = None) -> str | None`: Get the slot's current clipboard content
- `search(query: str, slot: str | None = None) -> list[ClipboardEntry]`: Search history for entries containing `query` (case-sensitive substring; all slots when `slot` is None)
- `terminal`: Property — the wrapped `Terminal` (the same object passed to the constructor)

### Graphics Extended

Additional graphics management beyond basic display:

- `add_inline_image(image: InlineImage)`: Add inline image (iTerm2 protocol)
- `get_image_by_id(id: str) -> InlineImage | None`: Get image by ID
- `get_images_at(col: int, row: int) -> list[InlineImage]`: Get images at a position
- `get_all_images() -> list[InlineImage]`: Get all images in terminal
- `delete_image(id: str) -> bool`: Delete image by ID; returns `True` if an image with that ID was found and deleted

Image IDs are strings. A programmatically added `InlineImage` keeps the `id` it was constructed with — one built with `id=None` cannot be addressed by `get_image_by_id`/`delete_image` (enumerate with `get_all_images()` instead); images received via OSC 1337 carry parser-assigned ids.
- `clear_images()`: Clear all inline images
- `set_max_inline_images(max: int)`: Set maximum inline image count
- `set_allow_file_media(mode: str)`: Control whether Kitty graphics may load payloads from files (`t=f`/`t=t`): `"off"`, `"temp_only"` (default — only `*tty-graphics-protocol*` files inside an allowed temp root, deleted after decoding), or `"all"` (unrestricted `t=f` reads). Raises `ValueError` on any other name
- `get_allow_file_media() -> str`: Get the current Kitty file-media mode (`"off"`, `"temp_only"`, or `"all"`)
- `get_sixel_limits() -> tuple[int, int]`: Get Sixel size limits (width, height)
- `set_sixel_limits(max_width: int, max_height: int, max_repeat: int)`: Set Sixel size limits and max attribute repeat count
- `get_sixel_graphics_limit() -> int`: Get the maximum number of graphics (every protocol, not only Sixel) retained per screen, primary and alternate each
- `set_sixel_graphics_limit(max_graphics: int)`: Set the maximum number of graphics (every protocol) retained per screen; lowering it drops the oldest graphics of a screen that holds more
- `get_sixel_stats() -> dict[str, int]`: Get Sixel statistics
- `get_dropped_sixel_graphics() -> int`: Get count of graphics dropped due to limits (Sixel and Kitty share the store and this counter)

### File Transfer

General-purpose file transfer support via OSC 1337 `File=` protocol with `inline=0`. Supports both host-to-terminal downloads and terminal-to-host uploads (`RequestUpload`).

#### Query Methods

- `get_active_transfers() -> list[dict]`: Get all currently active (in-progress) file transfers. Each dict contains:
  - `id` (`int`): Unique transfer identifier
  - `direction` (`str`): `"download"` or `"upload"`
  - `filename` (`str | None`): Original filename if provided
  - `status` (`str`): Current status (`"pending"`, `"in_progress"`, `"completed"`, `"failed"`, `"cancelled"`)
  - `bytes_transferred` (`int`): Bytes received so far
  - `total_bytes` (`int | None`): Expected total size if known
- `get_completed_transfers() -> list[dict]`: Get completed transfers (without data bytes). Same dict keys as `get_active_transfers()`.
- `get_transfer(transfer_id: int) -> dict | None`: Get a specific transfer by ID. Returns `None` if not found.

#### Retrieve and Consume

- The terminal always keeps the newest 32 finished transfers, whatever their size. It keeps older ones too while there are at most 2048 in all and their data, file names and parameters total at most 16 MiB. Past that it discards the oldest without an event, and `take_completed_transfer` returns `None` for them. Take each file after the call that completed it.
- `take_completed_transfer(transfer_id: int) -> dict | None`: Remove a completed transfer from the buffer and return it with the raw file data. Returns `None` if not found. The returned dict includes all keys from `get_active_transfers()` plus:
  - `data` (`bytes`): The raw decoded file content

> **Warning:** `filename` comes from the program that wrote the sequence, including a program on a remote host, and is returned unchanged. It can be an absolute path, contain `..` components, or contain control bytes. Never open it as a path or print it raw. Choose the destination yourself.

#### Control Methods

- `cancel_file_transfer(transfer_id: int) -> bool`: Cancel an active transfer. Returns `True` if the transfer was found and cancelled.
- `send_upload_data(data: bytes) -> None`: Send file data in response to an `upload_requested` event: `ok\n`, the base64-encoded data and `\n\n`. `PtyTerminal` writes it to the PTY, as `write()` does, and raises like it before a spawn. `Terminal` puts it in `drain_responses()`.
- `cancel_upload() -> None`: Cancel a pending upload request with the abort byte (0x03). `PtyTerminal` writes it to the PTY, `Terminal` puts it in `drain_responses()`.

#### Configuration

- `set_max_transfer_size(max_bytes: int) -> None`: Set the maximum allowed file transfer size in bytes. Transfers exceeding this limit will fail with a `file_transfer_failed` event.
- `get_max_transfer_size() -> int`: Get the current maximum transfer size limit.

#### Observer Events

File transfer events are delivered through the [Observer API](#observer-api). Subscribe using `kinds` filter or receive all events.

| Event Type | Dict Keys | Description |
|-----------|-----------|-------------|
| `file_transfer_started` | `id`, `direction`, `filename`, `total_bytes` | A file download or upload has begun |
| `file_transfer_progress` | `id`, `bytes_transferred`, `total_bytes` | Progress update during multipart transfer |
| `file_transfer_completed` | `id`, `filename`, `size` | Transfer finished successfully |
| `file_transfer_failed` | `id`, `reason` | Transfer failed (decode error, size exceeded, cancelled) |
| `upload_requested` | `format` | Host requested a file upload (e.g., `"tgz"`) |
| `inline_image_dropped` | `reason` | An OSC 1337 `File=`/`MultipartFile=`/`FilePart=` sequence was dropped (malformed input, limit rejection, or decode failure) — the visible diagnostic that distinguishes a dropped image from a sequence never sent |
| `output_budget_exceeded` | `store`, `bytes` | The unified untrusted-output memory budget (ENH-062) refused, evicted, or would have been exceeded by an allocation: `store` is `"graphics"`, `"multipart"`, or `"file_transfer"`, `bytes` is the allocation involved. Per-store events keep firing alongside |

#### Download Example

```python
from par_term_emu_core_rust import Terminal

term = Terminal(80, 24)


def on_transfer(event: dict) -> None:
    if event["type"] == "file_transfer_completed":
        transfer = term.take_completed_transfer(event["id"])
        if transfer:
            # A local name: transfer["filename"] is untrusted program output.
            path = f"download-{event['id']}.bin"
            with open(path, "wb") as f:
                f.write(transfer["data"])
            print(f"Saved {path} ({len(transfer['data'])} bytes)")


obs_id = term.add_observer(
    on_transfer,
    kinds=[
        "file_transfer_started",
        "file_transfer_progress",
        "file_transfer_completed",
        "file_transfer_failed",
    ],
)

# Process incoming OSC 1337 File= data with inline=0
# term.process(file_transfer_data)

term.remove_observer(obs_id)
```

#### Upload Example

```python
from par_term_emu_core_rust import Terminal

term = Terminal(80, 24)


def on_upload_request(event: dict) -> None:
    if event["type"] == "upload_requested":
        # Read file and send data
        with open("archive.tgz", "rb") as f:
            term.send_upload_data(f.read())
        # Or cancel: term.cancel_upload()


obs_id = term.add_observer(on_upload_request, kinds=["upload_requested"])
```

### Rendering and Damage Tracking

For optimized rendering in frontends:

- `add_damage_region(left: int, top: int, right: int, bottom: int)`: Mark region as damaged/needing redraw (`left`/`top` inclusive, `right`/`bottom` exclusive, 0-indexed)
- `get_damage_regions() -> list[DamageRegion]`: Get all damaged regions
- `clear_damage_regions()`: Clear damage tracking
- `merge_damage_regions()`: Merge overlapping damage regions
- `get_dirty_rows() -> list[int]`: Get rows that need redrawing
- `get_dirty_region() -> tuple[int, int, int, int] | None`: Bounding box of the dirty rows as `(first_row, 0, last_row, last_col)`, all inclusive
- `mark_row_dirty(row: int)`: Mark specific row as dirty
- `mark_clean()`: Mark all content as clean (advances the default consumer used by `get_dirty_rows`)
- `damage_generation() -> int`: Get the current damage generation; independent consumers remember this value and pass it to `dirty_rows_since` so one consumer's `mark_clean` cannot hide damage from another
- `dirty_rows_since(gen: int) -> list[int]`: Get rows changed since the given generation (from an earlier `damage_generation()` call); a screen switch reports every row of the newly visible grid
- `add_rendering_hint(left: int, top: int, right: int, bottom: int, layer: str, animation: str, priority: str)`: Add a rendering optimization hint for a damaged rectangle — `layer` one of `"background"`, `"normal"`, `"overlay"`, `"cursor"`; `animation` one of `"none"`, `"smoothscroll"`, `"fade"`, `"cursorblink"`; `priority` one of `"low"`, `"normal"`, `"high"`, `"critical"` (all case-insensitive)
- `get_rendering_hints(sort_by_priority: bool = False) -> list[RenderingHint]`: Get rendering hints, optionally sorted by priority (high to low)
- `clear_rendering_hints()`: Clear rendering hints

### Performance and Benchmarking

Performance measurement and optimization tools:

The benchmarks leave this terminal unchanged. Profiling data and performance metrics are supplied by the host through the `record_*` methods: `process()` does not fill them.

- `benchmark_rendering(iterations: int) -> BenchmarkResult`: Benchmark rendering performance
- `benchmark_parsing(text: str, iterations: int) -> BenchmarkResult`: Benchmark ANSI parsing performance
- `benchmark_grid_ops(iterations: int) -> BenchmarkResult`: Benchmark grid operations
- `run_benchmark_suite(suite_name: str) -> BenchmarkSuite`: Run comprehensive benchmark suite
- `enable_profiling()`: Enable performance profiling
- `disable_profiling()`: Disable performance profiling
- `is_profiling_enabled() -> bool`: Check if profiling is active
- `get_profiling_data() -> ProfilingData | None`: Get profiling data (`None` while profiling is disabled)
- `reset_profiling_data()`: Reset profiling counters
- `get_performance_metrics() -> PerformanceMetrics`: Get performance metrics
- `reset_performance_metrics()`: Reset performance metrics
- `get_frame_timings(count: int | None = None) -> list[FrameTiming]`: Get frame timing history (most recent `count` entries, or all if None)
- `get_fps() -> float`: Get current FPS
- `get_average_frame_time() -> int`: Get average frame time in microseconds
- `record_frame_timing(processing_us: int, cells_updated: int, bytes_processed: int)`: Record frame timing
- `record_escape_sequence(category: str, time_us: int)`: Record escape sequence processing time for profiling
- `record_allocation(bytes: int)`: Record memory allocation for profiling
- `update_peak_memory(current_bytes: int)`: Update peak memory tracking

### Tmux Control Mode

Terminal multiplexer integration:

- `set_tmux_control_mode(enabled: bool)`: Enable/disable tmux control mode parsing (also enables auto-detect). With auto-detection on, control mode ends at tmux's `%exit` line outside a reply block: what follows is printed to the screen again, and a later `tmux -CC` switches the mode back on
- `is_tmux_control_mode() -> bool`: Check if tmux control mode is active
- `set_tmux_auto_detect(enabled: bool)`: Enable/disable auto-detection of tmux control mode (auto-switches when `%begin` is seen)
- `is_tmux_auto_detect() -> bool`: Check if auto-detection is enabled
- `drain_tmux_notifications() -> list[TmuxNotification]`: Get and clear tmux notifications
- `get_tmux_notifications() -> list[TmuxNotification]`: Get tmux notifications without clearing
- `has_tmux_notifications() -> bool`: Check if tmux notifications are pending
- `clear_tmux_notifications()`: Clear tmux notification queue

### Session Management

Save and restore terminal state:

- `set_remote_session_id(session_id: str | None)`: Set remote session identifier
- `remote_session_id() -> str | None`: Get remote session identifier

> The pane/window session-state API (`PaneState`, `SessionState`, `WindowLayout` and the `*_pane_state` / `serialize_session` / `deserialize_session` / `create_session_state` / `create_window_layout` methods) was removed in 0.50.0 — see the [0.50.0 changelog entry](../CHANGELOG.md#0500---2026-09-23) for the rationale and the `replay_snapshot` replacement.

### Advanced Text Operations

Extended text manipulation beyond basic extraction:

- `get_paragraph_at(row: int) -> str`: Extract the paragraph containing a row (consecutive non-empty lines); an empty row, or a row outside the screen, gives an empty string
- `get_logical_lines() -> list[str]`: Get all logical lines (respecting wrapping, each string is a joined logical line)
- `join_wrapped_lines(start_row: int) -> JoinedLines | None`: Join wrapped lines from start position (returns None if row is out of bounds)
- `is_line_start(row: int) -> bool`: Check if row is start of logical line
- `get_line_context(row: int, context_before: int, context_after: int) -> list[str]`: Get lines with context

### Testing and Compliance

VT compliance testing:

- `test_compliance(level: str) -> ComplianceReport`: Run VT compliance tests for a level (`"vt52"`, `"vt100"`, `"vt220"`, `"vt320"`, `"vt420"`, `"vt520"`, or `"xterm"`)
- `format_compliance_report(report: ComplianceReport) -> str`: Format compliance report for display

### Unicode Normalization

- `normalization_form() -> NormalizationForm`: Get the current Unicode normalization form (default: Disabled — cells store the code points the program wrote, so captures are faithful transcripts)
- `set_normalization_form(form: NormalizationForm)`: Set the Unicode normalization form for text stored in cells

**Normalization forms:**
- `NormalizationForm.Disabled` - No normalization (default): store text verbatim as received from PTY
- `NormalizationForm.NFC` - Canonical Composition: composes base + combining into precomposed form
- `NormalizationForm.NFD` - Canonical Decomposition: decomposes precomposed into base + combining marks
- `NormalizationForm.NFKC` - Compatibility Composition: NFC + replaces compatibility characters
- `NormalizationForm.NFKD` - Compatibility Decomposition: NFD + replaces compatibility characters

### Character Width Configuration

Controls how character widths are calculated, particularly for East Asian Ambiguous characters and Unicode version-specific width tables. See [WidthConfig](#widthconfig), [UnicodeVersion](#unicodeversion), and [AmbiguousWidth](#ambiguouswidth).

- `width_config() -> WidthConfig`: Get the current width configuration
- `set_width_config(config: WidthConfig)`: Set the full width configuration (Unicode version + ambiguous-width treatment)
- `set_ambiguous_width(width: AmbiguousWidth)`: Convenience method to set just the ambiguous-width treatment without changing the Unicode version
- `set_unicode_version(version: UnicodeVersion)`: Convenience method to set just the Unicode version without changing the ambiguous-width treatment
- `char_width(c: str) -> int`: Get the display width of a single character (0, 1, or 2 cells); the module-level `char_width` below adds a `WidthConfig` override

**Module-level width functions** (call on the package, not a Terminal instance):

- `char_width(c: str, config: WidthConfig | None = None) -> int`: Display width of a single character; pass a `WidthConfig` to override the default width rules
- `char_width_cjk(c: str) -> int`: Display width of a single character using CJK rules (East Asian Ambiguous characters count as 2 cells)
- `str_width(s: str, config: WidthConfig | None = None) -> int`: Display width of a string; pass a `WidthConfig` to override the default width rules
- `str_width_cjk(s: str) -> int`: Display width of a string using CJK rules
- `is_east_asian_ambiguous(c: str) -> bool`: Whether a character is East Asian Ambiguous (width depends on locale/context)

**Module-level cell border functions** (call on the package with a `Terminal`, not a `PtyTerminal`, which owns its terminal privately and hands out no handle):

- `set_cell_borders(terminal: Terminal, enabled: bool, features: str | None = None) -> None`: Choose whether `DCS 1 + b cell-border` commands in the byte stream are applied, and what the capability query advertises. Off (the default) the commands are discarded and the masks on `Attributes` read 0. `features` is the spec's comma-separated list of names (`pen`, `rect`, `half`, `center`, `palette`, `priority`, `style`, `round`, `outside`, `radius`); giving it also enables the protocol, and omitting it stores borders without ever answering the query, which is what a mirror that does not own the PTY must do. Raises `ValueError` for an unknown or empty name and leaves the terminal unchanged.
- `cell_border_features(terminal: Terminal) -> str | None`: The feature list `terminal` advertises, in the spec's order, or `None` when it never answers the capability query.

Rust embedders call `Terminal::set_cell_borders` and `Terminal::set_cell_border_features` directly instead.

### Progress Bar (OSC 9;4)

Single active progress bar state, separate from the multiple concurrent [Named Progress Bars (OSC 934)](#named-progress-bars-osc-934). A change to it raises no event: read it with `progress_bar()`.

- `progress_state() -> ProgressState`: Get the current progress bar state
- `progress_value() -> int`: Get the current progress percentage (0-100); only meaningful when state is Normal, Warning, or Error
- `set_progress(state: ProgressState, progress: int)`: Manually set the progress bar state and percentage (0-100, clamped if out of range), without receiving an OSC 9;4 sequence
- `clear_progress()`: Clear/hide the progress bar (equivalent to OSC 9;4;0)
- `progress_bar() -> ProgressBar`: Get the current progress bar as a `ProgressBar` object (with `state` and `progress` fields)
- `has_progress() -> bool`: Whether the progress bar is currently active (any state other than Hidden)

### Utility Methods

- `use_alt_screen()`: Switch to alternate screen buffer (programmatic, not via escape codes)
- `use_primary_screen()`: Switch to primary screen buffer (programmatic)
- `poll_events() -> list[dict]`: Drain all pending terminal events. Each dict has a `type` key plus event-specific fields with **native value types**: `int` for numeric fields (rows, cols, ids, timestamps, exit codes, volumes, byte counts), `bool` for flags (`enabled`, `include_scrollback`), `None` for unset optional fields, `str` for text
- `drain_bell_events() -> list[str]`: Drain pending bell events. At most 1,024 (`MAX_BELL_EVENTS`) are retained between drains; past that the oldest bell is dropped, while `bell_count()` still counts every bell.
- `set_event_subscription(kinds: list[str] | None = None)`: Filter which terminal events are returned by `poll_subscribed_events()`. `None` clears the filter, an empty list blocks every event, and an unknown kind raises `ValueError`
- `clear_event_subscription()`: Clear event filter (all events are returned)
- `poll_subscribed_events() -> list[dict]`: Drain events that match subscription filter (same native-typed shape as `poll_events()`)
- `poll_cwd_events() -> list[dict]`: Drain only CWD change events (fields: new_cwd, old_cwd?, hostname?, username?, timestamp — still stringly-typed)
- `poll_shell_integration_events() -> list[dict]`: Drain only shell integration events (fields: event_type, command?, exit_code?, timestamp?, cursor_line?)
- `poll_upload_requests() -> list[str]`: Drain only upload request events, returning format strings from pending `UploadRequested` events
- `poll_screen_cleared_events() -> list[bool]`: Drain pending `ScreenCleared` events. Each `bool` is `True` if the scrollback was cleared (ED 3J, which keeps the visible screen, or a program's full reset `ESC c`, which clears both), `False` for screen-only clears (ED 2J). `CSI 3 J` on the alternate screen clears nothing and raises no event. Use this to invalidate scrollback zone/mark metadata on the frontend. To renumber that metadata instead, read `lines_dropped` and `screen_top_row` from the `screen_cleared` event of `poll_events()` or an observer; both drain the same queue, so poll one of them. The event's `alternate` is `True` when the alternate screen was erased and `False` for the main screen; ED 3J and `ESC c` are the main screen's. Rust hosts have `Terminal::poll_screen_clears()`, which returns all four values.
- `Terminal::clear_primary_scrollback()` (Rust only, with no Python or C binding): the host drops the primary screen's saved lines, also while the alternate screen is shown. It does what `CSI 3 J` does on the primary screen, including the `screen_cleared` event, and leaves both screens' contents and the cursor as they are. A program's `CSI 3 J` on the alternate screen still leaves the primary's history alone, where tmux drops it

**Event types returned by `poll_events()` / `poll_subscribed_events()`:**
`bell`, `title_changed`, `size_changed`, `mode_changed`, `graphics_added`, `hyperlink_added`, `dirty_region` (reserved, never emitted), `cwd_changed`, `trigger_matched`, `user_var_changed`, `progress_bar_changed`, `badge_changed`, `shell_integration`, `zone_opened`, `zone_closed`, `zone_scrolled_out`, `environment_changed`, `remote_host_transition`, `sub_shell_detected`, `file_transfer_started`, `file_transfer_progress`, `file_transfer_completed`, `file_transfer_failed`, `upload_requested`, `screen_cleared`, `inline_image_dropped`, `output_budget_exceeded`, `pointer_shape_changed`

The `user_var_changed` event dict contains: `name`, `value`, and `old_value` (`None` when the variable is first set).
- `update_animations()`: Update animation frames (for blinking cursor, text, etc.)
- `debug_info() -> dict[str, str]`: Get debug information
- `detect_urls() -> list[DetectedItem]`: Detect URLs in the visible screen
- `detect_file_paths() -> list[DetectedItem]`: Detect file paths in the visible screen
- `detect_semantic_items() -> list[DetectedItem]`: Detect semantic items (URLs, paths, emails) in the visible screen

The three `detect_*` methods and `get_url_at` read a soft-wrapped line as one line. `row` and `col` are where an item starts, and `text` can be longer than the rest of that row, so `col + len(text)` is not a column on it. An item that starts in the scrollback and reaches the screen has its whole text at row 0, column 0. A line is followed at most 256 rows back into the scrollback. A line that a program breaks itself (tmux, editors) is not soft-wrapped and stays split.

A URL ends at white space, `<`, `>`, `"`, a backtick, the quote it opened behind or a bracket it did not open, and trailing `. , ; : ! ? '` are left out. An e-mail address loses its surrounding brackets, quotes and punctuation. A file path starts with `/`, `./` or `../` at the start of a word, outside any URL (a bare `src/main.rs` is not detected). It ends at white space, ``: , ; " ' ` < >`` or a closing `)`, `]` or `}` it did not open, and trailing `. ! ?` are left out unless they name a directory (`../..`). A URL inside a URL is part of it, and `ftp://` or `ftps://` directly behind an ASCII letter or digit is no URL. A git hash is exactly 40 hex digits. <!-- doc-path: example -->

- `get_all_hyperlinks() -> list[str]`: Get all OSC 8 hyperlinks in terminal
- `generate_color_palette(r: int, g: int, b: int, mode: str) -> ColorPalette`: Generate a color palette from a base color (e.g. `generate_color_palette(255, 0, 0, "complementary")`)
- `color_distance(r1: int, g1: int, b1: int, r2: int, g2: int, b2: int) -> float`: Calculate color distance (Euclidean RGB; 0.0 = identical, ~441.7 = black vs. white)

### Debug and Snapshot Methods

- `debug_snapshot_buffer() -> str`: Get debug snapshot of buffer state
- `debug_snapshot_grid() -> str`: Get debug snapshot of grid state
- `debug_snapshot_primary() -> str`: Get debug snapshot of primary screen
- `debug_snapshot_alt() -> str`: Get debug snapshot of alternate screen
- `debug_log_snapshot(label: str)`: Log a debug snapshot to console. `label` is a required positional tag identifying the snapshot in the log output.
- `diff_snapshots(old_snapshot: dict, new_snapshot: dict) -> SnapshotDiff`: Compare the visible text of two `get_semantic_snapshot()` dicts, row by row. Blank padded rows that gain content count as modified. Raises `ValueError` if either dict lacks a `visible_text` string.

### Text Extraction and Selection

#### Text Extraction Utilities
- `get_word_at(col: int, row: int, word_chars: str | None = None) -> str | None`: Extract word at cursor (default word_chars: "/-+\\~_.")
- `get_url_at(col: int, row: int) -> str | None`: Detect and extract URL at cursor. A wrapped URL is returned whole from any of its rows. `get_word_at` and `select_word` still stop at the end of the row.
- `get_line_unwrapped(row: int) -> str | None`: Get full logical line following wrapping
- `find_matching_bracket(col: int, row: int) -> tuple[int, int] | None`: Find matching bracket/parenthesis (supports (), [], {}, <>)
- `select_semantic_region(col: int, row: int, delimiters: str) -> str | None`: Extract content between delimiters, or `None` when the position is not inside any. The selection is not changed. Quotes are paired from the left within the row, so a position between two quoted strings is inside neither. An apostrophe between two letters or digits is not a quote. An earlier stray quote in the row shifts the pairing
- `select_word(col: int, row: int, word_chars: str | None = None) -> tuple[tuple[int, int], tuple[int, int]] | None`: Get word boundaries at a position for smart selection. Returns `((start_col, start_row), (end_col, end_row))`, or `None` if not on a word. Distinct from `select_word_at()`, which sets the active selection instead of just returning boundaries.

#### Selection Management
- `set_selection(start: tuple[int, int], end: tuple[int, int], mode: str)`: Set text selection. `start`/`end` are `(col, row)` tuples. Mode: "character", "line", or "block" (required — no default)
- `get_selection() -> Selection | None`: Get current selection
- `get_selected_text() -> str | None`: Get text content of current selection. Character and line selections put no line break inside a soft-wrapped line; a block selection has one line per row
- `clear_selection()`: Clear current selection
- `select_word_at(col: int, row: int)`: Select word at position
- `select_line(row: int)`: Select entire line

#### Rectangle Operations (DECFRA/DECERA)
- `get_rectangle(top: int, left: int, bottom: int, right: int) -> list[list[dict]]`: Get the cells of a rectangle (inclusive bounds) as rows of `{"char", "width"}` dicts, both values strings
- `fill_rectangle(top: int, left: int, bottom: int, right: int, ch: str)`: Fill rectangular region with character, as DECFRA does: wide characters cut by the edges and the soft wraps of the replaced text end. A control character, or a character that is not one column wide under the terminal's width settings, changes nothing
- `erase_rectangle(top: int, left: int, bottom: int, right: int)`: Erase rectangular region, as DECERA does: the cells become default blanks, without the current background color

### Content Search

- `search(query: str, case_sensitive: bool = False) -> list[SearchMatch]`: Search terminal content. `query` is a regular expression — escape metacharacters such as `.` or `(` to match them literally; an invalid pattern raises `RuntimeError`. **Note:** `search()` defaults to case-**insensitive** (`case_sensitive=False`), unlike `find_text()` which defaults to case-**sensitive** (`case_sensitive=True`).
- Searches (`search`, `find_text`, `find_next`, `search_scrollback`) find text that crosses a soft wrap. Each match is reported once, at the row and column where it starts, so `col + length` can pass the end of the row. A match that starts in the scrollback and wraps onto the screen comes from `search_scrollback`, not from the screen searches.
- `find_text(pattern: str, case_sensitive: bool = True) -> list[tuple[int, int]]`: Find all occurrences in visible screen
- `find_next(pattern: str, from_col: int, from_row: int, case_sensitive: bool = True) -> tuple[int, int] | None`: Find next occurrence from position
- `search_scrollback(query: str, case_sensitive: bool = False, max_lines: int | None = None) -> list[SearchMatch]`: Search the scrollback buffer. Returns `SearchMatch` objects with negative `row` indices for scrollback lines (-1 is the newest, just above the screen). `max_lines` searches the newest lines.

### Buffer Statistics

- `get_stats() -> dict[str, int]`: Get terminal statistics (cols, rows, scrollback_lines, total_cells, non_whitespace_lines, graphics_count, estimated_memory_bytes)
- `count_non_whitespace_lines() -> int`: Count lines containing non-whitespace characters
- `get_scrollback_usage() -> tuple[int, int]`: Get scrollback usage (used_lines, max_capacity)
- `scrollback_stats() -> ScrollbackStats`: Get detailed scrollback statistics

### Static Utility Methods

Call these on the class itself (e.g., `Terminal.strip_ansi(text)`):

- `Terminal.strip_ansi(text: str) -> str`: Remove all ANSI escape sequences from text, DCS, SOS, PM and APC strings included. Control characters such as newlines and tabs are kept, and a sequence left unfinished at the end is dropped
- `Terminal.measure_text_width(text: str) -> int`: Measure display width accounting for wide characters and ANSI codes
- `Terminal.parse_color(color_string: str) -> tuple[int, int, int] | None`: Parse color from hex (#RRGGBB), rgb(r,g,b), or name

### Color Conversion Methods

These are **instance methods** (call them on a `Terminal` object, not the class):

- `rgb_to_hsl_color(r: int, g: int, b: int) -> ColorHSL`: Convert RGB to HSL. Channels are 0-255. The returned `ColorHSL` has `h` (degrees 0.0-360.0), `s` and `l` (0.0-1.0).
- `rgb_to_hsv_color(r: int, g: int, b: int) -> ColorHSV`: Convert RGB to HSV. Channels are 0-255. The returned `ColorHSV` has `h` (degrees 0.0-360.0), `s` and `v` (0.0-1.0).
- `hsl_to_rgb_color(h: float, s: float, l: float) -> tuple[int, int, int]`: Convert HSL to RGB. `h` is degrees (0.0-360.0); `s` and `l` are 0.0-1.0. Returns `(r, g, b)` with each channel 0-255.
- `hsv_to_rgb_color(h: float, s: float, v: float) -> tuple[int, int, int]`: Convert HSV to RGB. `h` is degrees (0.0-360.0); `s` and `v` are 0.0-1.0. Returns `(r, g, b)` with each channel 0-255.

```python
term = Terminal(80, 24)
hsl = term.rgb_to_hsl_color(255, 0, 0)  # h=0.0, s=1.0, l=0.5
r, g, b = term.hsv_to_rgb_color(0.0, 1.0, 1.0)  # (255, 0, 0)
```

### Observer API

Push-based event delivery for terminal state changes. Observers receive event dicts as they occur during `process()` calls (and `resize()`, which can scroll zones out), eliminating the need to poll for events.

#### Registration Methods

- `add_observer(callback, kinds=None) -> int`: Register a synchronous observer callback. The callback receives a `dict` for each matching event. Returns a unique observer ID. Raises `TypeError` if `callback` is not callable and `ValueError` for an unknown event kind. Observers can also call the terminal when `flush_synchronized_updates()` delivers the events.
  - `callback` (`Callable[[dict], None]`): Python callable accepting a single dict argument.
  - `kinds` (`list[str] | None`): Optional list of event type strings to filter on. When `None`, all events are delivered.
- `add_async_observer(kinds=None) -> tuple[int, asyncio.Queue]`: Register an async observer backed by an `asyncio.Queue`. Events are pushed via `put_nowait()`. Returns `(observer_id, queue)`.
  - `kinds` (`list[str] | None`): Optional list of event type strings to filter on.
- `remove_observer(observer_id) -> bool`: Remove a previously registered observer. Returns `True` if the observer was found and removed.
  - `observer_id` (`int`): The ID returned by `add_observer()` or `add_async_observer()`.
- `observer_count() -> int`: Get the number of currently registered observers.

#### Event Dict Format

All observer events are delivered as Python dicts with a `"type"` key identifying the event kind. The remaining keys depend on the event type.

**Supported event types:**

`bell`, `title_changed`, `size_changed`, `mode_changed`, `graphics_added`, `hyperlink_added`, `dirty_region` (reserved, never emitted), `cwd_changed`, `trigger_matched`, `user_var_changed`, `progress_bar_changed`, `badge_changed`, `shell_integration`, `zone_opened`, `zone_closed`, `zone_scrolled_out`, `environment_changed`, `remote_host_transition`, `sub_shell_detected`, `file_transfer_started`, `file_transfer_progress`, `file_transfer_completed`, `file_transfer_failed`, `upload_requested`, `screen_cleared`, `inline_image_dropped`, `output_budget_exceeded`, `pointer_shape_changed`

#### Examples

**Synchronous observer:**
```python
from par_term_emu_core_rust import Terminal

term = Terminal(80, 24)


def on_event(event: dict) -> None:
    print(f"Event: {event['type']}")


# Observe all events
obs_id = term.add_observer(on_event)

# Observe specific event types only
obs_id = term.add_observer(on_event, kinds=["bell", "title_changed"])

# Process data — observer callback fires inline
term.process(b"\x07")  # BEL triggers bell event

# Remove when done
term.remove_observer(obs_id)
```

**Async observer with asyncio.Queue:**
```python
import asyncio
from par_term_emu_core_rust import Terminal

term = Terminal(80, 24)
obs_id, queue = term.add_async_observer(kinds=["title_changed"])

term.process(b"\x1b]0;Hello\x07")  # Set title

event = queue.get_nowait()
print(event["type"])  # "title_changed"

term.remove_observer(obs_id)
```

## Observer Convenience Functions

The `par_term_emu_core_rust.observers` module provides convenience wrappers that register observers for common event patterns. All functions return an observer ID for later removal via `terminal.remove_observer()`.

These functions are also available as top-level imports from the package.

- `on_command_complete(terminal, callback) -> int`: Register callback for command completion events. Fires when a shell integration `command_finished` event is received (OSC 133;D). Internally subscribes to `shell_integration` events and filters for `command_finished`.
- `on_zone_change(terminal, callback) -> int`: Register callback for zone lifecycle events. Fires on `zone_opened`, `zone_closed`, and `zone_scrolled_out` events.
- `on_cwd_change(terminal, callback) -> int`: Register callback for working directory changes. Fires when OSC 7 updates the current working directory (`cwd_changed` events). OSC 7 is ignored until `set_accept_osc7(True)`.
- `on_title_change(terminal, callback) -> int`: Register callback for terminal title changes. Fires when OSC 0/2 updates the terminal title or a pop (`CSI 23 t`, OSC 23) restores a different one (`title_changed` events).
- `on_bell(terminal, callback) -> int`: Register callback for bell events. Fires when BEL (0x07) or other bell sequences are processed (`bell` events).

**Example:**
```python
from par_term_emu_core_rust import Terminal, on_bell, on_title_change

term = Terminal(80, 24)

bell_id = on_bell(term, lambda event: print("Bell!"))
title_id = on_title_change(term, lambda event: print(f"Title: {event.get('title')}"))

term.process(b"\x07")  # Prints: Bell!
term.process(b"\x1b]0;My Title\x07")  # Prints: Title: My Title

term.remove_observer(bell_id)
term.remove_observer(title_id)
```

## PtyTerminal Class

Terminal emulator with PTY (pseudo-terminal) support for interactive shell sessions.

### Constructor

```python
PtyTerminal(cols: int, rows: int, scrollback: int = 10000)
```

**Method availability:** `PtyTerminal` is a standalone wrapper around a live PTY session, not a `Terminal` subclass (`PtyTerminal.__mro__` is `(PtyTerminal, object)`). It exposes 166 of `Terminal`'s 389 public methods plus 40 PTY-specific ones (206 public methods in total) — process management, I/O, update tracking, macro playback, coprocesses — documented in this section. See [Method Availability](#method-availability) for the Terminal-only surface it lacks.

### PTY-Specific Methods

#### Process Management
- `spawn(command: str, args: list[str] | None = None, env: dict[str, str] | None = None, cwd: str | None = None)`: Spawn a command with arguments. `env` and `cwd` apply to this spawn only. Without `cwd` the program starts in the `HOME` of its environment (`USERPROFILE` on Windows), not in the directory of this process, and on Unix a `HOME` that is not a directory makes the spawn fail. A command with a slash, such as `sub/tool`, is a path relative to that directory and is never searched in `PATH`. A `cwd` that is missing or is not a directory makes the spawn fail. It also fails for a missing or non-executable `#!` interpreter and for oversized arguments; other exec failures can still show only as the child's exit
- `spawn_shell(env: dict[str, str] | None = None, cwd: str | None = None)`: Spawn a shell (auto-detected from environment; defaults to /bin/bash on Unix, cmd.exe on Windows). Without `cwd` it starts in `HOME` (`USERPROFILE` on Windows), as `spawn` does
- `child_pid() -> int | None`: Return the PID of the spawned child process. `None` before spawn, and after `try_wait()`/`wait()`/`kill()` has observed the exit: the PID is released and may belong to another process
- `is_running() -> bool`: Check if the child process is still running
- `wait() -> int | None`: Wait for child process to exit and return exit code. A child killed by a signal reports the negated signal number (`-9` for `SIGKILL`). Other threads can use the terminal while it waits, and if one of them spawns a new child, `wait()` follows the new child. It then waits, for at most 2 seconds, until that output is on the screen; a background process that keeps the PTY open (or, on Windows, ConPTY) can leave output arriving after it returns. `try_wait()` does not wait for output. With SIGCHLD ignored, or the child reaped elsewhere, the status is lost and the code is 0
- `try_wait() -> int | None`: Non-blocking check if child has exited (0 when the status was lost to an ignored SIGCHLD)
- `kill()`: Forcefully terminate the child process. A no-op once the exit has been observed. It ends a `write()` blocked on a child that reads nothing: that call raises and the queued input is dropped
- `get_default_shell() -> str`: Get the default shell path

#### Keyboard Protocol (PTY-Specific)
- `force_set_keyboard_flags(flags: int)`: Set the Kitty keyboard protocol flags directly on the underlying terminal, with the same effect as `set_keyboard_flags(flags)`. Useful for resetting a stuck keyboard protocol when an application fails to disable it on exit, e.g. `pty.force_set_keyboard_flags(0)`.

#### Kitty File-Media Gate (PTY-Specific)
- `set_allow_file_media(mode: str)`: Control whether Kitty graphics may load image payloads from filesystem paths (`t=f`/`t=t`) — `"off"`, `"temp_only"` (default), or `"all"`; raises `ValueError` otherwise. Available on both `Terminal` and `PtyTerminal` (SEC-114) — see the [Graphics Extended](#graphics-extended) entry for the full semantics
- `get_allow_file_media() -> str`: Get the current Kitty file-media mode (`"off"`, `"temp_only"`, or `"all"`)

#### I/O Operations
- `write(data: bytes)`: Write bytes to the PTY. Ctrl-C interrupts a write that is waiting for the child to read, and the interrupted call queues nothing
- Device-query replies are queued without blocking the reader thread. When the child does not read them, replies past 1 MiB of backlog are dropped and logged
- `write_str(s: str)`: Write string to the PTY (convenience method)
- `paste(content: str)`: Write text to the program, between the bracketed paste markers when it has bracketed paste on. Then every end marker in the text (`ESC[201~` and its U+009B form) is removed, so the text cannot end the paste early and have the rest read as typed input. Without bracketed paste the text is written unchanged

#### Update Tracking
- `update_generation() -> int`: Get current update generation counter. It rises when output of the child is applied and when `resize()`, `resize_pixels()`, `clear_graphics()` or `flush_synchronized_updates()` changes the content. It also rises once when the child's output ends, so a poller sees the exit. Colour setters and other host settings do not raise it
- `has_updates_since(last_generation: int) -> bool`: Check if terminal updated since generation
- `wait_for_update(since: int, timeout: float = 5.0) -> int | None`: Block until the generation advances past `since` (condvar-signalled by the reader thread; the GIL is released while blocking). Returns the new generation, or `None` on timeout or child exit with no new output A NaN `timeout` raises `ValueError`.
- `wait_for_text(needle: str, timeout: float = 5.0, scrollback: bool = False) -> bool`: Block until `needle` appears in the visible content (or also scrollback with `scrollback=True`), re-checking after every applied update. The GIL is released while blocking, and Ctrl-C interrupts the wait (`wait_for_update()` too). A NaN `timeout` raises `ValueError`. History and screen are searched in printed order with wrapped lines joined. Trailing spaces are removed from every line except the one holding the cursor, which keeps them up to the cursor, so a prompt such as `login: ` is found; a needle ending in a space on a line above the cursor is not
- `send_resize_pulse()`: Send SIGWINCH to child process after resize
- `bell_count() -> int`: Get bell event count (increments on BEL/\\x07)

#### Appearance Settings (PTY-Specific)
- `set_bold_brightening(enabled: bool)`: Enable/disable bold brightening (ANSI colors 0-7 → 8-15)
- `faint_text_alpha() -> float`: Get alpha multiplier for SGR 2 (dim/faint) text (0.0-1.0, default 0.5)
- `set_faint_text_alpha(alpha: float)`: Set alpha multiplier for dim text (clamped to 0.0-1.0; NaN is ignored and keeps the current value)

**Note:** appearance settings such as `set_default_fg()`, `set_default_bg()`, and the other shared setters from the Terminal section are available on `PtyTerminal` too (shared definitions emit them for both classes). The [Method Availability](#method-availability) list covers the Terminal-only surface.

#### Macro Playback (PTY-Specific)

Automate terminal interactions with recorded macros:

- `play_macro(name: str, speed: float | None = None)`: Start playing a macro (speed multiplier: 1.0 = normal, 2.0 = double)
- `stop_macro()`: Stop macro playback
- `pause_macro()`: Pause macro playback
- `resume_macro()`: Resume paused macro
- `set_macro_speed(speed: float)`: Set playback speed (0.1 to 10.0)
- `is_macro_playing() -> bool`: Check if macro is currently playing
- `is_macro_paused() -> bool`: Check if playback is paused
- `get_macro_progress() -> tuple[int, int] | None`: Get progress as (current_event, total_events)
- `get_current_macro_name() -> str | None`: Get name of playing macro
- `tick_macro() -> bool`: Advance macro playback (call regularly, e.g., every 10ms). Returns True if event was processed
- `get_macro_screenshot_triggers() -> list[str]`: Get and clear screenshot trigger labels
- `recording_to_macro(session: RecordingSession, name: str) -> Macro`: Convert recording session to macro
- `get_macro(name: str) -> Macro | None`: Get macro by name
- `list_macros() -> list[str]`: List all available macros
- `load_macro(name: str, macro_obj: Macro)`: Load a `Macro` object into the macro library under the given name (does not parse YAML; use `Macro.from_yaml()` / `Macro.load_yaml()` for that)
- `remove_macro(name: str)`: Remove macro by name

#### Coprocess Management

Run external processes alongside the terminal session, optionally feeding terminal output to their stdin.

- `start_coprocess(config: CoprocessConfig) -> int`: Start a coprocess and return its ID. At most 1 MiB of terminal output waits for a coprocess that reads slower than the terminal prints; past that, chunks are dropped and the drop is logged.
- `stop_coprocess(coprocess_id: int)`: Stop a coprocess by ID. Raises `ValueError` if not found. On Unix each coprocess runs in its own process group and a stop (or dropping the terminal) kills the whole group, so the rest of a pipeline ends too. A coprocess that already exited leaves its group alone, as does a descendant that started its own session. Ctrl-C typed at the host's terminal does not reach coprocesses. On Windows only the direct child is ended.
- `write_to_coprocess(coprocess_id: int, data: bytes)`: Queue data for the coprocess's stdin without blocking. Raises `ValueError` if the id is unknown, and fails when data is already queued and the new data would take it past 1 MiB.
- `read_from_coprocess(coprocess_id: int) -> list[str]`: Read buffered output lines from coprocess. Raises `ValueError` if not found.
- `list_coprocesses() -> list[int]`: List active coprocess IDs. A finished coprocess stays listed until its output has been read.
- `coprocess_status(coprocess_id: int) -> bool | None`: Check if coprocess is running. Returns `None` if not found.
- `read_coprocess_errors(coprocess_id: int) -> list[str]`: Read buffered stderr lines from coprocess (drains the buffer). Raises `ValueError` if not found. Output dropped because the coprocess was not reading is reported as one line with the byte count

### Method Availability

`PtyTerminal` is not a `Terminal` subclass. Of `Terminal`'s 389 public methods, 223 have no `PtyTerminal` counterpart (counts generated from `_native.pyi` at this release). The notable groups:

- **Input processing**: `process`/`process_str`/`reset` — a `PtyTerminal` is fed by its child through the PTY (`write`/`write_str`), not by host-side `process()` calls
- **Observers and events**: `add_observer`/`add_async_observer`/`remove_observer`, the whole `poll_*` family, `set_event_subscription`
- **Search and semantics**: `detect_urls`/`detect_file_paths`/`detect_semantic_items`, `regex_search` and the `*_regex_match` navigation, semantic zones and snapshots
- **History and state tracking**: bookmarks, command history, CWD history, clipboard history and sync events, notifications, mouse history, triggers
- **Rendering and performance**: damage regions, rendering hints, benchmarks, compliance tests, profiling, frame timings
- **Appearance and modes**: many theme-color getters/setters (`badge_color`, `link_color`, selection colors, ...), mode setters (`set_bracketed_paste`, `set_focus_tracking`, tab stops, conformance level, bell volumes), tmux control mode
- **Graphics extras**: inline-image management (`add_inline_image`, `get_images_at`, ...), `color_distance`, `generate_color_palette`

The Kitty file-media gate is available on both classes: `set_allow_file_media`/`get_allow_file_media` work on `Terminal` and `PtyTerminal` alike.

<details>
<summary>Full list of the 223 Terminal-only methods</summary>

For `encode_key` and `mouse_encoding` a `PtyTerminal` host uses the module functions `pty_encode_key` and `pty_mouse_encoding` ([Key Encoding](#key-encoding)).

`add_async_observer`, `add_bookmark`, `add_damage_region`, `add_inline_image`, `add_observer`, `add_rendering_hint`, `add_to_clipboard_history`, `add_trigger`, `application_cursor`, `application_keypad`, `auto_wrap_mode`,
`badge_color`, `benchmark_grid_ops`, `benchmark_parsing`, `benchmark_rendering`, `bold_brightening`, `bold_color`,
`capture_replay_snapshot`, `check_activity`, `check_silence`, `clear_all_clipboard_history`, `clear_all_tab_stops`, `clear_bookmarks`, `clear_clipboard_history`, `clear_clipboard_sync_events`, `clear_command_history`, `clear_cwd_history`, `clear_damage_regions`, `clear_event_subscription`, `clear_images`, `clear_mouse_history`, `clear_notification_events`, `clear_regex_matches`, `clear_rendering_hints`, `clear_selection`, `clear_tab_stop`, `clear_tmux_notifications`, `clear_trigger_highlights`, `color_distance`, `conformance_level`, `conformance_level_name`, `cursor_guide_color`,
`damage_generation`, `delete_image`, `detect_file_paths`, `detect_semantic_items`, `detect_urls`, `diff_snapshots`, `dirty_rows_since`, `disable_profiling`, `drain_bell_events`, `drain_tmux_notifications`,
`encode_key`, `enable_profiling`, `end_command_execution`, `erase_rectangle`, `export_graphics_json`, `export_scrollback`,
`fill_rectangle`, `format_compliance_report`,
`generate_color_palette`, `get_all_hyperlinks`, `get_all_images`, `get_ansi_color`, `get_ansi_palette`, `get_average_frame_time`, `get_bookmarks`, `get_clipboard_from_slot`, `get_clipboard_history`, `get_clipboard_sync_events`, `get_clipboard_sync_history`, `get_command_history`, `get_command_output`, `get_command_outputs`, `get_current_command`, `get_current_regex_pattern`, `get_cwd_changes`, `get_damage_regions`, `get_dirty_region`, `get_dirty_rows`, `get_fps`, `get_frame_timings`, `get_image_by_id`, `get_images_at`, `get_last_mouse_position`, `get_latest_clipboard`, `get_line_context`, `get_logical_lines`, `get_max_clipboard_event_bytes`, `get_max_clipboard_sync_events`, `get_max_mouse_history`, `get_max_notifications`, `get_mouse_events`, `get_mouse_positions`, `get_named_progress_bar`, `get_notification_config`, `get_notification_events`, `get_paragraph_at`, `get_performance_metrics`, `get_profiling_data`, `get_rectangle`, `get_regex_matches`, `get_rendering_hints`, `get_selected_text`, `get_selection`, `get_semantic_snapshot`, `get_semantic_snapshot_json`, `get_shell_integration_stats`, `get_tab_stops`, `get_tmux_notifications`, `get_trigger`, `get_trigger_highlights`, `get_user_var`, `get_user_vars`, `get_zone_at`, `get_zone_text`, `get_zones`,
`handle_bell_notification`, `has_tmux_notifications`, `hsl_to_rgb_color`, `hsv_to_rgb_color`,
`import_graphics_json`, `is_line_start`, `is_profiling_enabled`, `is_tmux_auto_detect`, `is_tmux_control_mode`,
`join_wrapped_lines`,
`left_right_margins`, `link_color`, `list_triggers`,
`margin_bell_volume`, `mark_clean`, `mark_notification_delivered`, `mark_row_dirty`, `match_color`, `merge_damage_regions`, `modify_other_keys_mode`, `mouse_encoding`,
`named_progress_bars`, `next_regex_match`, `normalization_form`,
`observer_count`, `origin_mode`,
`poll_action_results`, `poll_cwd_events`, `poll_events`, `poll_screen_cleared_events`, `poll_shell_integration_events`, `poll_subscribed_events`, `poll_trigger_matches`, `poll_upload_requests`, `prev_regex_match`, `process`, `process_str`, `process_trigger_scans`,
`record_allocation`, `record_clipboard_sync`, `record_cwd_change`, `record_escape_sequence`, `record_frame_timing`, `record_mouse_event`, `regex_search`, `register_custom_trigger`, `remote_session_id`, `remove_all_named_progress_bars`, `remove_bookmark`, `remove_named_progress_bar`, `remove_observer`, `remove_trigger`, `reset`, `reset_performance_metrics`, `reset_profiling_data`, `rgb_to_hsl_color`, `rgb_to_hsv_color`, `run_benchmark_suite`,
`scroll_region`, `scrollback_stats`, `search`, `search_clipboard_history`, `search_scrollback`, `select_line`, `select_word_at`, `selection_bg_color`, `selection_fg_color`, `set_bracketed_paste`, `set_clipboard_with_slot`, `set_conformance_level`, `set_event_subscription`, `set_focus_tracking`, `set_margin_bell_volume`, `set_max_clipboard_event_bytes`, `set_max_clipboard_sync_events`, `set_max_clipboard_sync_history`, `set_max_command_history`, `set_max_cwd_history`, `set_max_inline_images`, `set_max_mouse_history`, `set_max_notifications`, `set_modify_other_keys_mode`, `set_mouse_encoding`, `set_named_progress_bar`, `set_normalization_form`, `set_notification_config`, `set_remote_session_id`, `set_selection`, `set_tab_stop`, `set_title`, `set_tmux_auto_detect`, `set_tmux_control_mode`, `set_trigger_enabled`, `set_warning_bell_volume`, `simulate_mouse_event`, `start_command_execution`,
`test_compliance`, `trigger_custom_notification`, `trigger_notification`,
`update_activity`, `update_peak_memory`, `use_alt_screen`, `use_bold_color`, `use_primary_screen`, `use_underline_color`,
`warning_bell_volume`

</details>

### Context Manager Support

```python
with PtyTerminal(80, 24) as term:
    term.spawn_shell()
    term.write_str("echo 'Hello'\n")
    # Automatic cleanup on exit
```

## Color Utilities

Comprehensive color manipulation functions available as standalone module functions.

### Brightness and Contrast

- `perceived_brightness_rgb(r: int, g: int, b: int) -> float`: Calculate perceived brightness (0.0-1.0) using NTSC formula (30% red, 59% green, 11% blue)
- `adjust_contrast_rgb(fg: tuple[int, int, int], bg: tuple[int, int, int], minimum_contrast: float) -> tuple[int, int, int]`: Adjust foreground for minimum contrast ratio (0.0-1.0), preserving hue

### Basic Adjustments

- `lighten_rgb(rgb: tuple[int, int, int], amount: float) -> tuple[int, int, int]`: Lighten color by percentage (0.0-1.0)
- `darken_rgb(rgb: tuple[int, int, int], amount: float) -> tuple[int, int, int]`: Darken color by percentage (0.0-1.0)

### Accessibility (WCAG)

- `color_luminance(rgb: tuple[int, int, int]) -> float`: Calculate relative luminance (0.0-1.0) per WCAG formula
- `is_dark_color(rgb: tuple[int, int, int]) -> bool`: Check if color is dark (luminance < 0.5)
- `contrast_ratio(rgb1: tuple[int, int, int], rgb2: tuple[int, int, int]) -> float`: Calculate WCAG contrast ratio (1.0-21.0)
- `meets_wcag_aa(fg: tuple[int, int, int], bg: tuple[int, int, int]) -> bool`: Check if contrast meets WCAG AA (4.5:1)
- `meets_wcag_aaa(fg: tuple[int, int, int], bg: tuple[int, int, int]) -> bool`: Check if contrast meets WCAG AAA (7:1)

### Color Mixing and Manipulation

- `mix_colors(rgb1: tuple[int, int, int], rgb2: tuple[int, int, int], ratio: float) -> tuple[int, int, int]`: Mix two colors (ratio: 0.0=rgb1, 1.0=rgb2)
- `complementary_color(rgb: tuple[int, int, int]) -> tuple[int, int, int]`: Get complementary color (opposite on color wheel)

### Color Space Conversions

- `rgb_to_hsl(rgb: tuple[int, int, int]) -> tuple[int, int, int]`: Convert RGB to HSL (H: 0-360, S: 0-100, L: 0-100)
- `hsl_to_rgb(h: int, s: int, l: int) -> tuple[int, int, int]`: Convert HSL to RGB
- `rgb_to_hex(rgb: tuple[int, int, int]) -> str`: Convert RGB to hex string (#RRGGBB)
- `hex_to_rgb(hex_str: str) -> tuple[int, int, int]`: Convert hex string to RGB
- `rgb_to_ansi_256(rgb: tuple[int, int, int]) -> int`: Find nearest ANSI 256-color palette index (0-255)

### Advanced Adjustments

- `adjust_saturation(rgb: tuple[int, int, int], amount: int) -> tuple[int, int, int]`: Adjust saturation by amount (-100 to +100)
- `adjust_hue(rgb: tuple[int, int, int], degrees: int) -> tuple[int, int, int]`: Shift hue by degrees (0-360)

## Data Classes

### Attributes

Represents text and border attributes for a cell.

**Properties:**
- `bold: bool`: Bold text
- `dim: bool`: Dim text
- `italic: bool`: Italic text
- `underline: bool`: Underlined text
- `blink: bool`: Blinking text
- `reverse: bool`: Reverse video
- `hidden: bool`: Hidden text
- `strikethrough: bool`: Strikethrough text
- `underline_style: UnderlineStyle`: Underline style (None, Straight, Double, Curly, Dotted, Dashed)
- `wide_char: bool`: Whether this cell is a wide character (2 columns)
- `wide_char_spacer: bool`: Whether this cell is a spacer following a wide character
- `hyperlink_id: int | None`: Hyperlink ID (None if no hyperlink)
- `border_segment_mask: int`: Mask of segments with a stroke, or `0` if none. Bits 0–7 are the top, right, bottom and left edge halves, in that order (left then right for horizontal edges, top then bottom for vertical edges). Bits 8–11 are the left, right, upper and lower centerline arms.
- `border_joint_mask: int`: Mask of rounded joints, or `0` if none. Bits 0–3 are the top-left, top-right, bottom-right and bottom-left corners. Bits 4–7 are the top-right, bottom-right, bottom-left and top-left center joints.

### ShellIntegration

Shell integration state (OSC 133, OSC 7, and OSC 1337 RemoteHost).

**Properties:**
- `in_prompt: bool`: True if currently in prompt (marker A)
- `in_command_input: bool`: True if currently in command input (marker B)
- `in_command_output: bool`: True if currently in command output (marker C)
- `current_command: str | None`: The command that was executed
- `last_exit_code: int | None`: Exit code from last command (marker D)
- `cwd: str | None`: Current working directory from OSC 7
- `hostname: str | None`: Remote hostname from OSC 7 or OSC 1337 RemoteHost (None for localhost)
- `username: str | None`: Username from OSC 7 or OSC 1337 RemoteHost

### Graphic

Protocol-agnostic graphic representation (Sixel, iTerm2, or Kitty).

**Properties:**
- `id: int`: Unique placement ID
- `protocol: str`: Graphics protocol used (`"sixel"`, `"iterm"`, or `"kitty"`)
- `position: tuple[int, int]`: Position in terminal `(col, row)`
- `width: int`: Width in pixels (may change during animation)
- `height: int`: Height in pixels (may change during animation)
- `original_width: int`: Original width in pixels as decoded from source image (immutable, for aspect ratio preservation)
- `original_height: int`: Original height in pixels as decoded from source image (immutable, for aspect ratio preservation)
- `scroll_offset_rows: int`: Rows scrolled off visible area (for partial rendering)
- `cell_dimensions: tuple[int, int] | None`: Cell dimensions `(cell_width, cell_height)` for rendering
- `was_compressed: bool`: Whether the original data was compressed (e.g., Kitty `o=z` zlib). Useful for diagnostics/logging.
- `placement: ImagePlacement`: Unified placement metadata (display mode, sizing, z-index, offsets)

**Methods:**
- `get_pixel(x: int, y: int) -> tuple[int, int, int, int] | None`: Get RGBA color at pixel coordinates, or `None` if out of bounds
- `pixels() -> bytes`: Get raw RGBA pixel data in row-major order
- `cell_size(cell_width: int, cell_height: int) -> tuple[int, int]`: Get size in terminal cells `(cols, rows)`
- `sample_half_block(cell_col: int, cell_row: int, cell_width: int, cell_height: int) -> tuple[tuple[int, int, int, int], tuple[int, int, int, int]] | None`: Sample top/bottom half-block colors for rendering. Rows scrolled off above the screen (`scroll_offset_rows`) are skipped. The image's native pixels are sampled at the cell size passed, without the `c=`/`r=` scaling or the source crop of its placement

### ImagePlacement

Unified image placement metadata across graphics protocols. Abstracts placement info from Kitty and iTerm2 so frontends can implement inline/cover/contain rendering without protocol-specific logic.

**Properties:**
- `display_mode: str`: Display mode (`"inline"` or `"download"`)
- `requested_width: ImageDimension`: Requested width for sizing
- `requested_height: ImageDimension`: Requested height for sizing
- `preserve_aspect_ratio: bool`: Whether to preserve aspect ratio when scaling (default `True`)
- `columns: int | None`: Number of columns to display (Kitty `c=` parameter)
- `rows: int | None`: Number of rows to display (Kitty `r=` parameter)
- `z_index: int`: Z-index for layering (Kitty `z=` parameter, 0 = default)
- `x_offset: int`: X offset within the cell in pixels (Kitty `X=` parameter)
- `y_offset: int`: Y offset within the cell in pixels (Kitty `Y=` parameter)

### ImageDimension

Image dimension with unit for sizing.

**Properties:**
- `value: float`: Numeric value (0 means auto)
- `unit: str`: Unit: `"auto"`, `"cells"`, `"pixels"`, or `"percent"`

**Methods:**
- `is_auto() -> bool`: Check if this is an auto dimension

### ScreenSnapshot

Immutable snapshot of screen state.

**Properties:**
- `lines -> list`: List of screen lines (each line is a list of `(char, fg_rgb, bg_rgb, Attributes)` tuples)
- `cursor_pos -> tuple[int, int]`: Cursor position `(col, row)` at snapshot time
- `size -> tuple[int, int]`: Terminal dimensions `(cols, rows)`
- `wrapped_lines -> list[bool]`: Per-line wrap state (`True` means the line continues on the next row)
- `cursor_visible -> bool`: Cursor visibility at snapshot time
- `cursor_style -> CursorStyle`: Cursor style at snapshot time
- `is_alt_screen -> bool`: `True` if the alternate screen was active
- `generation -> int`: Terminal generation counter at snapshot time

**Methods:**
- `get_line(row: int) -> list`: Get a single line's cell data (filtered for control characters)

### Notification

Notification data returned by `take_notifications_detailed()`, covering OSC 9, OSC 777, and Kitty OSC 99 notifications.

**Properties:**
- `title: str`: Notification title (empty for OSC 9)
- `message: str`: Notification message/body
- `id: str | None`: Kitty OSC 99 `i=` identifier used to group/update notifications; `None` for OSC 9/777 or an id-less OSC 99 notification
- `urgency: str`: Urgency level: `"low"`, `"normal"`, or `"critical"` (`"normal"` for OSC 9/777)
- `actions: list[str]`: Kitty OSC 99 `a=` requested actions (e.g. `"focus"`, `"report"`, `"close"`); empty for OSC 9/777

### NotificationConfig

Notification configuration settings.

**Properties:**
- `bell_desktop: bool`: Enable desktop notifications on bell
- `bell_sound: int`: Bell sound volume (0-100, 0=disabled)
- `bell_visual: bool`: Enable visual alert on bell
- `activity_enabled: bool`: Enable activity notifications
- `activity_threshold: int`: Activity threshold in seconds
- `silence_enabled: bool`: Enable silence notifications
- `silence_threshold: int`: Silence threshold in seconds

### NotificationEvent

Notification event information.

**Properties:**
- `trigger: str`: Trigger type (Bell, Activity, Silence, Custom)
- `alert: str`: Alert type (Desktop, Sound, Visual)
- `message: str | None`: Notification message
- `delivered: bool`: Whether notification was delivered
- `timestamp: int`: Event timestamp (Unix timestamp in seconds)

### RecordingSession

Session recording metadata.

**Properties:**
- `created_at: int`: Recording start time (Unix epoch milliseconds)
- `initial_size: tuple[int, int]`: Initial terminal dimensions (cols, rows)
- `duration: int`: Recording duration in milliseconds
- `event_count: int`: Number of recorded events
- `title: str | None`: Session title
- `events: list[RecordingEvent]`: All recorded events
- `env: dict[str, str]`: Environment variables captured during recording

**Methods:**
- `get_size() -> tuple[int, int]`: Get recording size (cols, rows)
- `get_duration_seconds() -> float`: Get recording duration in seconds

### RecordingEvent

Event in a recording session.

**Properties:**
- `timestamp: int`: Event timestamp in milliseconds
- `event_type: str`: Event type ("Input", "Output", "Resize", "Metadata", or "Marker")
- `data: bytes`: Raw event data
- `metadata: tuple[int, int] | None`: Optional metadata (e.g., resize dimensions)

**Methods:**
- `get_data_str() -> str`: Get event data as UTF-8 string (lossy conversion)

### Selection

Text selection information.

**Properties:**
- `start: tuple[int, int]`: Selection start position (col, row)
- `end: tuple[int, int]`: Selection end position (col, row)
- `mode: str`: Selection mode ("character", "line", or "block")

### ClipboardEntry

Clipboard history entry.

**Properties:**
- `content: str`: Clipboard content
- `timestamp: int`: Entry timestamp (Unix timestamp in seconds)
- `label: str | None`: Optional label for the entry

### ScrollbackStats

Scrollback buffer statistics.

**Properties:**
- `total_lines: int`: Total scrollback lines
- `memory_bytes: int`: Estimated memory usage in bytes
- `has_wrapped: bool`: Whether the scrollback buffer has wrapped (cycled)

### Macro

Macro recording for keyboard automation.

**Properties:**
- `name: str`: Macro name
- `description: str | None`: Optional macro description
- `duration: int`: Total duration in milliseconds
- `terminal_size: tuple[int, int] | None`: Terminal dimensions the macro was recorded with
- `event_count: int`: Number of events in the macro
- `events: list[MacroEvent]`: List of macro events

**Methods:**
- `add_key(key: str)`: Add a key press event
- `add_delay(duration_ms: int)`: Add a delay event
- `add_screenshot(label: str | None)`: Add a screenshot trigger event
- `set_description(description: str)`: Set macro description
- `to_yaml() -> str`: Export macro to YAML format
- `from_yaml(yaml: str) -> Macro`: Load macro from YAML format (static method)
- `save_yaml(path: str)`: Save macro to YAML file
- `load_yaml(path: str) -> Macro`: Load macro from YAML file (static method)

### MacroEvent

Event in a macro recording.

**Properties:**
- `event_type: str`: Event type ("key", "delay", or "screenshot")
- `timestamp: int`: Event timestamp in milliseconds
- `key: str | None`: Key name for key press events
- `duration: int | None`: Duration in milliseconds for delay events
- `label: str | None`: Label for screenshot events

### BenchmarkResult

Result from a single benchmark test.

**Properties:**
- `category: str`: Benchmark category (e.g. `"parsing"`, `"rendering"`)
- `name: str`: Benchmark name
- `iterations: int`: Number of iterations performed
- `total_time_us: int`: Total benchmark time in microseconds
- `avg_time_us: int`: Average iteration time in microseconds
- `min_time_us: int`: Fastest iteration time in microseconds
- `max_time_us: int`: Slowest iteration time in microseconds
- `ops_per_sec: float`: Operations per second
- `memory_bytes: int | None`: Peak memory used during the benchmark, in bytes (if measured)

### BenchmarkSuite

Results from comprehensive benchmark suite.

**Properties:**
- `suite_name: str`: Suite name
- `results: list[BenchmarkResult]`: Individual benchmark results
- `total_time_ms: int`: Total suite wall time in milliseconds

### ComplianceTest

Individual VT compliance test result.

**Properties:**
- `name: str`: Test name
- `category: str`: Test category
- `passed: bool`: Whether test passed
- `expected: str`: Expected value
- `actual: str`: Actual value
- `notes: str | None`: Additional notes about the test

### ComplianceReport

Complete VT compliance test report.

**Properties:**
- `terminal_info: str`: Description of the terminal under test
- `level: str`: VT conformance level tested against
- `tests: list[ComplianceTest]`: Individual test results
- `passed: int`: Number of passed tests
- `failed: int`: Number of failed tests
- `compliance_percent: float`: Percentage of tests passed (0.0-100.0)

### CommandExecution

Command execution record from shell integration.

**Properties:**
- `command: str`: The executed command
- `start_time: int`: Start timestamp (Unix timestamp in seconds)
- `end_time: int | None`: End timestamp if completed
- `exit_code: int | None`: Exit code if completed
- `cwd: str | None`: Working directory where command was executed
- `duration_ms: int | None`: Command duration in milliseconds
- `success: bool | None`: Whether command succeeded (exit code 0)
- `output_start_row: int | None`: Absolute start row of the command's output zone
- `output_end_row: int | None`: Absolute end row of the command's output zone (can be one less than the start row)

### CwdChange

Working directory change event.

**Properties:**
- `new_cwd: str`: New working directory path
- `old_cwd: str | None`: Previous working directory (if any)
- `hostname: str | None`: Hostname associated with the new path (None for localhost)
- `username: str | None`: Username from `user@host` portion of OSC 7 (if provided)
- `timestamp: int`: Change timestamp (Unix timestamp in milliseconds)

### DamageRegion

Screen region that needs redrawing.

**Properties:**
- `left: int`: Left column (inclusive)
- `top: int`: Top row (inclusive)
- `right: int`: Right column (exclusive)
- `bottom: int`: Bottom row (exclusive)

### DetectedItem

Detected semantic item (URL, file path, etc.).

**Properties:**
- `item_type: str`: Type of item ("url", "file_path", "email", etc.)
- `text: str`: The detected value, whole even when it wraps over several rows
- `row: int`: Row where the item starts
- `col: int`: Column where the item starts
- `line_number: int | None`: Line number (if applicable)

### EscapeSequenceProfile

Profile data for escape sequence parsing.

**Properties:**
- `count: int`: Number of times seen
- `total_time_us: int`: Total processing time in microseconds
- `peak_time_us: int`: Peak (slowest) processing time
- `avg_time_us: int`: Average processing time in microseconds

### FrameTiming

Frame rendering timing information.

**Properties:**
- `frame_number: int`: Frame sequence number
- `processing_us: int`: Processing time in microseconds
- `cells_updated: int`: Number of cells updated this frame
- `bytes_processed: int`: Bytes processed this frame

### ImageProtocol

Graphics protocol enumeration.

**Values:**
- `ImageProtocol.Sixel`: Sixel graphics (DCS)
- `ImageProtocol.ITerm2`: iTerm2 inline images (OSC 1337)
- `ImageProtocol.Kitty`: Kitty graphics protocol (APC G)

### ImageFormat

Image format enumeration.

**Values:**
- `ImageFormat.PNG`: PNG format
- `ImageFormat.JPEG`: JPEG format
- `ImageFormat.GIF`: GIF format
- `ImageFormat.BMP`: BMP format
- `ImageFormat.RGBA`: Raw RGBA pixel data
- `ImageFormat.RGB`: Raw RGB pixel data

### InlineImage

Inline image metadata.

**Constructor:**
`InlineImage(protocol, format, data, width, height, position, display_cols, display_rows, id=None)` — `protocol`/`format` are validated by `add_inline_image()` when the image is stored.

**Properties:**
- `id: str | None`: Image identifier (string when provided by the source, else `None`)
- `protocol: str`: Graphics protocol name used (`"sixel"`, `"iterm2"`, or `"kitty"`)
- `format: str`: Image format name (e.g. `"png"`, `"jpeg"`)
- `width: int`: Width in pixels
- `height: int`: Height in pixels
- `position: tuple[int, int]`: Display position `(col, row)`
- `display_cols: int`: Display width in terminal columns
- `display_rows: int`: Display height in terminal rows
- `data: bytes`: Image data

### JoinedLines

Logical line formed by joining wrapped lines.

**Properties:**
- `text: str`: Combined text content
- `start_row: int`: Starting row
- `end_row: int`: Ending row
- `lines_joined: int`: Number of physical rows joined

### LineDiff

Difference between two lines.

**Properties:**
- `change_type: str`: Type of change ("added", "removed", "modified", "unchanged")
- `old_row: int | None`: Row in old snapshot
- `new_row: int | None`: Row in new snapshot
- `old_content: str | None`: Old line content
- `new_content: str | None`: New line content

### MouseEncoding

Mouse encoding mode enumeration.

**Values:**
- `MouseEncoding.Default`: Default X11 encoding (single byte)
- `MouseEncoding.Utf8`: UTF-8 encoding
- `MouseEncoding.Sgr`: SGR 1006 encoding
- `MouseEncoding.Urxvt`: URXVT 1015 encoding

### MouseEvent

Mouse event record.

**Properties:**
- `event_type: str`: Event type ("press", "release", "move", "drag", "scrollup", "scrolldown")
- `button: str`: Mouse button ("left", "middle", "right", "none")
- `col: int`: Column position
- `row: int`: Row position
- `pixel_x: int | None`: Pixel X coordinate (if reported)
- `pixel_y: int | None`: Pixel Y coordinate (if reported)
- `modifiers: int`: Modifier keys bitmask
- `timestamp: int`: Event timestamp

### MousePosition

Mouse cursor position.

**Properties:**
- `col: int`: Column position
- `row: int`: Row position
- `timestamp: int`: Position timestamp in milliseconds

### ScreenshotConfig

Reusable screenshot rendering options (QA-005, added 0.43.0), so callers don't have to repeat 16+ keyword arguments on every `screenshot()` / `screenshot_to_file()` call. Pass an instance to `screenshot_config()` / `screenshot_to_file_config()` on `Terminal` or `PtyTerminal`.

**Constructor:**
```python
ScreenshotConfig(
    format: str = "png",
    font_path: str | None = None,
    font_size: float = 14.0,
    include_scrollback: bool = False,
    padding: int = 10,
    quality: int = 90,
    render_cursor: bool = False,
    cursor_color: tuple[int, int, int] | None = None,
    sixel_mode: str = "halfblocks",
    link_color: tuple[int, int, int] | None = None,
    bold_color: tuple[int, int, int] | None = None,
    use_bold_color: bool | None = None,
    bold_brightening: bool | None = None,
    background_color: tuple[int, int, int] | None = None,
    faint_text_alpha: float | None = None,
    minimum_contrast: float = 0.5,
)
```

All arguments are optional keyword arguments; only set the ones you need.

**Properties (all get/set):**
- `format: str`: Output image format — `"png"` | `"jpeg"` | `"svg"` | `"bmp"`. Raises `ValueError` for any other value when the config is used.
- `font_path: str | None`: Path to a `.ttf`/`.otf` font; `None` uses the embedded JetBrains Mono
- `font_size: float`: Font size in pixels
- `include_scrollback: bool`: Include the scrollback buffer
- `padding: int`: Padding around the content in pixels
- `quality: int`: JPEG quality (1-100)
- `render_cursor: bool`: Render the cursor
- `cursor_color: tuple[int, int, int] | None`: Cursor color (`None` = white)
- `sixel_mode: str`: Sixel graphics mode — `"disabled"` | `"pixels"` | `"halfblocks"`
- `link_color: tuple[int, int, int] | None`: Hyperlink color (`None` = foreground)
- `bold_color: tuple[int, int, int] | None`: Bold text color (`None` = foreground)
- `use_bold_color: bool | None`: Whether `bold_color` overrides the cell color (`None` = the terminal's setting)
- `bold_brightening: bool | None`: Bold brightening (ANSI 0-7 → bright 8-15 when bold; `None` = the terminal's setting)
- `background_color: tuple[int, int, int] | None`: Background color override (`None` = terminal background)
- `faint_text_alpha: float | None`: Faint/dim text alpha (0.0-1.0; `None` = the terminal's setting)
- `minimum_contrast: float`: Minimum contrast adjustment (0.0-1.0)

### PerformanceMetrics

Performance metrics collection.

**Properties:**
- `frames_rendered: int`: Total frames rendered
- `cells_updated: int`: Total cells updated
- `bytes_processed: int`: Total bytes processed
- `total_processing_us: int`: Total processing time in microseconds
- `peak_frame_us: int`: Peak (slowest) frame time in microseconds
- `scroll_count: int`: Number of scroll operations
- `wrap_count: int`: Number of line wraps
- `escape_sequences: int`: Number of escape sequences processed

### ProfilingData

Performance profiling data.

**Properties:**
- `categories: dict[str, EscapeSequenceProfile]`: Escape sequence profiles by type (CSI, OSC, DCS, etc.)
- `allocations: int`: Number of memory allocations
- `bytes_allocated: int`: Total bytes allocated
- `peak_memory: int`: Peak memory usage in bytes

### ProgressBar

OSC 9;4 progress bar state (ConEmu/Windows Terminal style). Also the return type of `Terminal.progress_bar()`.

**Constructor:**
- `ProgressBar(state: ProgressState = ProgressState.Hidden, progress: int = 0)`

**Properties:**
- `state: ProgressState`: Current progress state (read-only)
- `progress: int`: Progress percentage 0-100 (read-only; the constructor clamps to 100)

**Methods:**
- `is_active() -> bool`: Whether the progress bar is currently visible (any state other than Hidden)
- `to_escape_sequence() -> str`: The OSC 9;4 escape sequence this bar represents

```python
from par_term_emu_core_rust import ProgressBar, ProgressState

bar = ProgressBar(ProgressState.Normal, 42)
term.process_str(bar.to_escape_sequence())
```

### RegexMatch

Regular expression match result.

**Properties:**
- `row: int`: Match start row. Negative for a scrollback match (-1 is just above the screen)
- `col: int`: Match start screen column
- `end_row: int`: Match end row, signed like `row`. Greater than `row` when the match crosses a soft wrap
- `end_col: int`: Screen column just past the match, on `end_row`. It can be smaller than `col` when the match wraps
- `text: str`: Matched text
- `captures: list[str]`: Regex capture groups

### RenderingHint

Rendering optimization hint.

**Properties:**
- `damage: DamageRegion`: Dirty/damaged region
- `layer: str`: Z-layer hint
- `animation: str`: Animation hint
- `priority: int`: Update priority (0-255)

### ShellIntegrationStats

Shell integration statistics.

**Properties:**
- `total_commands: int`: Total commands executed
- `successful_commands: int`: Commands with exit code 0
- `failed_commands: int`: Commands with non-zero exit code
- `avg_duration_ms: float`: Average command duration in milliseconds
- `total_duration_ms: int`: Total command time in milliseconds

### SnapshotDiff

Difference between two screen snapshots. Obtain one from `diff_snapshots(old_snapshot, new_snapshot)`.

**Properties:**
- `diffs: list[LineDiff]`: Per-line differences
- `added: int`: Number of lines added
- `removed: int`: Number of lines removed
- `modified: int`: Number of lines modified
- `unchanged: int`: Number of lines unchanged

### TmuxNotification

Tmux control mode notification.

**Properties:**
- `notification_type: str`: Notification type — one of the exact runtime strings: `begin`, `reply-body`, `end`, `error`, `output`, `pane-damage`, `pane-mode-changed`, `window-pane-changed`, `window-close`, `unlinked-window-close`, `window-add`, `unlinked-window-add`, `window-renamed`, `unlinked-window-renamed`, `session-changed`, `client-session-changed`, `session-renamed`, `sessions-changed`, `workspaces-changed`, `config-changed`, `session-window-changed`, `client-detached`, `client-attached`, `client-left`, `exit`, `pause`, `extended-output`, `continue`, `subscription-changed`, `layout-change`, `paste-buffer-changed`, `paste-buffer-deleted`, `agent-state-changed`, `agent-released`, `agent-telemetry-changed`, `pane-title-changed`, `pane-border-color`, `pane-exited`, `pane-respawned`, `cell-size`, `notification`, `unknown`, `terminal-output`. The agent, pane-title, pane-border-color, pane-exited, pane-respawned, cell-size, notification, config-changed, client-attached and client-left types are par-mux-fed; compare against the hyphenated string exactly.
- `source: str | None`: For `agent-state-changed`, who asserted the state: `"hook"` (the agent's hook), `"self"` (the pane's own report through the `report-state` verb) or `"scrape"` (a pattern matched pane content). `None` for every other notification type and for lines without a `source=` token
- `workspace_id: str | None`: For `agent-state-changed`, the pane's owning workspace id (`+N`, the side panel's grouping key — the same value `list-agents`' `ws=` token reports). `None` when the daemon sent no `ws=` token
- `pane_id: str | None`: Pane identifier (`%N`); set for every pane-scoped notification, including `pane-exited` (the held pane) and `pane-respawned` (the restarted pane). `subscription-changed` sets it only when the subscription is per pane
- `window_id: str | None`: Window identifier
- `session_id: str | None`: Session identifier
- `name: str | None`: Session/window name; for `agent-state-changed`, `agent-released` and `agent-telemetry-changed`, the agent label; for `notification`, the title; for `pane-exited`, the exit code as a decimal string (deprecated — read `exit_code`; kept for one release)
- `message: str | None`: For `agent-state-changed`, the decoded blocked/transition reason the agent's hook report carried (`msg=` token, base64-decoded); for `notification`, the body; for `exit`, tmux's reason (for example `too far behind`), `None` for a bare `%exit`; `None` for every other notification type and for lines without a `msg=` token or body
- `exit_code: int | None`: For `pane-exited`, the held pane's exit code; a child killed by a signal reports the negated signal number; `None` when it was unreadable (reaped before the daemon read it) and for every other notification type
- `client: str | None`: Client name; for the par-mux `client-attached` and `client-left` types, the daemon's decimal connection id (only clients that reported a size are announced; `client-left` also sets `session_id`/`window_id` to the view the client was displaying)
- `data: bytes | None`: For `output` and `extended-output`, the pane's bytes (one character can be split over two notifications). For `reply-body`, one raw line of a command's output without its line end
- `damage_generation: int | None`: For `output`, the line's `gen=` stamp (`None` when the line has none): compare it only with the `gen=` of a replay's closing line, and drop output stamped at or before it. For `pane-damage`, the pane terminal's damage generation after the adjacent `%output` applied. These are different counters, so never compare one with the other. `None` for every other notification type
- `damage_rows: list[tuple[int, int]] | None`: For `pane-damage`, the inclusive 0-based viewport row ranges (ascending, non-overlapping) the adjacent `%output` changed; `None` for every other notification type
- `timestamp: int | None`: Notification timestamp
- `command_number: int | None`: Command number; set for `begin`, `reply-body`, `end` and `error`
- `flags: str | None`: Raw flags
- `delay_ms: int | None`: Delay in milliseconds
- `subscription_name: str | None`: Subscription name. `subscription-changed` also sets `session_id`, `window_id` and `pane_id` from the ids on the line, each `None` when the line names none (`-`)
- `value: str | None`: Subscription value; for `agent-state-changed`, the agent's new state (`agent-released` and `agent-telemetry-changed` carry identity only — re-query `list-agents` for the payload); for `pane-border-color` (par-mux-fed), the pane's new own border color as `#rrggbb`, `None` when the color was cleared; for `cell-size` (par-mux-fed), the client cell size in pixels as `<W>x<H>`, for example `5x10`
- `window_layout: str | None`: Window layout string; set for `layout-change` and for `window-add` lines carrying the layout triple (`None` on a bare-id `window-add` line)
- `window_visible_layout: str | None`: Visible window layout; set for `layout-change` and for `window-add` lines carrying the layout triple (`None` on a bare-id `window-add` line)
- `window_raw_flags: str | None`: Raw window flags string; set for `layout-change` and for `window-add` lines carrying the layout triple (`None` on a bare-id `window-add` line)
- `raw_line: str | None`: Raw notification line

### Trigger

A registered trigger pattern.

**Properties:**
- `id: int`: Trigger ID
- `name: str`: Trigger name
- `pattern: str`: Regex pattern string
- `enabled: bool`: Whether the trigger is active
- `fire_once_per_line: bool`: Whether the trigger fires at most once per line. A scan reports the first match of a row only, and a later write to the row fires again only when the matched text itself is written again or grows, so a redrawn line fires again
- `match_count: int`: Number of times this trigger has matched

### TriggerAction

Trigger action configuration. Constructed from Python with `TriggerAction(action_type, params=None)` (`params` is optional and defaults to an empty mapping).

**Properties:**
- `action_type: str`: Action type (e.g., "highlight", "notify", "mark_line", "set_variable", "run_command", "play_sound", "send_text", "split_pane", "stop")
- `params: dict[str, str]`: Action parameters (keys depend on action type)

### TriggerMatch

A trigger match result from scanning terminal output.

**Properties:**
- `trigger_id: int`: ID of the trigger that matched
- `row: int`: Visible row the matched text occupied when it was scanned. A row scanned as it scrolled off the screen reports the row it occupied just before leaving. This value does not change afterwards, while a `mark_line` bookmark or `highlight` made from the match moves with the line
- `col: int`: Grid column start of the match (accounts for wide and combining characters)
- `end_col: int`: Grid column end of the match (exclusive; accounts for wide and combining characters)
- `text: str`: Matched text
- `captures: list[str]`: Capture groups (index 0 = full match, 1+ = groups)
- `timestamp: int`: Match timestamp (Unix timestamp in seconds)

### NormalizationForm

Unicode normalization form for terminal text storage.

**Enum Values:**
- `NormalizationForm.Disabled` (0): No normalization (default)
- `NormalizationForm.NFC` (1): Canonical Decomposition, followed by Canonical Composition
- `NormalizationForm.NFD` (2): Canonical Decomposition
- `NormalizationForm.NFKC` (3): Compatibility Decomposition, followed by Canonical Composition
- `NormalizationForm.NFKD` (4): Compatibility Decomposition

**Methods:**
- `name() -> str`: Get human-readable name (`"none"`, `"NFC"`, `"NFD"`, `"NFKC"`, `"NFKD"`)
- `is_none() -> bool`: Check if normalization is disabled

### UnicodeVersion

Unicode standard version for character width tables.

**Values:**
- `UnicodeVersion.Unicode9`: Unicode 9.0 (pre-emoji standardization)
- `UnicodeVersion.Unicode10`: Unicode 10.0
- `UnicodeVersion.Unicode11`: Unicode 11.0
- `UnicodeVersion.Unicode12`: Unicode 12.0
- `UnicodeVersion.Unicode13`: Unicode 13.0
- `UnicodeVersion.Unicode14`: Unicode 14.0
- `UnicodeVersion.Unicode15`: Unicode 15.0
- `UnicodeVersion.Unicode15_1`: Unicode 15.1
- `UnicodeVersion.Unicode16`: Unicode 16.0 (latest pinned)
- `UnicodeVersion.Auto`: Use the latest available Unicode version (default)

**Methods:**
- `version_string() -> str`: Human-readable version string
- `is_auto() -> bool`: Whether this is the `Auto` setting

### AmbiguousWidth

Treatment of East Asian Ambiguous-width characters.

**Values:**
- `AmbiguousWidth.Narrow`: Treat ambiguous as narrow (1 cell) — Western/default behavior
- `AmbiguousWidth.Wide`: Treat ambiguous as wide (2 cells) — CJK terminal behavior

**Methods:**
- `width() -> int`: Cell width for ambiguous characters (1 or 2)
- `is_narrow() -> bool`: Whether this is the `Narrow` setting
- `is_wide() -> bool`: Whether this is the `Wide` setting

### WidthConfig

Character width configuration combining Unicode version and ambiguous-width treatment.

**Properties:**
- `unicode_version: UnicodeVersion`: Unicode version for width tables (default: `Auto`, resolves to the latest available)
- `ambiguous_width: AmbiguousWidth`: Treatment of ambiguous characters (default: Narrow)

**Static constructors:**
- `cjk() -> WidthConfig`: CJK defaults (wide ambiguous), called as `WidthConfig.cjk()`
- `western() -> WidthConfig`: Western defaults (narrow ambiguous), called as `WidthConfig.western()`

### CoprocessConfig

Configuration for starting a coprocess.

**Constructor:** `CoprocessConfig(command, args=None, cwd=None, env=None, copy_terminal_output=True, restart_policy="never", restart_delay_ms=0)`

**Properties:**
- `command: str`: Command to run
- `args: list[str]`: Command arguments
- `cwd: str | None`: Working directory
- `env: dict[str, str]`: Environment variables
- `copy_terminal_output: bool`: Whether to pipe terminal output to coprocess stdin
- `restart_policy: str`: Restart policy - `"never"` (default), `"always"`, or `"on_failure"` (restart on non-zero exit). Any other value raises `ValueError`. Restarts are at least 200 ms apart
- `restart_delay_ms: int`: Delay in milliseconds before restarting (default: 0 = immediate)

### ColorHSL

HSL color representation.

**Properties:**
- `h: float`: Hue (0-360)
- `s: float`: Saturation (0-1)
- `l: float`: Lightness (0-1)

### ColorHSV

HSV color representation.

**Properties:**
- `h: float`: Hue (0-360)
- `s: float`: Saturation (0-1)
- `v: float`: Value (0-1)

### ColorPalette

Generated color palette.

**Properties:**
- `base: tuple[int, int, int]`: Base color the palette was generated from (RGB)
- `colors: list[tuple[int, int, int]]`: Generated palette colors (RGB)
- `mode: str`: Palette generation mode

### Bookmark

Terminal bookmark.

**Properties:**
- `id: int`: Bookmark ID
- `row: int`: Row index (negative for scrollback, 0+ for the visible screen)
- `label: str`: Bookmark label

### ClipboardHistoryEntry

Clipboard history entry with sync metadata.

**Properties:**
- `target: str`: Clipboard target this entry came from
- `content: str`: Clipboard content
- `timestamp: int`: Capture time (Unix epoch milliseconds)
- `source: str | None`: Optional origin description

### ClipboardSyncEvent

Clipboard synchronization event.

**Properties:**
- `target: str`: Clipboard target (e.g. `"system"`, `"terminal"`)
- `operation: str`: Sync operation kind (e.g. `"set"`, `"request"`)
- `content: str | None`: Clipboard content (`None` for clears and requests)
- `is_write: bool`: `True` for writes, `False` for reads
- `timestamp: int`: Event time (Unix epoch milliseconds)
- `is_remote: bool`: `True` if the sync originated from a remote host

### SearchMatch

Text search match result.

**Properties:**
- `row: int`: Row index (negative for scrollback, 0+ for the visible screen)
- `col: int`: Match start column
- `length: int`: Length of the match in characters; `col + length` can pass the end of the row when the match wraps
- `text: str`: Matched text

## Enumerations

### CursorStyle

Cursor display styles (DECSCUSR).

**Values:**
- `CursorStyle.BlinkingBlock`: Blinking block cursor (default)
- `CursorStyle.SteadyBlock`: Steady block cursor
- `CursorStyle.BlinkingUnderline`: Blinking underline cursor
- `CursorStyle.SteadyUnderline`: Steady underline cursor
- `CursorStyle.BlinkingBar`: Blinking bar/I-beam cursor
- `CursorStyle.SteadyBar`: Steady bar/I-beam cursor

### UnderlineStyle

Text underline styles.

**Values:**
- `UnderlineStyle.None` (attribute name is the Python keyword `None`; access via `getattr(UnderlineStyle, "None")` or integer value `0`): No underline
- `UnderlineStyle.Straight`: Straight underline
- `UnderlineStyle.Double`: Double underline
- `UnderlineStyle.Curly`: Curly underline (for spell check)
- `UnderlineStyle.Dotted`: Dotted underline
- `UnderlineStyle.Dashed`: Dashed underline

### Enum and config object protocols

Every exported enum is hashable and survives `copy.copy`, `copy.deepcopy` and `pickle`. So do `WidthConfig`, `NotificationConfig`, `CoprocessConfig`, `ScreenshotConfig` and `StreamingConfig`, except that pickling a `StreamingConfig` that holds an API key or TLS key raises `TypeError` (copying one works).

### ProgressState

Progress bar state (OSC 9;4).

**Values:**
- `ProgressState.Hidden`: Progress bar is hidden (state 0)
- `ProgressState.Normal`: Progress bar shows normal progress (state 1)
- `ProgressState.Error`: Progress bar shows error state (state 2)
- `ProgressState.Indeterminate`: Progress bar shows indeterminate/spinner state (state 3)
- `ProgressState.Warning`: Progress bar shows warning/paused state (state 4)

### SelectionMode

Text selection mode, as reported by a selection. `set_selection()` takes the mode as a string (`"character"`, `"line"` or `"block"`), not this enum.

**Values:**
- `SelectionMode.Character`: Character-wise selection
- `SelectionMode.Line`: Whole-line selection
- `SelectionMode.Block`: Rectangular column selection

### Named Progress Bars (OSC 934)

The terminal supports multiple concurrent named progress bars via OSC 934 sequences.

**Methods:**
- `named_progress_bars() -> dict[str, dict]`: Get all named progress bars as `{id: {id, state, percent, label}}`
- `get_named_progress_bar(id: str) -> dict | None`: Get a specific bar by ID
- `set_named_progress_bar(id: str, state: str = "normal", percent: int = 0, label: str | None = None)`: Create/update a bar
- `remove_named_progress_bar(id: str) -> bool`: Remove a bar (returns True if it existed)
- `remove_all_named_progress_bars()`: Remove all bars

**Events:**
- Event type: `"progress_bar_changed"` (subscribe with `set_event_subscription(["progress_bar_changed"])`)
- Event dict keys: `action` ("set"/"remove"/"remove_all"), `id`, `state`, `percent`, `label`

## StreamingServer Class

WebSocket streaming server for broadcasting terminal state to connected clients. Compiled into the PyPI wheels; in source builds available when the `streaming` feature is enabled (runtime check: `par_term_emu_core_rust._native.HAS_STREAMING`).

### Constructor

```python
StreamingServer(pty_terminal: PtyTerminal, addr: str, config: StreamingConfig | None = None)
```

Create a streaming server bound to `addr` (e.g., `"127.0.0.1:8080"`). Attaches the terminal's PTY writer (viewer input follows respawns and is recorded) and adds an output listener of its own, so a callback set on the terminal keeps receiving output and two servers can share one terminal. The server keeps the `PtyTerminal` and its child alive until `shutdown()` or until the server is dropped.

### Server Lifecycle

- `start()`: Start the server in a background thread (non-blocking). Raises `RuntimeError` in a process forked after the server was created: create the server in the process that starts it
- `shutdown(reason: str)`: Shutdown the server and disconnect all clients
- `client_count() -> int`: Get the number of connected clients
- `max_clients() -> int`: Get the maximum allowed clients
- `addr: str` (property, read-only): The address the server was bound to

### Event Polling

- `poll_resize() -> tuple[int, int] | None`: Poll for pending resize requests from clients

### PTY Input

- `send_input(data: bytes)`: Queue raw bytes for the default session's PTY on the same serialized path client input takes, so they reach the PTY in order with client keystrokes and under the same queue bound (`MAX_QUEUED_INPUT_BYTES` in total, with 64 bytes charged per queued chunk; input past it is dropped and counted). Bytes accepted while the session has no PTY writer are written only if one is attached by the time they reach the front of the queue, and are otherwise dropped and counted. Bytes accepted with a writer are still written after the session is closed; on a mux-backed session, what is still unwritten 2 s after teardown is dropped. Never blocks on the PTY. `PtyTerminal.write()` bypasses this queue and has no ordering relative to client input. Raises `RuntimeError` if the server has been stopped or has no default session.

### Broadcasting Methods

Methods for sending events to all connected clients:

- `send_output(data: str)`: Send terminal output data. Raises `RuntimeError` if the data is too large for one frame (about 9 MiB), or if the session's output queue is full (backpressure: the chunk was dropped, not delivered; poll `dropped_messages` and slow the producer). `send_output_blocking`/`send_output_lossy` variants exist on the Rust side only. The terminal's own output is not dropped on a full queue: it waits.
- `send_resize(cols: int, rows: int)`: Send terminal resize event
- `send_title(title: str)`: Send title change
- `send_bell()`: Send bell event
- `send_mode_changed(mode: str, enabled: bool)`: Send terminal mode change
- `send_graphics_added(row: int)`: Send graphics added event
- `send_hyperlink_added(url: str, row: int, col: int, id: str | None = None)`: Send hyperlink added event
- `send_user_var_changed(name: str, value: str, old_value: str | None = None)`: Send user variable change
- `send_cursor_position(col: int, row: int, visible: bool)`: Send cursor position update
- `send_badge_changed(badge: str | None = None)`: Send badge change event
- `send_pointer_shape_changed(shape: str | None = None)`: Send OSC 22 pointer shape change; `None` restores the client's own pointer
- `send_action_notify(trigger_id: int, title: str, message: str)`: Send trigger notification action
- `send_action_mark_line(trigger_id: int, row: int, label: str | None = None, color: tuple[int, int, int] | None = None)`: Send trigger mark line action
- `send_cwd_changed(new_cwd: str, old_cwd: str | None = None, hostname: str | None = None, username: str | None = None, timestamp: int = 0)`: Send working directory change event. The server computes and stamps `is_local` on the wire message from the OSC 7 hostname (SEC-128 rule)
- `send_trigger_matched(trigger_id: int, row: int, col: int, end_col: int, text: str, captures: list[str] = [], timestamp: int = 0)`: Send trigger match event
- `send_progress_bar_changed(action: str, id: str, state: ProgressState | None = None, percent: int | None = None, label: str | None = None)`: Send progress bar state change. `action` must be `"set"`, `"remove"`, or `"remove_all"`.

### Theme

- `create_theme_info(name: str, background: tuple, foreground: tuple, normal: list[tuple], bright: list[tuple]) -> dict`: Create a theme info dictionary for `encode_server_message("connected", theme=...)` (static method). It sets nothing on the server: viewers get the default colours and palette set on the terminal

### Example

```python
from par_term_emu_core_rust import PtyTerminal, StreamingServer, StreamingConfig

with PtyTerminal(80, 24) as term:
    term.spawn_shell()
    config = StreamingConfig(api_key="secret", enable_system_stats=True)
    server = StreamingServer(term, "127.0.0.1:8080", config)
    server.start()

    # Broadcast events
    server.send_cwd_changed("/home/user", hostname="myhost")
    server.send_trigger_matched(1, row=5, col=0, end_col=10, text="ERROR")
    server.send_progress_bar_changed("set", "build", percent=75, label="Building...")

    server.shutdown("Done")
```

## StreamingConfig Class

Configuration for the streaming server.

### Constructor

```python
StreamingConfig(
    max_clients: int = 1000,
    send_initial_screen: bool = True,
    keepalive_interval: int = 30,
    default_read_only: bool = True,
    initial_cols: int = 0,
    initial_rows: int = 0,
    enable_http: bool = False,
    web_root: str = "./web_term",
    max_clients_per_session: int = 0,
    input_rate_limit_bytes_per_sec: int = 1048576,
    enable_system_stats: bool = False,
    system_stats_interval_secs: int = 5,
    api_key: str | None = None,
    allow_api_key_in_query: bool = False,
    allowed_origins: list[str] | None = None,
    kitty_file_media: str = "temp_only",
    allow_pane_create: bool = False,
    csp_connect_origins: list[str] | None = None,
    allow_legacy_password_hashes: bool = False,
)
```

### Properties (getter/setter)

- `max_clients: int` - Maximum concurrent client connections
- `send_initial_screen: bool` - Send screen snapshot on connect
- `keepalive_interval: int` - Ping interval in seconds (0=disabled)
- `default_read_only: bool` - New clients read-only by default
- `enable_http: bool` - Enable HTTP static file serving
- `web_root: str` - Web root directory for static files
- `initial_cols: int` - Initial terminal columns (0=use terminal's current size)
- `initial_rows: int` - Initial terminal rows (0=use terminal's current size)
- `max_sessions: int` - Maximum concurrent terminal sessions (default 10; assign directly: `config.max_sessions = 10`). No effect with the Python `StreamingServer`, which serves only the `default` session
- `session_idle_timeout: int` - Idle session timeout in seconds (default 900; assign directly: `config.session_idle_timeout = 900`). No effect with the Python `StreamingServer`, which never reaps its `default` session
- `max_clients_per_session: int` - Maximum clients per session (0=unlimited)
- `input_rate_limit_bytes_per_sec: int` - Input rate limit in bytes/sec (default 1048576; 0=unlimited)
- `api_key: str | None` - API key for authenticating API routes (masked in `__repr__`)
- `allow_api_key_in_query: bool` - Allow API key authentication via query parameter (disabled by default for security)
- `allowed_origins: list[str] | None` - Allowed browser `Origin` values for WebSocket/CORS requests (CSRF defense, SEC-005); `None` uses the default policy (loopback + non-browser clients allowed, remote browser origins rejected)
- `enable_system_stats: bool` - Enable system resource statistics collection
- `system_stats_interval_secs: int` - System stats collection interval in seconds
- `kitty_file_media: str` - Kitty graphics file-media mode applied to every session terminal (SEC-101): `"temp_only"` (default) allows only a spec-named temp file, `"all"` also permits `t=f` reads of arbitrary paths, `"off"` refuses both. PTY output is untrusted
- `allow_pane_create: bool` - Let writable clients create real panes on the backing mux daemon (`pane_create_request`, default False; fail-closed). A request may carry an optional `name` (≤ 64 bytes, no control characters; otherwise refused with `pane_create_failed`), which names the created window
- `csp_connect_origins: list[str] | None` - Opt-in HTTPS origins appended to the CSP's connect-src so a custom web root can fetch public APIs directly; each value must be the strict `https://host[:port]` form, anything else raises ValueError naming the origin (default None; `blob:` is baseline in connect-src)
- `allow_legacy_password_hashes: bool` - Accept legacy `{SHA}`/`$apr1$` htpasswd hashes for Basic Auth (SEC-002, default False = refused outright, indistinguishable from a wrong password on the wire). Opt-in verifies them with a loud once-per-process deprecation warning; removal targeted 0.91.0. bcrypt hashes are always accepted
- `tls_enabled: bool` - Check if TLS is configured (read-only)

### TLS Methods

- `set_tls_from_files(cert_path: str, key_path: str)`: Configure TLS from separate cert and key files
- `set_tls_from_pem(pem_path: str)`: Configure TLS from combined PEM file
- `disable_tls()`: Disable TLS

## Streaming Functions

These functions are available when the `streaming` feature is enabled. They encode and decode protobuf messages for the streaming terminal server protocol.

### encode_server_message

```python
encode_server_message(message_type: str, **kwargs) -> bytes
```

Raises `ValueError` for an integer out of range for its field, an unknown keyword, or a message too large to decode.

Encode a server message into binary protobuf format.

**Supported message types:**

| Message Type | Required kwargs | Description |
|---|---|---|
| `"output"` | `data` | Terminal output data. Optional: `timestamp`, `damage_generation` |
| `"resize"` | `cols`, `rows` | Terminal resize event |
| `"title"` | `title` | Title change |
| `"bell"` | *(none)* | Bell event |
| `"pong"` | *(none)* | Ping response |
| `"connected"` | `cols`, `rows`, `session_id`, `initial_screen`, `theme` | Connection acknowledgement. Optional: `badge`, `faint_text_alpha`, `cwd`, `modify_other_keys`, `client_id`, `readonly`, `pointer_shape`, `pane_create_allowed`, `cwd_hostname`, `cwd_is_local`, `pane_resize_reflow`, `drop_cell_supported` |
| `"error"` | `message`, `code` | Error message |
| `"shutdown"` | `reason` | Server shutdown |
| `"cursor"` | `col`, `row`, `visible` | Cursor position update |
| `"refresh"` | `cols`, `rows`, `screen_content` | Full screen refresh |
| `"action_notify"` | `trigger_id`, `title`, `message` | Trigger notification action |
| `"action_mark_line"` | `trigger_id`, `row`, `label`, `color` | Trigger mark line action |
| `"mode_changed"` | `mode`, `enabled` | Terminal mode change |
| `"graphics_added"` | `row`, `format` | Graphics added event |
| `"hyperlink_added"` | `url`, `row`, `col`, `id` | Hyperlink added event |
| `"badge_changed"` | `badge` | Badge change event |
| `"selection_changed"` | `start_col`, `start_row`, `end_col`, `end_row`, `text`, `mode`, `cleared` | Selection change event |
| `"clipboard_sync"` | `operation`, `content`, `target` | Clipboard sync event |
| `"shell_integration"` | `event_type`, `command`, `exit_code`, `timestamp`, `cursor_line` | Shell integration event |
| `"cwd_changed"` | `new_cwd`, `old_cwd`, `hostname`, `username`, `is_local`, `timestamp` | Working directory changed |
| `"trigger_matched"` | `trigger_id`, `row`, `col`, `end_col`, `text`, `captures`, `timestamp` | Trigger pattern matched |
| `"user_var_changed"` | `name`, `value`, `old_value` | User variable changed (OSC 1337 SetUserVar or a trigger's `set_variable` action) |
| `"progress_bar_changed"` | `action`, `id`, `state`, `percent`, `label` | Named progress bar changed (OSC 934) |
| `"file_transfer_started"` | `id`, `direction`, `filename`, `total_bytes` | A file download or upload has begun |
| `"file_transfer_progress"` | `id`, `bytes_transferred`, `total_bytes` | Progress update during multipart transfer |
| `"file_transfer_completed"` | `id`, `filename`, `size` | Transfer finished successfully |
| `"file_transfer_failed"` | `id`, `reason` | Transfer failed (decode error, size exceeded, cancelled) |
| `"upload_requested"` | `format` | Host requested a file upload (e.g., `"tgz"`) |
| `"screen_cleared"` | `include_scrollback`, `lines_dropped`, `screen_top_row`, `alternate` | Screen or scrollback cleared (`True` if scrollback was cleared: ED 3J, which keeps the screen, or `ESC c`). `lines_dropped` is the scrollback length that is gone and `screen_top_row` the absolute row of the screen's first row before the clear. Both are 0 when the history was kept. `alternate` is `True` when the alternate screen was erased; ED 3J and `ESC c` are the main screen's. `CSI 3 J` on the alternate screen clears nothing and raises no event |
| `"system_stats"` | *(none — server-generated)* | System resource statistics (CPU, memory, disk, network) |
| `"zone_opened"` | `zone_id`, `zone_type`, `abs_row_start` | Semantic zone opened |
| `"zone_closed"` | `zone_id`, `zone_type`, `abs_row_start`, `abs_row_end`, `exit_code` | Semantic zone closed |
| `"zone_scrolled_out"` | `zone_id`, `zone_type` | A zone left the scrollback, or a program deleted all of its lines |
| `"environment_changed"` | `key`, `value`, `old_value` | Environment variable changed |
| `"remote_host_transition"` | `hostname`, `username`, `old_hostname`, `old_username` | Remote host changed |
| `"sub_shell_detected"` | `depth`, `shell_type` | Sub-shell depth changed |
| `"semantic_snapshot"` | `snapshot_json` | Semantic snapshot as a JSON string |
| `"pane_size_status"` | `cols`, `rows`, `column_viewer`, `row_viewer` | Mirrored pane size and the viewers that limit it |
| `"viewer_presence"` | `count`, `viewers` | Number and names of connected viewers |
| `"pointer_shape_changed"` | `shape` | Mouse pointer shape changed (OSC 22) |
| `"inline_image"` | `image_id`, `pane_id`, `format`, `width`, `height`, `data`, `col`, `row`, `pane`, `cols`, `rows` | Inline image |
| `"upload_started"` | `upload_id` | Upload started |
| `"upload_finished"` | `upload_id`, `path`, `error` | Upload finished |
| `"mux_tree_snapshot"` | *(none — server-generated)* | par-mux workspace tree |
| `"agent_roster"` | *(none — server-generated)* | par-mux agent roster |
| `"agent_state_changed"` | *(none — server-generated)* | One agent's state changed or its pane was released |
| `"pane_process_state"` | `pane_id`, `state`, `exit_code` | Pane process state changed |
| `"pane_created"` | `correlation_id`, `session_id`, `window_id`, `pane_id` | Reply to a `pane_create_request` |
| `"cell_borders"` | *(none — server-generated)* | Cell border sets and rows |
| `"cell_border_rows"` | *(none — server-generated)* | Changed cell border rows |

**Example:**
```python
from par_term_emu_core_rust import encode_server_message

msg = encode_server_message("output", data="Hello, world!")
msg = encode_server_message("cwd_changed", new_cwd="/home/user", hostname="server1")
msg = encode_server_message(
    "trigger_matched",
    trigger_id=1,
    row=5,
    col=0,
    end_col=10,
    text="error",
    captures=["error"],
    timestamp=1234567890,
)
msg = encode_server_message(
    "progress_bar_changed",
    action="set",
    id="dl-1",
    state="normal",
    percent=50,
    label="Downloading",
)
```

### decode_server_message

```python
decode_server_message(data: bytes) -> dict
```

Decode a binary protobuf server message into a Python dict with a `"type"` key and message-specific fields. A compressed frame may decompress to at most 64 MiB; `decode_client_message` accepts at most 9 MiB.

**Agent dict:** each item of `agent_roster`'s `agents`, and `agent_state_changed`'s `agent`, holds `pane_id`, `agent`, `state`, `source`, `reason`, `workspace`, `project`, `pane_label`, `last_activity_at`, `last_report_at`, `last_input_at`, `viewer_count`, `last_viewed_at`, `cpu_ms` and `stalled`. `workspace`, `project` and `pane_label` are empty strings when unknown.

**`connected` theme:**

`theme` is `None` when the server sends none, else a dict with `name` (`str`), `background` and `foreground` (`(r, g, b)` tuples), and `normal` and `bright` (lists of eight `(r, g, b)` tuples). `encode_server_message("connected", theme=...)` takes the same dict.

**`system_stats` message fields:**

When `type` is `"system_stats"`, the dict contains the fields below. `cpu`, `memory`, `disks`, `networks` and `load_average` are absent from the dict when the host has no value, so read them with `msg.get()`. The other fields are always present and are `None` when unknown.

| Field | Type | Description |
|---|---|---|
| `cpu` | `dict` | `overall_usage_percent`, `physical_core_count`, `per_core_usage_percent`, `brand`, `frequency_mhz` |
| `memory` | `dict` | `total_bytes`, `used_bytes`, `available_bytes`, `swap_total_bytes`, `swap_used_bytes` |
| `disks` | `list[dict]` | Each: `name`, `mount_point`, `total_bytes`, `available_bytes`, `kind`, `file_system`, `is_removable` |
| `networks` | `list[dict]` | Each: `name`, `received_bytes`, `transmitted_bytes`, `total_received_bytes`, `total_transmitted_bytes`, `packets_received`, `packets_transmitted`, `errors_received`, `errors_transmitted` |
| `load_average` | `dict` | `one_minute`, `five_minutes`, `fifteen_minutes` |
| `hostname` | `str \| None` | System hostname |
| `os_name` | `str \| None` | Operating system name |
| `os_version` | `str \| None` | OS version string |
| `kernel_version` | `str \| None` | Kernel version string |
| `uptime_secs` | `int \| None` | System uptime in seconds |
| `timestamp` | `int \| None` | Unix epoch milliseconds |

### encode_client_message

```python
encode_client_message(message_type: str, **kwargs) -> bytes
```

Raises `ValueError` for an integer out of range for its field, an unknown keyword, or a message too large to decode.

Encode a client message to the binary protobuf wire format the server accepts on the WebSocket.

**Args:**
- `message_type`: Client message type string, from the table below. Unknown types raise `RuntimeError` listing the valid types.
- `**kwargs`: Message-specific fields (e.g. `data="ls\r"` for input, `cols=80, rows=24` for resize). The `data` of `"input"` takes `bytes` or `bytearray`, sent unchanged, or `str`, sent as UTF-8.

**Returns:** The protobuf-encoded bytes.

**Raises:**
- `RuntimeError`: If the type is unknown, encoding fails, or the streaming feature is not enabled.

**Types and fields.** These names are also what `decode_client_message` returns. They differ from the protobuf names in [STREAMING.md](STREAMING.md) for `focus_change`, `selection_request` and `clipboard_request`.

| Type | Fields |
|---|---|
| `"viewer_identity"` | `kind` |
| `"input"` | `data` |
| `"resize"` | `cols` (default 80), `rows` (default 24) |
| `"ping"` | none |
| `"refresh"` | none |
| `"subscribe"` | `events` |
| `"mouse"` | `col`, `row`, `button`, `shift`, `ctrl`, `alt`, `event_type` |
| `"focus_change"` | `focused` (default `True`) |
| `"paste"` | `content` |
| `"selection_request"` | `start_col`, `start_row`, `end_col`, `end_row`, `mode` (default `"chars"`) |
| `"clipboard_request"` | `operation`, `content`, `target` |
| `"snapshot_request"` | `scope` (default `"visible"`), `max_commands` |
| `"upload_begin"` | `filename`, `total_bytes` |
| `"upload_chunk"` | `data` |
| `"upload_commit"` | `drop_col`, `drop_row` |
| `"upload_abort"` | none |
| `"mux_tree_request"` | none |
| `"pane_create_request"` | `correlation_id`, `session_id`, `name` |
| `"cell_border_support"` | `features` (default `""`) |

```python
data = encode_client_message("input", data="ls\r")
data = encode_client_message("resize", cols=120, rows=40)
```

### decode_client_message

```python
decode_client_message(data: bytes) -> dict
```

Decode a binary protobuf client message into a Python dict with a `"type"` key and message-specific fields (the inverse of `encode_client_message`).

**Raises:**
- `RuntimeError`: If decoding fails or the streaming feature is not enabled.

## Instant Replay

Cell-level terminal snapshots with input-stream delta recording and timeline navigation. Allows reconstructing exact terminal state at any point in history.

### Snapshot Capture (Rust)

#### TerminalSnapshot

Complete capture of terminal state at a point in time. Defined in `crates/par-term-emu-core/src/terminal/replay_snapshot.rs`.

**Fields:**
- `timestamp` (`u64`): Unix timestamp in milliseconds when the snapshot was captured
- `cols` / `rows` (`usize`): Terminal dimensions
- `grid` / `alt_grid` (`GridSnapshot`): Primary and alternate screen grid snapshots
- `alt_screen_active` (`bool`): Whether the alternate screen is active
- `sealed_zone` (`Option<SealedZone>`): The primary zone `CSI 2 J` cut back to the history, as its `id` and whether it is `finished` (takes no further `OSC 133;D` result). Omitted from serialization when `None`, and a file without it reads as no cut zone. A restore ignores an id that names no primary zone. A struct literal of `TerminalSnapshot` must set the field
- `cursor` / `alt_cursor` / `saved_cursor` (`Cursor`): Cursor states
- `fg` / `bg` / `underline_color`: Current drawing colors
- `flags` (`CellFlags`): Current cell attribute flags
- `saved_fg` / `saved_bg` / `saved_underline_color` / `saved_flags`: Saved drawing state
- `border_sets` (`Vec<BorderSet>`): The interned cell border table in id order (`border_sets[id - 1]`); omitted from serialization when empty, and a file without it reads as no borders
- `border_id` / `saved_border_id` (`u32`): The current and DECSC-saved cell border pen ids (0 = empty pen); omitted from serialization when 0
- `title` (`String`): Terminal title
- Terminal modes: `auto_wrap`, `origin_mode`, `insert_mode`, `reverse_video`, `line_feed_new_line_mode`, `application_cursor`, `application_keypad`, `bracketed_paste`, `focus_tracking`, `mouse_mode`, `mouse_encoding`, `use_lr_margins`, `left_margin`, `right_margin`, `keyboard_flags`, `modify_other_keys_mode`, `char_protected`, `bold_brightening`
- `scroll_region_top` / `scroll_region_bottom` (`usize`): Scroll region bounds
- `tab_stops` (`Vec<bool>`): Tab stop positions
- `pending_wrap` (`bool`): Delayed wrap flag
- `estimated_size_bytes` (`usize`): Approximate memory footprint

**Methods:**
- `estimate_size() -> usize`: Calculate the memory footprint of this snapshot

#### GridSnapshot

Snapshot of a single grid (primary or alternate screen). Defined in `crates/par-term-emu-core/src/grid/snapshot.rs` and re-exported from `terminal/replay_snapshot.rs`.

**Fields:**
- `cells` (`Vec<Cell>`): Visible screen cells (row-major, cols * rows)
- `scrollback_cells` (`Vec<Cell>`): Scrollback cells, flattened one line per `cols` cells, oldest first (short lines are right-padded)
- `scrollback_lines` / `max_scrollback` (`usize`): Scrollback state
- `cols` / `rows` (`usize`): Grid dimensions
- `wrapped` / `scrollback_wrapped` (`Vec<bool>`): Line-wrap flags
- `zones` (`Vec<Zone>`): Semantic zones
- `total_lines_scrolled` (`usize`): Total lines ever scrolled into scrollback

#### Terminal Methods

- `capture_snapshot() -> TerminalSnapshot`: Capture a complete cell-level snapshot of terminal state including grids, cursors, colors, attributes, modes, scroll regions, and tab stops.
- `restore_from_snapshot(snapshot: TerminalSnapshot)`: Restore terminal state from a previously captured snapshot. Replaces the screen, cursor, and mode state wholesale; the terminal is resized to the snapshot's dimensions if they differ.

### SnapshotManager

Manages a rolling buffer of terminal snapshots with size-based eviction and input-stream recording. Defined in `crates/par-term-emu-core/src/terminal/snapshot_manager.rs`.

**Constants:**
- `DEFAULT_MAX_MEMORY_BYTES`: 4 MiB
- `DEFAULT_SNAPSHOT_INTERVAL_SECS`: 30 seconds

#### Constructor

- `new(max_memory_bytes: usize, snapshot_interval: Duration) -> SnapshotManager`
- `with_defaults() -> SnapshotManager`: Creates a manager with 4 MiB budget and 30-second interval

#### Snapshot Operations

- `take_snapshot(&mut self, terminal: &Terminal) -> usize`: Capture a snapshot and append it. Returns the new entry index. Evicts oldest entries if over budget.
- `record_input(&mut self, bytes: &[u8])`: Append input bytes to the most recent entry. No-op if disabled or empty.
- `reconstruct_at(entry_index: usize, byte_offset: usize) -> Option<Terminal>`: Reconstruct terminal state by restoring a snapshot and replaying `input_bytes[..byte_offset]`.
- `find_entry_for_timestamp(timestamp: u64) -> Option<usize>`: Binary search for the entry whose timestamp is closest to (but not after) the given Unix-millisecond timestamp.

#### Query Methods

- `entry_count() -> usize`: Number of stored entries
- `get_entry(index: usize) -> Option<&SnapshotEntry>`: Get entry at index
- `memory_usage() -> usize`: Current total memory usage
- `max_memory() -> usize`: Maximum memory budget
- `snapshot_interval() -> Duration`: Current snapshot interval
- `time_range() -> Option<(u64, u64)>`: Oldest and newest snapshot timestamps
- `should_snapshot() -> bool`: Whether enough time has elapsed for a new snapshot
- `is_enabled() -> bool`: Whether the manager is enabled

#### Configuration

- `set_max_memory(max_bytes: usize)`: Set memory budget (triggers eviction if needed)
- `set_snapshot_interval(interval: Duration)`: Set snapshot interval
- `set_enabled(enabled: bool)`: Enable or disable the manager
- `clear()`: Clear all entries and reset memory tracking

#### SnapshotEntry

A single entry in the snapshot ring buffer.

- `snapshot` (`TerminalSnapshot`): The captured terminal state
- `input_bytes` (`Vec<u8>`): Bytes fed to `Terminal::process()` after this snapshot
- `size_bytes() -> usize`: Total memory footprint of this entry

### ReplaySession

Timeline navigation for replay. Creates an independent copy of snapshot data and allows seeking through terminal history. Defined in `crates/par-term-emu-core/src/terminal/replay.rs`.

#### Constructor

- `new(manager: &SnapshotManager) -> Option<ReplaySession>`: Create a session starting at the end of the timeline. Returns `None` if the manager is empty.

#### Navigation

All navigation methods return a `SeekResult` enum (`Ok`, `AtStart`, `AtEnd`, `Empty`).

- `seek_to(entry_index: usize, byte_offset: usize) -> SeekResult`: Seek to a specific position (values are clamped to valid ranges)
- `seek_to_timestamp(timestamp: u64) -> SeekResult`: Seek to the entry closest to the given timestamp
- `seek_to_start() -> SeekResult`: Seek to the beginning of the timeline
- `seek_to_end() -> SeekResult`: Seek to the end of the timeline
- `step_forward(n_bytes: usize) -> SeekResult`: Step forward by N bytes in the input stream (crosses entry boundaries)
- `step_backward(n_bytes: usize) -> SeekResult`: Step backward by N bytes in the input stream (crosses entry boundaries)
- `next_entry() -> SeekResult`: Navigate to the start of the next entry
- `previous_entry() -> SeekResult`: Navigate to the start of the previous entry

#### Query

- `current_frame() -> &Terminal`: Reconstructed terminal at the current position
- `current_index() -> usize`: Current entry index
- `current_byte_offset() -> usize`: Byte offset within the current entry
- `total_entries() -> usize`: Total number of entries
- `current_timestamp() -> u64`: Timestamp of the current entry's snapshot

### Instant Replay Python Binding

- `capture_replay_snapshot() -> dict`: Capture a cell-level snapshot of terminal state and return metadata

**Returns:** dict with keys:
- `timestamp` (`int`): Unix timestamp in milliseconds
- `cols` (`int`): Terminal width in columns
- `rows` (`int`): Terminal height in rows
- `estimated_size_bytes` (`int`): Approximate memory footprint in bytes

```python
term = Terminal(80, 24)
term.process(b"Hello, world!")
info = term.capture_replay_snapshot()
print(f"Snapshot at {info['timestamp']}, size: {info['estimated_size_bytes']} bytes")
# Snapshot at 1707000000000, size: 47232 bytes
```

## C-Compatible FFI

The library provides a C-compatible FFI layer for embedding the terminal emulator in C/C++ applications. All types use `#[repr(C)]` for ABI stability, pinned by `_Static_assert`s against the Rust side. The authoritative reference is the cbindgen-generated header `include/terminal_core.h` (regenerate with `make ffi-header`; the `TERM_*` constants and layout asserts live in the hand-written `terminal_core_layout.h`) — see the [FFI Guide](FFI_GUIDE.md) for the full surface (lifecycle, the damage-driven render loop, key encoding, snapshots, observers, and the `make xcframework` iOS build).

Every function of the C surface carries the `ptec_` prefix. The [FFI Guide's "ABI Version" section](FFI_GUIDE.md#abi-version) has the version table and v3 migration notes.

### SharedCell

A frozen cell value with text, colors, and attributes.

| Field | Type | Description |
|---|---|---|
| `text` | `[u8; 4]` | UTF-8 bytes of the base character (up to 4 bytes); the full cluster comes from `ptec_terminal_read_cell_grapheme` when `TERM_ATTR_HAS_COMBINING` is set |
| `text_len` | `u8` | Number of valid bytes in `text` |
| `fg_r`, `fg_g`, `fg_b` | `u8` | Foreground display color: live palette, OSC 10 default, bold brightening |
| `bg_r`, `bg_g`, `bg_b` | `u8` | Background display color: live palette, OSC 11 default |
| `attrs` | `u16` | `TERM_CELL_*` attributes (bits 0-11) plus `TERM_ATTR_DEFAULT_FG`, `TERM_ATTR_DEFAULT_BG`, `TERM_ATTR_HAS_COMBINING`, `TERM_ATTR_HAS_BORDERS` (bits 12-15) |
| `width` | `u8` | Display width of the character (typically 1 or 2) |

The colors come from the Rust resolvers the Python readbacks share:

- `Terminal::resolve_color(&Color) -> (u8, u8, u8)` resolves one color through the live ANSI palette (OSC 4 / `set_ansi_palette_color` for the 16 base slots, the fixed tables for the 256-color cube, grayscale and RGB).
- `Terminal::resolve_cell_colors(&Cell) -> ResolvedCellColors` resolves a cell for display. A default cell resolves through the OSC 10/11 colors and is flagged `default_fg`/`default_bg`. Bold brightening applies, then `resolve_color`. Reverse, dim and hidden are left to the renderer. The Python `get_fg_color`, `get_bg_color`, `get_line_cells`, `scrollback_line` and `create_snapshot` use it too.

### SharedState

A frozen snapshot of the full terminal state, allocated on the heap.

| Field | Type | Description |
|---|---|---|
| `cols` | `u32` | Number of columns |
| `rows` | `u32` | Number of rows |
| `cursor_col` | `u32` | Cursor column (0-indexed) |
| `cursor_row` | `u32` | Cursor row (0-indexed) |
| `cursor_visible` | `bool` | Whether the cursor is visible |
| `alt_screen_active` | `bool` | Whether the alternate screen buffer is active |
| `mouse_mode` | `u8` | Mouse tracking mode (0=Off, 1=X10, 2=Normal, 3=ButtonEvent, 4=AnyEvent) |
| `title` | `*mut c_char` | Null-terminated title string (owned) |
| `title_len` | `u32` | Length of the title string in bytes (excluding NUL) |
| `cwd` | `*mut c_char` | Null-terminated CWD string (owned), or null |
| `cwd_len` | `u32` | Length of the CWD string in bytes (excluding NUL; 0 if cwd is null) |
| `cells` | `*mut SharedCell` | Row-major cell array of `cols * rows` entries (owned) |
| `cell_count` | `u32` | Number of cells in the array |
| `scrollback_lines` | `u32` | Lines currently in the scrollback buffer (0 while the alternate screen is active) |
| `total_lines` | `u32` | Total lines (visible grid + scrollback) |

### C API Functions

```c
// Get a frozen snapshot of the terminal state.
// Returns a heap-allocated SharedState that must be freed with ptec_terminal_free_state().
SharedState* ptec_terminal_get_state(const Terminal* term);

// Free a SharedState previously returned by ptec_terminal_get_state().
void ptec_terminal_free_state(SharedState* state);

// Register a C observer via vtable. Returns an observer ID (0 on error).
uint64_t ptec_terminal_add_observer(Terminal* term, TerminalObserverVtable vtable);

// Remove a previously registered observer by ID. Returns true if found.
bool ptec_terminal_remove_observer(Terminal* term, uint64_t id);
```

### TerminalObserverVtable

A C function-pointer table for receiving terminal events. The five text callbacks receive a `user_data` pointer and a Debug-formatted event text (valid only for the duration of the callback). That text is diagnostic, has no stable format and is not JSON, so parse it only for logging. `on_event_v2` receives a structured `TermEvent`: a `TERM_EVENT_*` kind plus a length-delimited JSON payload keyed like the Python event dicts. Callbacks fire inline while the terminal processes input and must not re-enter any `ptec_terminal_*` function on the same handle.

```c
typedef struct {
    // Called for OSC 133 shell-integration zone lifecycle events (ZoneOpened/Closed/ScrolledOut)
    void (*on_zone_event)(void* user_data, const char* event_text);     // optional
    // Called for shell integration events (prompt/command start/finish)
    void (*on_command_event)(void* user_data, const char* event_text);  // optional
    // Called for environment change events (CWD, hostname, username)
    void (*on_environment_event)(void* user_data, const char* event_text); // optional
    // Called for screen-related events (title, bell, resize, clear, graphics, file transfers, etc.)
    void (*on_screen_event)(void* user_data, const char* event_text);   // optional
    // Called for ALL events (catch-all, fires in addition to the specific callbacks above)
    void (*on_event)(void* user_data, const char* event_text);          // optional
    // Called for ALL events with the structured TermEvent (ABI v4)
    void (*on_event_v2)(void* user_data, const TermEvent* event);       // optional
    // Opaque user data passed to every callback
    void* user_data;
} TerminalObserverVtable;

typedef struct {
    uint16_t kind;           // TERM_EVENT_* code
    uint16_t _pad;           // reserved, 0
    uint32_t payload_len;    // bytes in payload
    const uint8_t* payload;  // UTF-8 JSON object, not NUL-terminated
} TermEvent;
```

## See Also

- [VT Sequences Reference](VT_SEQUENCES.md) - Complete list of supported ANSI/VT sequences
- [Advanced Features](ADVANCED_FEATURES.md) - Detailed feature documentation
- [Examples](../examples/) - Usage examples and demonstrations
