# Terminal Core Configuration Reference

Comprehensive reference for par-term-emu-core-rust terminal emulator configuration options, modes, and settings.

This document covers the **terminal core configuration** (Rust library internals) for the par-term-emu terminal emulator. For TUI application settings, see the [par-term-emu-tui-rust project](https://github.com/paulrobello/par-term-emu-tui-rust).

## Table of Contents

- [Overview](#overview)
- [Terminal Construction](#terminal-construction)
- [Runtime Configuration](#runtime-configuration)
- [Terminal Modes](#terminal-modes)
- [Core Mouse Configuration](#core-mouse-configuration)
- [Core Security Settings](#core-security-settings)
- [Sixel Resource Limits](#sixel-resource-limits)
- [Keyboard Protocol](#keyboard-protocol)
- [Where par-mux Settings Live](#where-par-mux-settings-live)
- [Color Configuration](#color-configuration)
- [Screenshot Configuration](#screenshot-configuration)
- [Terminal Notification Configuration](#terminal-notification-configuration)
- [Configuration Validation](#configuration-validation)
- [Configuration Best Practices](#configuration-best-practices)
- [Common Configuration Patterns](#common-configuration-patterns)
- [Environment Variables](#environment-variables)
- [Related Documentation](#related-documentation)

---

## Overview

The par-term-emu-core-rust library provides low-level terminal emulation with VT100/VT220/VT320/VT420/VT520 compatibility. Configuration is done programmatically via the Python or Rust API, or dynamically via escape sequences.

**Configuration layers:**
- **Terminal Core** (this document): Low-level terminal emulator settings (dimensions, modes, protocols)
- **TUI Layer**: Application-level settings for the TUI (see [par-term-emu-tui-rust](https://github.com/paulrobello/par-term-emu-tui-rust))
- **par-mux daemon/attach**: the multiplexer's `config.toml` — all `[daemon]` and `[client]` keys — is documented in [MUX.md, Configuration file](MUX.md#configuration-file), not here; the handful of `[client]` keys that interact with terminal behavior are summarized under [Where par-mux Settings Live](#where-par-mux-settings-live)

**Key Distinction**: Core settings control the *terminal emulation behavior* (VT modes, color parsing, escape sequences), while TUI settings control the *application experience* (selection, clipboard, themes).

---

## Terminal Construction

These parameters must be provided when creating a new Terminal instance.

### Required Parameters

| Parameter | Type | Constraints | Description |
|-----------|------|-------------|-------------|
| `cols` | `usize` | > 0 | Number of columns (terminal width) |
| `rows` | `usize` | > 0 | Number of rows (terminal height) |

### Optional Parameters

| Parameter | Type | Default | Constraints | Description |
|-----------|------|---------|-------------|-------------|
| `scrollback` | `usize` | 10000 | ≥ 0 | Maximum scrollback buffer size (0 = disabled) |

**Python Example:**
```python
from par_term_emu_core_rust import Terminal

# Create 80x24 terminal with default scrollback
term = Terminal(cols=80, rows=24)

# Create with custom scrollback
term = Terminal(cols=120, rows=40, scrollback=5000)

# Disable scrollback
term = Terminal(cols=80, rows=24, scrollback=0)
```

**Location:** `Terminal` struct in `crates/par-term-emu-core/src/terminal/mod.rs` and Python bindings in `src/python_bindings/terminal/mod.rs`

---

## Runtime Configuration

These settings can be queried or modified after terminal creation.

### Display Properties

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `pixel_width` | `usize` | `cols * 10` | Pixel width for XTWINOPS 14 reporting |
| `pixel_height` | `usize` | `rows * 20` | Pixel height for XTWINOPS 14 reporting |
| `title` | `String` | `""` | Window/icon title (set via OSC 0/2) |

**Usage:**
- These are typically set automatically by the terminal emulator host
- `title` is updated via OSC 0/2 escape sequences
- Pixel dimensions are used for XTWINOPS size reporting

### Scroll Region Configuration

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `scroll_region_top` | `usize` | 0 | Top of scrolling region (0-indexed) |
| `scroll_region_bottom` | `usize` | `rows - 1` | Bottom of scrolling region (0-indexed) |
| `left_margin` | `usize` | 0 | Left column margin (DECLRMM) |
| `right_margin` | `usize` | `cols - 1` | Right column margin (DECLRMM) |

**Notes:**
- Set via `CSI r` (DECSTBM) for top/bottom margins
- Set via `CSI s` (DECSLRM) for left/right margins (requires DECLRMM mode)
- Affects scrolling behavior and cursor movement in origin mode

---

## Terminal Modes

These modes control terminal behavior and are typically set via escape sequences.

### Display Modes

| Mode | VT Sequence | Default | Description |
|------|-------------|---------|-------------|
| Auto Wrap | `CSI ? 7 h/l` (DECAWM) | `true` | Automatic line wrapping at right margin |
| Origin Mode | `CSI ? 6 h/l` (DECOM) | `false` | Cursor addressing relative to scroll region |
| Sixel Display Mode | `CSI ? 80 h/l` (DECSDM) | `false` | Sixel graphics paint at the home position without scrolling |

### Cursor Modes

| Mode | VT Sequence | Default | Description |
|------|-------------|---------|-------------|
| Application Cursor Keys | `CSI ? 1 h/l` (DECCKM) | `false` | Application vs normal cursor key mode |
| Cursor Visibility | `CSI ? 25 h/l` (DECTCEM) | `true` | Show/hide cursor |

### Editing Modes

| Mode | VT Sequence | Default | Description |
|------|-------------|---------|-------------|
| Insert Mode | `CSI 4 h/l` (IRM) | `false` | Insert vs replace mode for character input |
| Line Feed Mode | `CSI 20 h/l` (LNM) | `false` | LF does CR+LF (true) vs LF only (false) |
| Character Protection | `CSI Ps " q` (DECSCA) | `false` | 1 marks written characters protected; 0/2 clears protection |
| Attribute Change Extent | `CSI Ps * x` (DECSACE) | `2` | 0/1: stream mode, 2: rectangle mode (default) |

**Notes:**
- DECSACE controls how SGR attributes apply in rectangular operations
- Stream mode (0/1): attributes change affects character stream
- Rectangle mode (2): attributes apply only within rectangle bounds

### Screen Modes

| Mode | VT Sequence | Default | Description | Notes |
|------|-------------|---------|-------------|-------|
| Alternate Screen | `CSI ? 47 h/l` | `false` | Switch to/from alternate screen buffer | Preserves the alternate screen's prior contents |
| Alternate + Clear | `CSI ? 1047 h/l` | `false` | Switch to/from alternate screen buffer | Clears the alternate screen on entry and exit |
| Alternate + Save Cursor | `CSI ? 1049 h/l` | `false` | Alt screen + cursor save/restore | Clears the alternate screen on entry |

### Margin Modes

| Mode | VT Sequence | Default | Description |
|------|-------------|---------|-------------|
| Left/Right Margin Mode | `CSI ? 69 h/l` (DECLRMM) | `false` | Enable left/right margin support |

**Note:** DECSLRM (`CSI s`) only works when DECLRMM is enabled.

### Update Modes

| Mode | VT Sequence | Default | Description |
|------|-------------|---------|-------------|
| Bracketed Paste | `CSI ? 2004 h/l` | `false` | Wrap pasted content in escape sequences |
| Synchronized Updates | `CSI ? 2026 h/l` | `false` | Batch screen updates for flicker-free rendering |

### Advanced VT Settings

These settings control VT conformance and terminal bell behavior:

| Setting | Type | Default | VT Sequence | Description |
|---------|------|---------|-------------|-------------|
| Conformance Level | `u16` | VT520 | `CSI 6x ; y " p` | VT100/VT220/VT320/VT420/VT520 conformance level |
| Warning Bell Volume | `u8` | 4 | `CSI Ps SP t` (DECSWBV) | Volume for warning bells (0=off, 1-8=volume) |
| Margin Bell Volume | `u8` | 4 | `CSI Ps SP u` (DECSMBV) | Volume for margin bells (0=off, 1-8=volume) |

**Python API:**
```python
# Set conformance level (1-5 or 61-65: 1 or 61=VT100, ..., 5 or 65=VT520)
term.set_conformance_level(5)  # VT520

# Configure bell volumes
term.set_warning_bell_volume(5)  # Medium volume
term.set_margin_bell_volume(3)  # Low volume
```

**Notes:**
- Conformance level affects which VT features are available
- Higher levels include features from lower levels
- `c1_mode` is accepted for compatibility and ignored; the terminal does not track 7-bit/8-bit C1 mode
- Bell volumes are legacy VT features, separate from NotificationConfig

---

## Core Mouse Configuration

### Mouse Tracking Modes

| Mode | VT Sequence | Default | Description |
|------|-------------|---------|-------------|
| X10 Mouse | `CSI ? 9 h/l` | Off | Report button press only |
| Normal Mouse | `CSI ? 1000 h/l` | Off | Report press and release |
| Button Event Mouse | `CSI ? 1002 h/l` | Off | Report press, release, and drag |
| Any Event Mouse | `CSI ? 1003 h/l` | Off | Report all mouse motion |

**Mouse Mode Values:**
- `MouseMode::Off` - No mouse tracking
- `MouseMode::X10` - Press only
- `MouseMode::Normal` - Press + release
- `MouseMode::ButtonEvent` - Press + release + drag
- `MouseMode::AnyEvent` - All motion

**Implementation:** See `MouseMode` enum in `crates/par-term-emu-core/src/mouse.rs` and usage in `Terminal` struct

### Mouse Encoding Modes

| Encoding | VT Sequence | Default | Description |
|----------|-------------|---------|-------------|
| Default (X11) | - | Yes | Classic X11 encoding (< 223 coords) |
| UTF-8 | `CSI ? 1005 h/l` | No | UTF-8 extended coordinates |
| SGR | `CSI ? 1006 h/l` | No | Recommended: `CSI < ... M/m` format |
| URXVT | `CSI ? 1015 h/l` | No | URXVT extended encoding |

**Mouse Encoding Values:**
- `MouseEncoding::Default` - Classic X11 encoding
- `MouseEncoding::Utf8` - UTF-8 extended coordinates
- `MouseEncoding::Sgr` - SGR format (recommended)
- `MouseEncoding::Urxvt` - URXVT extended encoding

**Implementation:** See `MouseEncoding` enum in `crates/par-term-emu-core/src/mouse.rs` and usage in `Terminal` struct

### Focus Tracking

| Mode | VT Sequence | Default | Description |
|------|-------------|---------|-------------|
| Focus Events | `CSI ? 1004 h/l` | `false` | Report focus in/out events |

---

## Core Security Settings

These settings control potentially sensitive or insecure terminal features at the core level.

| Setting | Type | Default | Description |
|---------|------|---------|-------------|
| `allow_clipboard_read` | `bool` | `false` | Allow OSC 52 clipboard queries (security risk) |
| `accept_osc7` | `bool` | `false` | Accept OSC 7 directory tracking |
| `disable_insecure_sequences` | `bool` | `false` | Block OSC 8, 52, 9, 99, 777, color changes (OSC 4, 10-12, 104, 110-112), Sixel graphics, and OSC 1337 inline images, file transfers and upload requests |
| `max_osc_data_length` | `usize` | `1048576` (1 MiB) | Cap on a single OSC sequence's payload (`DEFAULT_MAX_OSC_DATA_LENGTH`, QA-012/SEC-003); enforced incrementally — bytes past the cap never reach the parser and the sequence is dropped at dispatch |
| `answerback_string` | `Option<String>` | `None` | Optional ENQ answerback payload returned via response buffer |

**Python API for max_osc_data_length:**
```python
limit = term.max_osc_data_length()  # Current cap in bytes (default: 1 MiB)
term.set_max_osc_data_length(16 * 1024 * 1024)  # 16 MiB, for large inline images
```

**Python API for answerback_string:**
```python
# Get the answerback string
answerback = term.answerback_string()  # Returns None or string

# Set the answerback string
term.set_answerback_string("par-term")  # Enable with custom string
term.set_answerback_string(None)  # Disable (default, recommended for security)
```

### Security Recommendations

**OSC 52 Clipboard Read:**
- ⚠️ Default: Disabled for security
- Allows applications to read clipboard content
- Only enable in trusted environments
- Write access is always permitted

**Insecure Sequence Blocking:**
- When enabled, blocks:
  - OSC 8 (hyperlinks)
  - OSC 52 (clipboard operations)
  - OSC 9 (iTerm2 notifications)
  - OSC 99 (kitty notifications)
  - OSC 777 (urxvt notifications)
  - OSC 4, 10-12, 104 and 110-112 color changes (OSC 10-12 queries are still answered)
  - Sixel graphics
  - OSC 1337 `File`, `MultipartFile`, `FilePart`, `FileEnd` and `RequestUpload` (inline images, file transfers, upload requests); other OSC 1337 commands still run
- Use in untrusted/sandboxed environments

**OSC 7 Directory Tracking:**
- Parses `file://[user@]host[:port]/path` URLs from shells (e.g., PROMPT_COMMAND)
- Percent-decodes paths/usernames and strips query/fragment
- Updates shell integration + badge/session variables (`\(path)`, `\(hostname)`, `\(username)`)
- Records CWD history with timestamps and host/user context
- Generally safe to keep enabled; disable if you don't need this feature

---

## Sixel Resource Limits

Sixel graphics are subject to per-terminal resource limits to prevent
pathological memory usage from malicious or malformed input.

### Defaults and Hard Ceilings

- **Default per-terminal limits:**
  - `max_width_px` = 1024
  - `max_height_px` = 1024
  - `max_repeat` (for `!Pn` sequences) = 10_000
  - `max_graphics` (in-memory graphics of every protocol, per screen) = 1_000
- **Hard ceilings (enforced in Rust):**
  - `max_width_px` ≤ 4096
  - `max_height_px` ≤ 4096
  - `max_repeat` ≤ 10_000
  - `max_graphics` ≤ 1024

These limits are applied when parsing Sixel DCS sequences and when constructing
the final in-memory bitmap for screenshots or rendering.

### API Control

You can query and adjust limits at runtime:

- Rust (`Terminal`):
  - `fn sixel_limits(&self) -> SixelLimits`
  - `fn set_sixel_limits(&mut self, max_width: usize, max_height: usize, max_repeat: usize)`
  - `fn max_sixel_graphics(&self) -> usize`
  - `fn set_max_sixel_graphics(&mut self, max_graphics: usize)`
    - Values are clamped into the safe range `[1, HARD_MAX]`.

- Python (`Terminal` and `PtyTerminal`):

  ```python
  max_w, max_h, max_repeat = term.get_sixel_limits()
  term.set_sixel_limits(512, 512, 2000)
  term.set_sixel_graphics_limit(128)
  stats = term.get_sixel_stats()
  ```

Use tighter limits (e.g. 512x512) when displaying untrusted Sixel content, and
only relax them in trusted environments where large images are expected.

---

## Keyboard Protocol

### Kitty Keyboard Protocol

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `keyboard_flags` | `u16` | 0 | Kitty keyboard protocol flags |

### Kitty Protocol Flags

| Bit | Value | Description |
|-----|-------|-------------|
| 1 | 0x01 | Disambiguate escape sequences |
| 2 | 0x02 | Report event types (press/release/repeat) |
| 4 | 0x04 | Report alternate keys |
| 8 | 0x08 | Report all keys as escape sequences |
| 16 | 0x10 | Report associated text |

**Set via:**
- `CSI = flags ; mode u` - Set/disable/lock flags
- `CSI ? u` - Query current flags
- `CSI > flags u` - Push flags to stack
- `CSI < count u` - Pop flags from stack

**Implementation:** See keyboard protocol handling in `Terminal` struct CSI dispatch methods.

**Note:** Separate flag stacks are maintained for primary and alternate screens.

---

## Where par-mux Settings Live

par-mux's `config.toml` keys are not terminal-core settings and are documented in full in [MUX.md, Configuration file](MUX.md#configuration-file). The `[client]` keys below interact with terminal behavior, so they are summarized here with pointers to their MUX.md sections.

The `par-mux attach` render client's chrome colors are not terminal settings: they come from the par-mux config file's `[client] theme`, `theme-dark`, and `theme-light` keys (herdr's presets, or `auto` to follow the host's light/dark appearance). See [MUX.md Themes](MUX.md#themes).

The same file's `[client] kitty-graphics` (default `true`) draws the kitty graphics protocol images panes emit on the host terminal, only after the host answers the client's launch kitty query (`a=q`) with `OK`; `false` sends neither the query nor any image. See [MUX.md Kitty graphics](MUX.md#kitty-graphics).

The same file's `[client] session-picker` (default `false`) turns a target-less `par-mux attach` against several sessions into an inline picker (arrow keys or `j`/`k`, Enter attaches, Esc/`q` cancels to the usual refusal) instead of the refusal; it never runs unless stdin and stdout are both terminals. See [MUX.md Attaching from a terminal](MUX.md#attaching-from-a-terminal).

The same file's `[client] prefer-default-workspace` (default `false`; a settings-dialog row) resolves a target-less attach against several WORKSPACES to the one named `default` — else the first listed — and its first session, ahead of the picker and the target-less refusal. A single workspace keeps the target-less rule, and an explicit `-t` always wins. Read at launch: a reload changes the next attach.

The same file's `[client] git-status` (default `true`) shows herdr's git badge under the displayed session's workspace row in the attach side panel — ` main ↑2`, the active pane's repo branch with its ahead/behind against the upstream (the daemon resolves it per `client-snapshot` request through a 3 s-cached `git status -sb` on the pane's live cwd, falling back to the workspace's launch folder; no repo, a detached HEAD, or `false` shows nothing). `false` is live on reload; the badge also has a settings-dialog row. See [MUX.md Workspace side panel](MUX.md#workspace-side-panel-s).

The same file's `[[client.popup]]` tables (`key`, `command`, optional `width`/`height` as cells or `"N%"`, and `description`) bind popup command windows: prefix + the key runs the command in a floating box over the attach TUI. See [MUX.md Popups](MUX.md#popups).

## Color Configuration

### Default Colors

Default colors can be queried and are used when SGR reset (0) is applied.

| Property | Type | Default | Query Sequence |
|----------|------|---------|----------------|
| `default_fg` | `Color` | White | `OSC 10 ; ? ST` |
| `default_bg` | `Color` | Black | `OSC 11 ; ? ST` |
| `cursor_color` | `Color` | White | `OSC 12 ; ? ST` |

**Query Response Format:**
```text
OSC 10;rgb:rrrr/gggg/bbbb ST  (foreground)
OSC 11;rgb:rrrr/gggg/bbbb ST  (background)
OSC 12;rgb:rrrr/gggg/bbbb ST  (cursor)
```

**Implementation:** See OSC color query handling in `Terminal` OSC dispatch methods

### iTerm2 Extended Colors

Additional color configuration options for iTerm2 feature parity:

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `link_color` | `Color` | Blue (#0645ad) | Hyperlink text color (OSC 8) |
| `bold_color` | `Color` | White (#ffffff) | Custom bold text color |
| `cursor_guide_color` | `Color` | Light Blue (#a6e8ff) | Cursor column/row highlight |
| `badge_color` | `Color` | Red (#ff0000) | Badge/notification color |
| `match_color` | `Color` | Yellow (#ffff00) | Search/match highlight color |
| `selection_bg_color` | `Color` | Light Blue (#b5d5ff) | Selection background |
| `selection_fg_color` | `Color` | Black (#000000) | Selection text/foreground |

### iTerm2 Color Behavior Flags

Control whether custom colors are used instead of defaults:

| Flag | Type | Default | Python API | Description |
|------|------|---------|------------|-------------|
| `use_bold_color` | `bool` | `false` | `set_use_bold_color(bool)` | Use custom bold color instead of bright variant |
| `use_underline_color` | `bool` | `false` | `set_use_underline_color(bool)` | Use custom underline color (SGR 58) |
| `use_cursor_guide` | `bool` | `false` | Not exposed | Show cursor guide (column/row highlight) |
| `use_selected_text_color` | `bool` | `false` | Not exposed | Use custom selection text color |
| `smart_cursor_color` | `bool` | `false` | Not exposed | Auto-adjust cursor color based on background |
| `bold_brightening` | `bool` | `true` | `set_bold_brightening(bool)` | Bold ANSI colors 0-7 brighten to 8-15 |

**Notes:**
- These settings provide feature parity with iTerm2's color configuration
- Colors can be queried via OSC sequences (10, 11, 12, etc.)
- Custom colors only apply when corresponding `use_*` flags are enabled
- Bold brightening defaults to `true` in Terminal core (iTerm2 compatibility) but `false` in ScreenshotConfig
- Some flags (`use_cursor_guide`, `use_selected_text_color`, `smart_cursor_color`) are currently only accessible via Rust API (not exposed in Python bindings for runtime terminal configuration)

---

## Screenshot Configuration

**Note**: This section describes the **core library** screenshot API. For TUI application screenshot settings (like `screenshot_directory`, `screenshot_format`, `open_screenshot_after_capture`), see the [par-term-emu-tui-rust project](https://github.com/paulrobello/par-term-emu-tui-rust).

### Overview

The terminal core provides programmatic screenshot capabilities via Python and Rust APIs. Screenshots can be taken in multiple formats with extensive configuration options for fonts, colors, rendering modes, and content selection.

### Supported Formats

| Format | Description | Use Case |
|--------|-------------|----------|
| `png` | PNG (lossless raster) | General purpose, default format |
| `jpeg`/`jpg` | JPEG (lossy raster) | Smaller file size, configurable quality |
| `bmp` | BMP (uncompressed raster) | Maximum compatibility, large files |
| `svg` | SVG (vector graphics) | Scalable, text-selectable output |

**Note**: HTML export is available via the separate `export_html(include_styles: bool)` method, not the screenshot API.

### Screenshot Configuration Options

#### Font Settings

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `font_path` | `Option<String>` | `None` | Path to custom TTF/OTF font (None = embedded JetBrains Mono) |
| `font_size` | `f32` | `14.0` | Font size in pixels |
| `line_height_multiplier` | `f32` | `1.2` | Line height multiplier (1.0 = tight, 1.2 = comfortable) |
| `char_width_multiplier` | `f32` | `1.0` | Character width multiplier for spacing |
| `antialiasing` | `bool` | `true` | Enable font antialiasing (raster formats only) |

#### Content Selection

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `include_scrollback` | `bool` | `false` | Draw the history above the view, oldest line first; the alternate screen has none |
| `scrollback_lines` | `Option<usize>` | `None` | With `include_scrollback`, the most history lines to draw (`None` = all). Rust only |
| `scrollback_offset` | `usize` | `0` | Number of lines to scroll back from current position (method parameter) |

**Note:** The `scrollback_offset` parameter is passed directly to the `screenshot()` method, not as part of the config options.

#### Canvas Settings

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `padding_px` | `u32` | `10` | Padding around content in pixels |
| `background_color` | `Option<(u8,u8,u8)>` | `None` | Background color RGB (None = use terminal default) |

#### Output Format

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `format` | `str` | `"png"` | Image format ("png", "jpeg"/"jpg", "bmp", "svg") |
| `quality` | `u8` | `90` | JPEG quality (1-100, only applies to JPEG format) |

#### Cursor Rendering

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `render_cursor` | `bool` | `false` | Render cursor in screenshot |
| `cursor_color` | `(u8,u8,u8)` | `(255,255,255)` | Cursor color RGB |

#### Sixel Graphics

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `sixel_render_mode` | `str` | `"halfblocks"` | Sixel rendering mode ("disabled", "pixels", "halfblocks") |

**Sixel Render Modes:**
- `disabled` - Don't render Sixel graphics
- `pixels` - Render as actual pixels (shows real image data). An image that asks for a size in cells (Kitty `c=`/`r=`, iTerm2 `width=`/`height=`) is scaled to it. Only this mode applies the Kitty pixel offsets `X=`/`Y=`: each is held within the first cell and scaled from the terminal's cell size to the screenshot's, or used as is when the terminal was never given one
- `halfblocks` - Render using half-block characters (matches TUI appearance)

#### Theme Settings

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `link_color` | `Option<(u8,u8,u8)>` | `None` | Hyperlink color RGB (None = use terminal default) |
| `bold_color` | `Option<(u8,u8,u8)>` | `None` | Bold text color RGB (None = use terminal default) |
| `use_bold_color` | `Option<bool>` | `None` | Use custom bold color instead of bright variant (None = the terminal's setting) |
| `bold_brightening` | `Option<bool>` | `None` | Bold ANSI colors 0-7 brighten to 8-15 (None = the terminal's setting) |
| `iterm2_color_boost` | `bool` | `true` | Apply iTerm2-style Display P3 color-space conversion and brightness boost to foreground colors (Rust API only: `with_iterm2_color_boost`; not a `screenshot()` parameter) |
| `minimum_contrast` | `f64` | `0.5` | Minimum contrast adjustment (0.0-1.0, iTerm2-compatible) |
| `faint_text_alpha` | `Option<f32>` | `None` | Alpha multiplier for faint/dim text (0.0-1.0; None = the terminal's setting) |

**Minimum Contrast:**
- `0.0` - Disabled (use colors as-is)
- `0.5` - Moderate contrast (default, matches iTerm2 • 50%)
- `1.0` - Maximum contrast (ensures all text is readable)
- Applies to the text colour before faint dimming, so faint text can end below it

**Faint Text Alpha:**
- Controls opacity of faint/dim text (SGR 2)
- `0.0` - Fully transparent (invisible)
- `0.5` - 50% opacity (default, matches iTerm2)
- `1.0` - No dimming (full opacity)

**Note:** `use_bold_color`, `bold_brightening` and `faint_text_alpha` are optional in `ScreenshotConfig` and in the screenshot methods. Left out, each takes the terminal's setting (`set_use_bold_color()`, `set_bold_brightening()`, `set_faint_text_alpha()`). A render of a bare grid in Rust uses `false`, `false` and `0.5`.

### Python API Examples

```python
from par_term_emu_core_rust import Terminal

term = Terminal(cols=80, rows=24)
term.process_str("\x1b[31mRed text\x1b[0m\n")

# Basic screenshot (PNG with defaults)
png_bytes = term.screenshot()

# JPEG with custom quality
jpg_bytes = term.screenshot(format="jpeg", quality=85)

# SVG with custom font
svg_bytes = term.screenshot(format="svg", font_path="/path/to/font.ttf", font_size=16.0)

# Screenshot with theme settings
# Note: bold_brightening, use_bold_color and faint_text_alpha take the
# terminal's setting when omitted
png_bytes = term.screenshot(
    bold_brightening=True,
    use_bold_color=True,
    background_color=(32, 32, 32),
    link_color=(100, 149, 237),
    bold_color=(255, 255, 255),
    minimum_contrast=0.7,
    faint_text_alpha=0.6,
)

# Capture scrollback content with offset
# Note: include_scrollback enables scrollback capture, scrollback_offset scrolls viewport
png_bytes = term.screenshot(
    include_scrollback=True,
    scrollback_offset=50,  # Scroll back 50 lines before capture
)

# Save directly to file (format is auto-detected from extension, or specify explicitly)
term.screenshot_to_file(
    path="/path/to/output.png",
    format=None,  # Optional, auto-detected from extension if None
    padding=20,
    font_size=18.0,
)

# Sixel graphics rendering
png_bytes = term.screenshot(sixel_mode="pixels")  # Show actual image data
```

**Note on scrollback capture:** To capture scrollback content, use `include_scrollback=True`. The `scrollback_offset` parameter scrolls the viewport position before taking the screenshot.

### Implementation Details

**Location:**
- Configuration: `crates/par-term-emu-core/src/screenshot/config.rs` - `ScreenshotConfig` struct
- Python bindings: `src/python_bindings/common.rs` - `screenshot()` and `screenshot_to_file()` methods (`impl_terminal_screenshot_methods!` macro)
- Renderer: `crates/par-term-emu-core/src/screenshot/renderer.rs` - Core rendering logic

**Font Support:**
- **Embedded fonts**: JetBrains Mono (primary) + Noto Emoji (monochrome)
- **System fallback**: Automatically uses system emoji and CJK fonts when available
- **Custom fonts**: Specify via `font_path` parameter (TTF/OTF formats)

**Color Processing:**
- Minimum contrast uses NTSC perceived brightness formula (30% red, 59% green, 11% blue)
- Contrast adjustment preserves hue while adjusting brightness
- iTerm2-compatible implementation for feature parity

**Related Features:**
- `export_text()` - Export as plain text (strips all formatting and ANSI codes)
- `export_styled()` - Export with ANSI escape sequences for colors and text attributes
- `export_html(include_styles)` - Export as HTML (with optional inline CSS styles)

---

## Terminal Notification Configuration

Terminal supports comprehensive notification features for various events. This configuration is separate from the notification content itself (OSC 9/777 sequences).

### NotificationConfig Structure

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `bell_desktop` | `bool` | `false` | Enable desktop notifications on bell (BEL/\x07) |
| `bell_sound` | `u8` | `0` | Bell sound volume (0 = disabled, 1-100 = volume level) |
| `bell_visual` | `bool` | `true` | Enable visual alert on bell (flash screen) |
| `activity_enabled` | `bool` | `false` | Enable notifications when terminal becomes active after inactivity |
| `activity_threshold` | `u64` | `10` | Activity threshold in seconds (inactivity before triggering) |
| `silence_enabled` | `bool` | `false` | Enable notifications when terminal becomes silent after activity |
| `silence_threshold` | `u64` | `300` | Silence threshold in seconds (activity before silence notification) |

### Python API

```python
# Get current notification configuration
config = term.get_notification_config()
print(f"Bell desktop: {config.bell_desktop}")
print(f"Bell sound: {config.bell_sound}")

# Set notification configuration
# Note: NotificationConfig must be imported from the private _native module
from par_term_emu_core_rust._native import NotificationConfig

config = NotificationConfig()
config.bell_desktop = True
config.bell_sound = 50
config.bell_visual = True
config.activity_enabled = True
config.activity_threshold = 30
config.silence_enabled = True
config.silence_threshold = 600
term.set_notification_config(config)

# Manually trigger notifications
term.trigger_notification("Bell", "Desktop", "Custom bell message")
term.trigger_notification("Activity", "Sound(75)", None)

# Register and trigger custom notifications
term.register_custom_trigger(1, "Build completed")
term.trigger_custom_notification(1, "Desktop")

# Monitor notification events
events = term.get_notification_events()
for event in events:
    print(f"Trigger: {event.trigger}, Alert: {event.alert}")

# Clear notification history
term.clear_notification_events()

# Configure max retained OSC 9/777 notifications
term.set_max_notifications(100)
max_notifs = term.get_max_notifications()
```

### Notification Types

**Triggers:**
- `Bell` - Terminal bell (BEL/\x07)
- `Activity` - Terminal becomes active after inactivity period
- `Silence` - Terminal becomes silent after activity period
- `Custom(id)` - User-defined custom triggers

**Alerts:**
- `Desktop` - System desktop notification
- `Sound(volume)` - Audio notification with volume (0-100)
- `Visual` - Visual flash/alert in terminal

### Usage Notes

- Notification configuration is checked on each event (bell, activity check, silence check)
- Activity/silence detection requires manual polling via `check_activity()` / `check_silence()`
- Desktop notifications require OS support and permissions
- Visual alerts are always enabled by default for accessibility
- Custom triggers allow application-specific notifications

---

## Integration & Best Practices

## Configuration Validation

### Dimension Constraints

- **Minimum:** 1 column × 1 row
- **Recommended minimum:** 80 columns × 24 rows (VT100 standard)
- **Maximum:** Limited by available memory

### Scrollback Constraints

- **Minimum:** 0 (disabled)
- **Recommended:** 1000-10000 lines
- **Default:** 10000 lines

### Runtime Checks

The terminal validates:
- Column/row indices against current dimensions
- Scroll region bounds (top < bottom, left < right)
- Tab stop positions
- Color values (0-255 for indexed, 0-255 for RGB components)

---

## Configuration Best Practices

### For Application Developers

1. **Start with standard dimensions:** 80×24 or 120×40
2. **Enable bracketed paste** for applications accepting multi-line input
3. **Use synchronized updates** to prevent screen flicker
4. **Enable SGR mouse mode** (1006) for extended coordinate support
5. **Query terminal capabilities** using DA (Device Attributes)

### For Security-Conscious Environments

**TUI Layer:**
1. Set `disable_insecure_sequences = true` in `config.yaml`
2. Set `expose_system_clipboard = false` if clipboard access is sensitive
3. Consider `accept_osc7 = false` for sensitive path information

**Core Layer:**
1. Keep `allow_clipboard_read = false` (default)
2. Monitor OSC 7 usage if working with sensitive paths
3. Consider disabling mouse tracking in production

### For TUI Applications

1. Enable alternate screen (`CSI ? 1047 h`)
2. Use synchronized updates for smooth rendering
3. Save/restore cursor with `CSI ? 1049 h/l`
4. Query terminal size with `CSI 18 t` (XTWINOPS)
5. Set up proper cleanup in signal handlers

### For End Users

**Note**: The following configuration example is for the **TUI application** ([par-term-emu-tui-rust](https://github.com/paulrobello/par-term-emu-tui-rust)), not the core library. Core library configuration is done programmatically via API calls.

**Complete TUI Configuration Example** (`~/.config/par-term-emu/config.yaml`):

```yaml
# ~/.config/par-term-emu/config.yaml

# --- Selection & Clipboard ---
auto_copy_selection: true                 # Auto-copy on select
keep_selection_after_copy: true           # Keep highlight after copy
expose_system_clipboard: true             # OSC 52 access
copy_trailing_newline: true               # Include \n when copying lines
word_characters: "/-+\\~_." # Word boundary characters (iTerm2-compatible default)
triple_click_selects_wrapped_lines: true  # Follow wrapping on triple-click

# --- Scrollback ---
scrollback_lines: 10000                   # Scrollback buffer size (0 = unlimited)
max_scrollback_lines: 100000              # Safety limit for unlimited

# --- Cursor ---
cursor_blink_enabled: false               # Enable cursor blinking
cursor_blink_rate: 0.5                    # Blink interval in seconds
cursor_style: "blinking_block"            # Cursor appearance

# --- Paste ---
paste_chunk_size: 0                       # Paste chunking (0 = disabled)
paste_chunk_delay_ms: 10                  # Delay between chunks
paste_warn_size: 100000                   # Warn before large paste

# --- Mouse & Focus ---
focus_follows_mouse: false                # Auto-focus on hover
middle_click_paste: true                  # Paste on middle-click
mouse_wheel_scroll_lines: 3               # Lines per scroll wheel tick

# --- Theme ---
theme: "dark-background"                  # Color theme name

# --- Notifications ---
show_notifications: true                  # Display OSC 9/777 notifications
notification_timeout: 5                   # Notification duration (seconds)

# --- Screenshots ---
screenshot_directory: null                # Auto-detect save directory
screenshot_format: "png"                  # Format: png, jpeg, bmp, svg
open_screenshot_after_capture: false      # Auto-open after capture

# --- Shell Behavior ---
exit_on_shell_exit: true                  # Exit TUI when shell exits

# --- Security & Advanced ---
disable_insecure_sequences: false         # Block risky escape sequences
accept_osc7: false                        # Directory tracking (OSC 7); off by default
```

---

## Common Configuration Patterns

### Full-Featured Interactive Application

```python
# Enable all interactive features
term.process(b"\x1b[?1049h")  # Alt screen + save cursor
term.process(b"\x1b[?25h")  # Show cursor
term.process(b"\x1b[?1002h")  # Button event mouse
term.process(b"\x1b[?1006h")  # SGR mouse encoding
term.process(b"\x1b[?2004h")  # Bracketed paste
term.process(b"\x1b[?2026h")  # Synchronized updates
```

### Minimal Safe Terminal

```python
# Security-first configuration
term = Terminal(cols=80, rows=24, scrollback=0)
# Enable security mode via Python API
# (disable_insecure_sequences and allow_clipboard_read=false by default)
```

### Text Editor / Pager

```python
# Vim-like configuration
term.process(b"\x1b[?1049h")  # Alt screen + save cursor
term.process(b"\x1b[?25h")  # Show cursor
term.process(b"\x1b[?1000h")  # Normal mouse tracking
term.process(b"\x1b[?1006h")  # SGR mouse encoding
```

---

## Environment Variables

This is the one table of every environment variable the library, the `par-mux` binary, the `par-term-streamer` binary, and the shipped par-mux agent integrations read. Each area's guide keeps its own detail: [SECURITY.md](SECURITY.md#xtwinops-query-response-control) for `PAR_TERM_REPLY_XTWINOPS`, [MUX.md](MUX.md#agent-hook-reports) for the variables par-mux sets inside panes, and [STREAMING.md](STREAMING.md#command-line-options-and-environment-variables) for the streaming server options.

One `[streaming]` setting deserves its own note beyond the table: **`allow-pane-create`** (streamer option `--allow-pane-create`, env `PAR_TERM_ALLOW_PANE_CREATE`, one of the `PAR_TERM_*` variables counted below). It lets writable clients create real panes on the backing mux daemon (`pane_create_request` runs `new-window -t <session>`, default shell only — no command passthrough, no split-window). Fail-closed: the default `false` refuses with error code `pane_create_disabled`; a read-only connection is refused `pane_create_read_only` regardless of the flag. Uncertain response: a drop between the daemon create and the reply leaves the pane existing, so a client that saw neither `pane_created` nor an error re-queries the mux tree snapshot instead of retrying blind — the request's `correlation_id` matches a late reply. Consumed by mux-xr (browser/Quest clients). Message detail: [STREAMING.md](STREAMING.md#command-line-options-and-environment-variables).

An empty or blank **`api_key`** (streamer option `--api-key` or `--api-key-file`, env `PAR_TERM_API_KEY`, Python `StreamingConfig(api_key=…)`) is refused at startup. Leave it unset to disable API key auth.

The former **`csp-allow-blob-connect`** (env `PAR_TERM_CSP_ALLOW_BLOB_CONNECT`, Python `StreamingConfig(allow_blob_connect_src=…)`) was removed: the served policy's `connect-src` now carries `blob:` unconditionally, because three.js GLTFLoader's embedded-texture path fetches `blob:` URLs under `connect-src` (card 01a1ff9b, requested by mux-xr) and `blob:` URLs are same-page ephemeral objects with no cross-origin reach. Superseding security review: Paul, 2026-11-22; the original opt-in review is card 01a19895bd (2026-11-01). A script still passing the old flag or kwarg errors at startup naming the removed option (`unexpected argument --csp-allow-blob-connect` from the CLI, `TypeError` from Python).

The sibling **`csp-connect-origins`** (streamer option `--csp-connect-origins`, env `PAR_TERM_CSP_CONNECT_ORIGINS`, another `PAR_TERM_*` variable; Python `StreamingConfig(csp_connect_origins=[…])`) appends HTTPS origins to the CSP's `connect-src` so a custom web root can `fetch()` public APIs directly (the requesting deployment uses weather endpoints that return permissive CORS headers). Comma-separated or repeat the flag; each value must be the strict `https://host[:port]` source-expression form — path, query, fragment, userinfo, non-HTTPS schemes, malformed ports and hosts that are not letters, digits, `.` and `-` (optionally after `*.`) or a bracketed IPv6 address are rejected at startup naming the value. A bare `*`, underscores and empty labels are therefore refused (the same validator also guards the Python binding). Default unset keeps the ENH-059 policy byte-identical; set, `connect-src` gains exactly the supplied origins after the existing tokens and nothing else in the policy moves (including `frame-ancestors 'none'`). Requested by mux-xr (card 01a1d798).

**`enable-system-stats`** (streamer option `--enable-system-stats`, env `PAR_TERM_ENABLE_SYSTEM_STATS`, Python `StreamingConfig(enable_system_stats=…)`) is off by default. When on, the `/stats` WebSocket endpoint and `system_stats` events expose host inventory to every client allowed to connect: hostname, OS version, disk mount points and network interface names, along with CPU, memory and load figures. The endpoint is gated by the server's origin check and, when an API key is configured, its API-key auth, so enable it only on a server whose clients you trust with that inventory.

| Variable | Read by | Default | Purpose |
|----------|---------|---------|---------|
| `DEBUG_LEVEL` | Rust debug logger and the Python `debug` module | `0` (off) | Log verbosity `0`-`4` (off, error, info, debug, trace); logs go to the system temp directory |
| `PAR_TERM_CORE_BUILD_SHA` | `par-mux` build script (`crates/par-mux/build.rs`), compile time | set by the build | Build identity baked into `mux::build_stamp()` and shown by `par-mux --cmd version`: the short git sha (plus `-dirty` for uncommitted changes), or `src-<digest>` from a crates.io tarball. Not a runtime setting, so exporting it has no effect |
| `PAR_TERM_REPLY_XTWINOPS` | `PtyTerminal`/`PtySession` construction (read once) | replies on | `0` or `false` suppresses XTWINOPS (`CSI t`) query replies |
| `SHELL` | Default shell lookup (Unix) | `/bin/bash` | Shell for `spawn_shell()` |
| `COMSPEC` | Default shell lookup (Windows) | `cmd.exe` | Shell for `spawn_shell()` on Windows |
| `PAR_MUX_CONFIG` | `par-mux` daemon and attach client | unset: `<config dir>/par-mux/config.toml` | Path of the par-mux config file; see [MUX.md Configuration file](MUX.md#configuration-file) |
| `PAR_MUX_SOCKET` | `par-mux` binary | unset | Socket path when neither `--socket` nor a name is given; set inside every mux pane |
| `PAR_MUX_CONTROL_SOCKET` | `par-mux` client mode | unset | Full control socket; checked before `PAR_MUX_SOCKET`. Exported in panes only by a `--pane-endpoints --expose-control-socket` daemon, or under `--pane-endpoints` for a session whose env carries `PAR_MUX_CONTROL=1` |
| `PAR_MUX_ENV` | par-mux nested-daemon guard | unset | Marks a process as running inside a mux pane; serve mode and auto-spawn refuse to start a nested daemon |
| `PAR_MUX_NO_LAUNCHD` | `par-mux` daemon start (macOS) | unset | `1` opts a detached default-instance start out of the launchd job hand-off, so the daemon forks bare even when the `com.paulrobello.par-mux` job is loaded (skips the bundle's TCC-granted launchd ancestry); see [MUX.md](MUX.md) |
| `PAR_MUX_NO_APP_WRAPPER` | `par-mux` daemon start (macOS) | unset | `1` opts a detached start out of the Par-mux.app wrapper hand-off, so the daemon forks from the invoking binary without the app bundle's TCC local-network grant; see [MUX.md](MUX.md) |
| `MALLOC_MMAP_THRESHOLD_` | `par-mux` daemon start (glibc Linux) | unset | When set, the daemon leaves glibc's mmap threshold to the operator instead of fixing it at 256 KiB at startup; see [MUX.md](MUX.md) |
| `MALLOC_MMAP_THRESHOLD` | `par-mux` daemon start (glibc Linux) | unset | The older spelling of `MALLOC_MMAP_THRESHOLD_`, which glibc still reads and the daemon honours the same way |
| `MALLOC_TRIM_THRESHOLD_` | `par-mux` daemon start (glibc Linux) | unset | When set, the daemon leaves glibc's trim threshold to the operator instead of fixing it at 256 KiB at startup; see [MUX.md](MUX.md) |
| `MALLOC_TRIM_THRESHOLD` | `par-mux` daemon start (glibc Linux) | unset | The older spelling of `MALLOC_TRIM_THRESHOLD_`, which glibc still reads and the daemon honours the same way |
| `MALLOC_ARENA_MAX_` | `par-mux` daemon start (glibc Linux) | unset | When set, the daemon leaves the arena count to the operator instead of capping it at 2 at startup; see [MUX.md](MUX.md) |
| `MALLOC_ARENA_MAX` | `par-mux` daemon start (glibc Linux) | unset | The older spelling of `MALLOC_ARENA_MAX_`, which glibc still reads and the daemon honours the same way |
| `PAR_MUX_MESH_BIN` | `par-mux agent-prompt --mesh` | unset | Overrides the par-mesh binary the daemon invokes for mesh delivery (default `~/.bun/bin/par-mesh`, then `PATH`); tests point it at a fake; see [MUX.md](MUX.md) |
| `PAR_MUX_ALLOW_NESTED` | par-mux nested-daemon guard | unset | `1` allows a nested daemon despite `PAR_MUX_ENV` |
| `PAR_MUX_DIE_WITH_PARENT` | `par-mux --foreground` serve (read once) | unset | Set by the test suite's spawn helper: a watchdog polls `getppid()` and requests the same clean shutdown as SIGTERM once the spawner dies, so an interrupted gate run cannot orphan a daemon holding its panes' PTYs; see [MUX.md](MUX.md) |
| `PAR_MUX_CONTROL` | par-mux daemon, per session (`set-environment` / `new-session -e`) | unset | `1` in a session's env grants that session's panes `PAR_MUX_CONTROL_SOCKET` (the full control socket) under `--pane-endpoints` without `--expose-control-socket`; see [MUX.md](MUX.md#agent-hook-reports) |
| `PAR_MUX_CURSOR_TRACE` | `par-mux attach` render mode (read once) | unset | Any value but empty or `0` logs every host cursor placement write and every reason the focused cursor is unplaceable to stderr; redirect it (`2>/tmp/cursor.log`) because stderr is usually the rendered tty |
| `PAR_MUX_INPUT_TRACE` | `par-mux attach` render mode (read once) | unset | Any value but empty or `0` logs the render input/output timeline to stderr — every host mouse report with the routing decision and forwarded bytes, every `%output` chunk fed into a pane, every frame flush (cells + bytes), and `repaint_all` clears; redirect it (`2>/tmp/input.log`) because stderr is usually the rendered tty |
| `PAR_MUX_OMP_IDLE_DEBOUNCE_MS` | par-mux omp agent extension (`par-mux-omp-agent-state.ts`) | `250` | Milliseconds the extension waits after an agent turn ends before reporting `idle`, so a turn that immediately continues never flashes idle; negative or unparsable values use the default |
| `PAR_MUX_OMP_RETRY_GRACE_MS` | par-mux omp agent extension (`par-mux-omp-agent-state.ts`) | `2500` | Milliseconds the extension keeps reporting the previous state after an agent process restarts, so a slow relaunch never flashes unregistered; negative or unparsable values use the default |
| `PAR_MUX_SENDLOG` | par-mux pi/omp agent extensions (`par-mux-agent-state.ts`, `par-mux-omp-agent-state.ts`) | unset | `1` writes one `SENDLOG` stderr line per send, for debugging extension-to-daemon delivery |
| `CLAUDE_CONFIG_DIR` | `par-mux --install-agent-hooks` (claude) | `~/.claude` | Where the claude session hook is installed instead of the default config directory |
| `CODEX_HOME` | `par-mux --install-agent-hooks` (codex) | `~/.codex` | Where the codex session hook is installed instead of the default config directory |
| `GROK_HOME` | `par-mux --install-agent-hooks` (grok) | `~/.grok` | Where the grok session hook is installed instead of the default config directory |
| `COPILOT_HOME` | `par-mux --install-agent-hooks` (copilot) | `~/.copilot` | Where the copilot settings file (`<dir>/settings.json`) the copilot session hook merges into lives |
| `CURSOR_CONFIG_DIR` | `par-mux --install-agent-hooks` (cursor) | `~/.cursor` | Where the cursor hooks file (`<dir>/hooks.json`) the cursor session hook merges into lives |
| `QWEN_HOME` | `par-mux --install-agent-hooks` (qwen) | `~/.qwen` | Where the qwen settings file (`<dir>/settings.json`) the qwen session hook merges into lives |
| `QODERCLI_CONFIG_DIR` | `par-mux --install-agent-hooks` (qodercli) | `~/.qoder` | Where the qodercli settings file (`<dir>/settings.json`) the qodercli session hook merges into lives |
| `KIMI_CODE_HOME` | `par-mux --install-agent-hooks` (kimi) | `~/.kimi-code` | Where the kimi config file (`<dir>/config.toml`) the kimi hook block is merged into lives |
| `XDG_CONFIG_HOME` | `par-mux --install-agent-hooks` (muse, devin) | `~/.config` | Root for the muse settings file (`<root>/muse/settings.json`) the muse hook merges into, for the devin config file (`<root>/devin/config.json`) the devin hook registers into, and for the par-mux config directory when neither `PAR_MUX_CONFIG` nor the platform default applies |
| `APPDATA` | `par-mux --install-agent-hooks` (devin, Windows) | unset: `~/.config/devin` | Windows root for the devin config file (`<root>\devin\config.json`) the devin session hook registers into; checked after `XDG_CONFIG_HOME` |
| `MUSE_SESSION_ID` | par-mux muse agent hook (`par-mux-muse-session-hook.sh`/`.ps1`, run by muse) | unset | Set (by muse) inside its hook processes — muse strips every other variable from the hook environment; the hook prefers it over the payload's `session_id` as the reported session identity |
| `TEMP` | par-mux muse agent hook (`par-mux-muse-session-hook.ps1`, run by muse) | system temp root | Base directory the Windows reporter scans for `par-mux-*.sock` daemon marker files; muse strips the environment, so the .NET temp root is the fallback |
| `PAR_MUX_ACTION` | par-mux mastracode agent hook (`par-mux-mastracode-session-hook.sh`, run by mastracode) | unset | Set by the hook's shell wrapper and read by its embedded python reporter: the mastracode hook action that fired |
| `PAR_MUX_DEVIN_LIST_JSON` | par-mux devin agent hook (`par-mux-devin-session-hook.sh`, run by devin) | unset | When set, its value is parsed as the `devin list --format json` output the reporter resolves its session from, instead of running the CLI (the hook's test seam) |
| `DEVIN_PROJECT_DIR` | par-mux devin agent hook (`par-mux-devin-session-hook.sh`, run by devin) | unset: the hook's working directory | Set (by devin) inside its hook processes; the directory the reporter runs `devin list --format json` in when resolving its session by working directory |
| `PI_CODING_AGENT_DIR` | `par-mux --install-agent-extensions` (pi) | `~/.pi` | Where the pi agent extension is installed instead of the default agent directory |
| `PI_CONFIG_DIR` | `par-mux --install-agent-extensions` (pi) | `~/.config/pi` | Where the pi agent extension reads its config instead of the default config directory |
| `KITTY_WINDOW_ID` | `par-mux attach` agent-state notifications | unset | Set (by kitty) — together with `TERM_PROGRAM` unset or `kitty` — selects kitty's OSC 99 notification escape instead of OSC 9; a leaked id under another terminal (any other `TERM_PROGRAM`, e.g. ghostty, `iTerm.app`, herdr) falls back to OSC 9 |
| `TERM_PROGRAM` | `par-mux attach` agent-state notifications | — | Refines `KITTY_WINDOW_ID`: any value other than unset or `kitty` forces the OSC 9 escape, so a kitty window id leaked through a nested environment cannot send OSC 99 to a terminal that does not parse it |
| `XDG_RUNTIME_DIR` | par-mux default socket path (Unix) | unset: a per-UID directory under the temp directory | Directory for the default socket |
| `TMPDIR` | System temp directory (Unix) | `/tmp` | Base for the per-UID socket fallback and debug logs |
| `VISUAL` | `par-mux attach` copy mode `e` | unset | The editor the scrollback opens in; an empty value counts as unset |
| `EDITOR` | `par-mux attach` copy mode `e` | unset | Fallback editor when `VISUAL` is unset; with neither set the key is refused |
| `HOME` | par-mux | — | Fallback start directory when a pane's directory is gone |
| `PATH` | par-mux client and Windows resume | — | Locating the `par-mux` binary; resolving `argv[0]` for Windows agent resume |
| `COMPUTERNAME` | par-mux (Windows) | — | Local hostname for deciding whether an OSC 7 directory report is from this machine |
| `XPC_SERVICE_NAME` | streamer and par-mux self-update launchd detection | unset | Set (by launchd) for processes it manages; the updater compares it against the configured restart label to decide between `launchctl kickstart -k` and re-exec restart |
| `LAUNCH_JOB_LABEL` | streamer and par-mux self-update launchd detection | unset | Same contract as `XPC_SERVICE_NAME`: launchd-injected job identity matched against the configured label |
| `PAR_TERM_*` (55 variables) | `par-term-streamer` binary | per option | One variable per CLI option, such as `PAR_TERM_HOST`, `PAR_TERM_PORT`, `PAR_TERM_API_KEY`, `PAR_TERM_TLS_CERT`, `PAR_TERM_MUX_SOCKET`. A flag on the command line wins. Full list with the matching flag: [STREAMING.md](STREAMING.md#command-line-options-and-environment-variables) |

Spawned child processes receive `TERM=xterm-256color`, `COLORTERM=truecolor`, `TERM_PROGRAM=kitty`, `KITTY_WINDOW_ID=1` and `KITTY_PID=<pid>`. Override any of them with the `env` argument to `spawn()`/`spawn_shell()` (Python) or `PtySession::set_env()` (Rust). Inherited variables the library drops are listed in [SECURITY.md](SECURITY.md#inherited-environment).

---

## Related Documentation

- [README.md](../README.md) - Project overview and complete API reference
- [ADVANCED_FEATURES.md](ADVANCED_FEATURES.md) - Advanced features with usage examples
- [VT_TECHNICAL_REFERENCE.md](VT_TECHNICAL_REFERENCE.md) - Complete VT sequence support matrix and implementation details
- [SECURITY.md](SECURITY.md) - Security considerations for PTY usage
- [ARCHITECTURE.md](ARCHITECTURE.md) - Internal architecture and design
- [BUILDING.md](BUILDING.md) - Build and installation guide
- [FONTS.md](FONTS.md) - Font support for screenshots
- [examples/](../examples/) - Example scripts and demonstrations
