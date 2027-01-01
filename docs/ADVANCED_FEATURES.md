# Advanced Features

Comprehensive guide to advanced terminal emulation features in par-term-emu-core-rust.

## Table of Contents

- [Overview](#overview)
- [True Color Support](#true-color-support)
  - [Bold Brightening](#bold-brightening)
- [Faint/Dim Text Alpha (SGR 2)](#faintdim-text-alpha-sgr-2)
- [Minimum Contrast Adjustment (iTerm2-Compatible)](#minimum-contrast-adjustment-iterm2-compatible)
- [Alternate Screen Buffer](#alternate-screen-buffer)
- [Mouse Reporting](#mouse-reporting)
- [Bracketed Paste Mode](#bracketed-paste-mode)
- [Focus Tracking](#focus-tracking)
- [OSC 52 Clipboard Operations](#osc-52-clipboard-operations)
- [General-Purpose File Transfer (OSC 1337)](#general-purpose-file-transfer-osc-1337)
- [OSC 8 Hyperlinks](#osc-8-hyperlinks)
- [Notifications (OSC 9/777/99)](#notifications-osc-977799)
- [Progress Bars (OSC 9;4)](#progress-bars-osc-94)
- [Shell Integration](#shell-integration)
- [Triggers & Automation](#triggers--automation)
- [Coprocess Management](#coprocess-management)
- [Badge Format Support](#badge-format-support)
- [Sixel Graphics](#sixel-graphics)
- [Kitty Graphics Protocol](#kitty-graphics-protocol)
- [Synchronized Updates](#synchronized-updates)
- [Kitty Keyboard Protocol](#kitty-keyboard-protocol)
- [Underline Styles](#underline-styles)
- [VT420 Rectangle Operations](#vt420-rectangle-operations)
- [Unicode Support](#unicode-support)
  - [Configurable Unicode Width](#configurable-unicode-width)
- [Buffer Export](#buffer-export)
- [Scrollback Storage and Resize](#scrollback-storage-and-resize)
- [Terminal Notifications](#terminal-notifications)
- [Session Recording and Replay](#session-recording-and-replay)
- [Instant Replay](#instant-replay)
- [Macro Recording and Playback](#macro-recording-and-playback)
- [Terminal Streaming](#terminal-streaming)
- [Complete Example](#complete-example)
- [Related Documentation](#related-documentation)

## Overview

par-term-emu-core-rust provides comprehensive terminal emulation with VT100/VT220/VT320/VT420/VT520 compatibility and modern terminal features including true color, alternate screen buffer, mouse support, clipboard operations, hyperlinks, and graphics rendering.

### Feature Architecture

```mermaid
graph TB
    subgraph "Core Emulation"
        VT[VT100/220/320/420/520]
        Grid[Screen Buffer]
        Cursor[Cursor Control]
        Parser[ANSI Parser]
    end

    subgraph "Color & Display"
        TrueColor[24-bit RGB]
        Color256[256 Colors]
        Attrs[Text Attributes]
        Underline[Underline Styles]
    end

    subgraph "Advanced I/O"
        Mouse[Mouse Tracking]
        Keyboard[Kitty Keyboard]
        Clipboard[OSC 52 Clipboard]
        Focus[Focus Events]
    end

    subgraph "Modern Features"
        AltScreen[Alt Screen Buffer]
        Shell[Shell Integration]
        Links[OSC 8 Hyperlinks]
        Notify[Notifications]
        Sixel[Sixel Graphics]
        Kitty[Kitty Graphics]
        Sync[Synchronized Updates]
    end

    Parser --> VT
    VT --> Grid
    Grid --> TrueColor
    Grid --> Color256
    Grid --> Attrs
    Attrs --> Underline

    VT --> Mouse
    VT --> Keyboard
    VT --> Clipboard
    VT --> Focus

    VT --> AltScreen
    VT --> Shell
    VT --> Links
    VT --> Notify
    VT --> Sixel
    Parser --> Kitty
    VT --> Sync

    style VT fill:#e65100,stroke:#ff9800,stroke-width:3px,color:#ffffff
    style Grid fill:#0d47a1,stroke:#2196f3,stroke-width:2px,color:#ffffff
    style TrueColor fill:#1b5e20,stroke:#4caf50,stroke-width:2px,color:#ffffff
    style Mouse fill:#4a148c,stroke:#9c27b0,stroke-width:2px,color:#ffffff
    style AltScreen fill:#880e4f,stroke:#c2185b,stroke-width:2px,color:#ffffff
    style Shell fill:#1a237e,stroke:#3f51b5,stroke-width:2px,color:#ffffff
    style Links fill:#37474f,stroke:#78909c,stroke-width:2px,color:#ffffff
    style Sixel fill:#ff6f00,stroke:#ffa726,stroke-width:2px,color:#ffffff
    style Kitty fill:#ff6f00,stroke:#ffa726,stroke-width:2px,color:#ffffff
```

## True Color Support

par-term-emu-core-rust supports 24-bit RGB (true color) terminal output for 16.7 million colors.

### Usage

```python
from par_term_emu_core_rust import Terminal

term = Terminal(80, 24)

# Set foreground color to orange (RGB: 255, 128, 0)
term.process_str("\x1b[38;2;255;128;0mOrange text\x1b[0m\n")

# Set background color to purple (RGB: 128, 0, 255)
term.process_str("\x1b[48;2;128;0;255mPurple background\x1b[0m\n")

# Both foreground and background
term.process_str("\x1b[38;2;255;255;0;48;2;0;0;128mYellow on blue\x1b[0m\n")
```

### Supported Color Modes

- **8 basic colors**: SGR 30–37 (foreground), 40–47 (background)
- **8 bright colors**: SGR 90–97 (foreground), 100–107 (background)
- **256-color palette**: `\x1b[38;5;<n>m` (foreground), `\x1b[48;5;<n>m` (background)
- **24-bit RGB**: `\x1b[38;2;<r>;<g>;<b>m` (foreground), `\x1b[48;2;<r>;<g>;<b>m` (background)

### Bold Brightening

Bold brightening is a feature where bold text with ANSI colors 0-7 (standard colors) automatically uses the bright color variants 8-15. This matches the behavior of iTerm2's "Use Bright Bold" setting and many traditional terminal emulators.

```python
from par_term_emu_core_rust import Terminal

term = Terminal(80, 24)

# Bold brightening is enabled by default (iTerm2-style)
term.set_bold_brightening(True)

# Bold text with red (color 1) will appear as bright red (color 9)
term.process_str("\x1b[1;31mThis appears bright red\x1b[0m\n")

# Disable bold brightening
term.set_bold_brightening(False)

# Now bold red appears as regular red, just bolded
term.process_str("\x1b[1;31mThis appears regular red (bold)\x1b[0m\n")
```

**Note**: Bold brightening only affects ANSI colors 0-7, not 256-color or RGB colors. When creating snapshots with `create_snapshot()` or taking screenshots with `screenshot()` / `screenshot_to_file()`, the bold brightening setting is automatically applied to the captured colors.

## Faint/Dim Text Alpha (SGR 2)

The faint text alpha controls how dim SGR 2 (faint/dim) text appears. This is the alpha multiplier applied to dim text during rendering.

### Overview

- **Range**: 0.0-1.0 where 0.0 = fully transparent, 1.0 = fully opaque
- **Default**: 0.5 (50% opacity - text is blended with background)
- **SGR Code**: Applied when text has the SGR 2 (dim/faint) attribute

### Usage

```python
from par_term_emu_core_rust import Terminal

term = Terminal(80, 24)

# Check current faint text alpha (default 0.5)
print(f"Alpha: {term.faint_text_alpha()}")  # Output: 0.5

# Make dim text more transparent (more dimmed)
term.set_faint_text_alpha(0.3)

# Process text with dim attribute (SGR 2)
term.process_str("\x1b[2mThis text is dimmed\x1b[0m\n")

# Make dim text less transparent (less dimmed)
term.set_faint_text_alpha(0.7)

# Values are clamped to 0.0-1.0 range
term.set_faint_text_alpha(1.5)  # Becomes 1.0
term.set_faint_text_alpha(-0.5)  # Becomes 0.0
```

**Note**: The faint text alpha is automatically applied when taking screenshots with `screenshot()` / `screenshot_to_file()`. Frontends can query this value via `faint_text_alpha()` to apply consistent dimming during real-time rendering.

## Minimum Contrast Adjustment (iTerm2-Compatible)

The minimum contrast feature automatically adjusts text colors to ensure readability against backgrounds, using the same algorithm as iTerm2.

### Overview

- **Algorithm**: Uses NTSC perceived brightness formula (30% red, 59% green, 11% blue)
- **Hue Preservation**: Adjusts brightness while maintaining the original color hue
- **Range**: 0.0-1.0 where 0.0 = disabled, 0.5 = moderate (default), 1.0 = maximum
- **Default**: 0.5 (moderate contrast adjustment for improved readability)

### Usage in Screenshots

The minimum contrast adjustment is available as a parameter in screenshot methods. The default value is 0.5 (moderate contrast adjustment):

```python
from par_term_emu_core_rust import Terminal

term = Terminal(80, 24)

# Add some low-contrast content
term.process_str("\x1b[38;2;64;64;64m")  # Dark gray text
term.process_str("\x1b[48;2;0;0;0m")  # Black background
term.process_str("This text has poor contrast\n")

# Screenshot WITHOUT minimum contrast (explicitly disable)
term.screenshot_to_file("low_contrast.png", minimum_contrast=0.0)

# Screenshot WITH minimum contrast adjustment (default is 0.5)
term.screenshot_to_file(
    "readable.png",
    minimum_contrast=0.5,  # Recommended value for readability
)

# The adjusted screenshot will automatically lighten the dark gray
# text to ensure at least 0.5 brightness difference from the background
```

### Color Utility Functions

For advanced color manipulation, the library provides standalone functions:

```python
from par_term_emu_core_rust import (
    perceived_brightness_rgb,
    adjust_contrast_rgb,
)

# Calculate perceived brightness (NTSC formula)
brightness = perceived_brightness_rgb(128, 128, 128)  # Returns 0.502

# Adjust colors for minimum contrast
fg = (64, 64, 64)  # Dark gray
bg = (0, 0, 0)  # Black
adjusted = adjust_contrast_rgb(fg, bg, 0.5)  # Returns (128, 128, 128)

# Verify the contrast
fg_brightness = perceived_brightness_rgb(*adjusted)
bg_brightness = perceived_brightness_rgb(*bg)
contrast = abs(fg_brightness - bg_brightness)  # Should be >= 0.5
```

### Additional Color Utilities

The library provides comprehensive color manipulation functions:

```python
from par_term_emu_core_rust import (
    # Brightness adjustments
    lighten_rgb,
    darken_rgb,
    # WCAG accessibility
    color_luminance,
    contrast_ratio,
    meets_wcag_aa,
    meets_wcag_aaa,
    # Color space conversions
    rgb_to_hsl,
    hsl_to_rgb,
    rgb_to_hex,
    hex_to_rgb,
    rgb_to_ansi_256,
    # Color manipulation
    mix_colors,
    complementary_color,
    adjust_saturation,
    adjust_hue,
)

# Example: Check WCAG compliance
ratio = contrast_ratio((0, 0, 0), (255, 255, 255))  # 21.0:1
meets_aa = meets_wcag_aa((0, 0, 0), (255, 255, 255))  # True
```

See the [Color Utility Functions](#color-utility-functions) section earlier in this document for the complete function list, and [Color Utilities](../README.md#color-utilities) in the main README for the Python-level overview.

### How It Works

The minimum contrast algorithm:

1. **Calculate brightness** using NTSC formula for both foreground and background
2. **Check contrast** - if difference >= minimum_contrast, return original color
3. **Determine direction** - lighten or darken based on which color is brighter
4. **Adjust brightness** using parametric interpolation toward white (1,1,1) or black (0,0,0)
5. **Preserve hue** by interpolating all RGB components proportionally

This ensures text remains readable while preserving the visual intent of the original colors.

The adjustment applies to the text colour before faint (SGR 2) dimming, so faint text can end below the minimum contrast.

## Alternate Screen Buffer

The alternate screen buffer allows applications to use a separate screen without affecting the primary buffer. This is commonly used by full-screen applications like vim, less, and tmux.

### Usage

```python
term = Terminal(80, 24)

# Write to primary screen
term.process_str("Main terminal content\n")

# Switch to alternate screen
term.process_str("\x1b[?1049h")

# The alt screen is now active and empty
term.process_str("This is the alternate screen\n")

# Switch back to primary screen
term.process_str("\x1b[?1049l")

# Primary screen content is restored
```

### API

```python
# Check if alt screen is active
if term.is_alt_screen_active():
    print("Using alternate screen")
```

### Use Cases

- Text editors (vim, nano, emacs)
- Pagers (less, more, man)
- Terminal multiplexers (tmux, screen)
- TUI applications
- Interactive prompts

## Mouse Reporting

par-term-emu-core-rust supports multiple mouse tracking protocols, allowing applications to receive mouse events.

### Mouse Modes

| Mode | Description | Enable | Disable |
|------|-------------|--------|---------|
| Off | No mouse tracking (default) | - | `\x1b[?1000l` |
| X10 | Press events only (legacy) | `\x1b[?9h` | `\x1b[?9l` |
| Normal | Press and release | `\x1b[?1000h` | `\x1b[?1000l` |
| Button Event | Press, release, and motion while pressed | `\x1b[?1002h` | `\x1b[?1002l` |
| Any Event | All mouse motion | `\x1b[?1003h` | `\x1b[?1003l` |

### Mouse Encoding Formats

| Format | Description | Enable |
|--------|-------------|--------|
| Default | X11 encoding (limited to 223x223) | Default |
| UTF-8 | Extended coordinates | `\x1b[?1005h` |
| SGR | Modern format (recommended) | `\x1b[?1006h` |
| URXVT | Alternative format | `\x1b[?1015h` |

### Usage

```python
term = Terminal(80, 24)

# Enable normal mouse tracking with SGR encoding
term.process_str("\x1b[?1000h\x1b[?1006h")

# Check current mode
print(f"Mouse mode: {term.mouse_mode()}")  # "normal"

# Simulate a mouse click
event_bytes = term.simulate_mouse_event(
    button=0,  # 0=left, 1=middle, 2=right
    col=10,  # Column (0-based)
    row=5,  # Row (0-based)
    pressed=True,  # True=press, False=release
)

print(f"Mouse event: {event_bytes}")  # b'\x1b[<0;11;6M'
```

### Mouse Event Format (SGR)

- **Press**: `\x1b[<{button};{col};{row}M`
- **Release**: `\x1b[<{button};{col};{row}m`

### Use Cases

- Clickable UI elements
- Text selection
- Drag and drop
- Context menus
- Interactive visualizations

## Bracketed Paste Mode

Bracketed paste mode wraps pasted text with special escape sequences, allowing applications to distinguish between typed and pasted text.

### Usage

```python
term = Terminal(80, 24)

# Enable bracketed paste
term.process_str("\x1b[?2004h")

# Check if enabled
if term.bracketed_paste():
    print("Bracketed paste is active")

    # Get the sequences (returned as bytes objects)
    start = term.get_paste_start()  # Returns: b'\x1b[200~'
    end = term.get_paste_end()  # Returns: b'\x1b[201~'
```

### How It Works

Without bracketed paste:
```text
user pastes: echo "line 1"\necho "line 2"
shell receives: echo "line 1"<Enter>echo "line 2"<Enter>
result: Both commands execute immediately
```

With bracketed paste:
```text
user pastes: echo "line 1"\necho "line 2"
shell receives: \x1b[200~echo "line 1"\necho "line 2"\x1b[201~
result: Shell knows it's a paste, can handle specially
```

### Benefits

1. **Security**: Prevents accidental command execution
2. **Multi-line editing**: Paste code without line-by-line execution
3. **Better UX**: Syntax highlighting, indentation preservation
4. **Special character handling**: Tabs and control characters preserved

### Use Cases

- Safe multi-line command pasting
- Code snippet pasting
- Configuration file content
- SQL queries
- Scripts and functions

## Focus Tracking

Focus tracking allows applications to be notified when the terminal gains or loses focus.

### Usage

```python
term = Terminal(80, 24)

# Enable focus tracking
term.process_str("\x1b[?1004h")

# Get focus events (returned as bytes objects)
focus_in = term.get_focus_in_event()  # Returns: b'\x1b[I'
focus_out = term.get_focus_out_event()  # Returns: b'\x1b[O'
```

### Use Cases

- Pause animations when terminal loses focus
- Update status when regaining focus
- Refresh display on focus
- Conserve resources when not focused

## OSC 52 Clipboard Operations

OSC 52 enables clipboard operations that work over SSH without requiring X11 forwarding, making it ideal for remote terminal sessions.

### Usage

```python
term = Terminal(80, 24)

# Enable clipboard read (disabled by default for security)
term.set_allow_clipboard_read(True)

# Copy text to clipboard
term.process_str("\x1b]52;c;SGVsbG8gV29ybGQh\x07")  # base64 encoded "Hello World!"

# Get clipboard content
clipboard_text = term.clipboard()
print(f"Clipboard: {clipboard_text}")

# Query the stored clipboard; the reply is queued for the application
term.process_str("\x1b]52;c;?\x07")
reply = term.drain_responses()
```

### Security Considerations

- Clipboard read is **disabled by default** to prevent security issues
- Use `set_allow_clipboard_read(True)` to enable reading
- Clipboard writes are enabled by default. Disable them with `set_allow_clipboard_write(False)` for untrusted output
- The core stores clipboard text and queues protocol replies. Frontends integrate with the operating system clipboard
- Only enable reads when necessary for your use case

### Use Cases

- Copy/paste over SSH without X11 forwarding
- Remote server clipboard access
- Terminal multiplexer clipboard sync (tmux, screen)
- IDE/editor integration
- Automated testing scenarios

> **Security:** Always validate clipboard content before processing sensitive data

## General-Purpose File Transfer (OSC 1337)

The core handles iTerm2-compatible downloads via `OSC 1337 File=` sequences and upload requests via `RequestUpload`. Frontends choose where to save downloads and supply upload data.

### Downloads (Host → Terminal)

When a remote host sends a file (e.g., via `imgcat` or shell integration), the terminal handles the base64-decoded payload and triggers events.

**Sequence:** `\x1b]1337;File=name=...;inline=0:...\x07`

```python
# Queue observer events rather than calling terminal methods inside a callback.
pending_transfers = []
term.add_observer(pending_transfers.append, kinds=["file_transfer_completed"])

# Host sends a file sequence (simulated here).
term.process_str("\x1b]1337;File=name=aGVsbG8udHh0;inline=0:SGVsbG8gV29ybGQ=\x07")

# Handle events after process_str() returns.
for event in pending_transfers:
    transfer = term.take_completed_transfer(event["id"])
    if transfer:
        filename = (
            "download.dat"  # Choose a trusted local path, not the remote filename
        )
        data = transfer["data"]
        with open(filename, "wb") as f:
            f.write(data)
        print(f"Downloaded {filename} ({len(data)} bytes)")
pending_transfers.clear()
```

### Uploads (Terminal → Host)

The host can request a file upload via `RequestUpload`.

**Sequence:** `\x1b]1337;RequestUpload=format=tgz\x07`

```python
pending_uploads = []
term.add_observer(pending_uploads.append, kinds=["upload_requested"])
term.process_str("\x1b]1337;RequestUpload=format=tgz\x07")

# Handle requests outside the observer callback, after processing returns.
for event in pending_uploads:
    try:
        with open("archive.tgz", "rb") as f:
            data = f.read()
        term.send_upload_data(data)
    except FileNotFoundError:
        term.cancel_upload()
pending_uploads.clear()

# Forward term.drain_responses() to the host application's input channel.
```

### Configuration

You can limit the maximum allowed transfer size to prevent memory exhaustion:

```python
term.set_max_transfer_size(100 * 1024 * 1024)  # 100 MB limit
```

## OSC 8 Hyperlinks

OSC 8 associates URLs with terminal cells. Frontends render and activate the links.

### Usage

```python
term = Terminal(80, 24)

# Create a hyperlink
term.process_str("\x1b]8;;https://example.com\x07Click here\x1b]8;;\x07\n")

# Check if a cell contains a hyperlink
url = term.get_hyperlink(0, 0)  # Get URL at column 0, row 0
if url:
    print(f"Link found: {url}")
```

### Format

```text
\x1b]8;<params>;<url>\x07<link text>\x1b]8;;\x07
```

- `<params>`: Optional parameters (usually empty)
- `<url>`: Complete URL (http://, https://, file://, etc.)
- `<link text>`: Visible text to display
- Final `\x1b]8;;\x07`: Terminates the hyperlink

### Use Cases

- CLI tool output with documentation links
- Log files with issue tracker references
- TUI applications with clickable navigation
- Error messages with help links
- Git commit output with PR/issue links

> **Tip:** Works in iTerm2, WezTerm, and modern terminal emulators with TUI support

## Notifications (OSC 9/777/99)

Desktop-style notification support for alerting users about events, completions, or errors.

### OSC 9 (Simple Format)

```python
term = Terminal(80, 24)

# Simple notification (message only)
term.process_str("\x1b]9;Build completed successfully!\x07")

# Retrieve notifications
notifications = term.drain_notifications()
for title, message in notifications:
    print(f"{title}: {message}")
```

### OSC 777 (Structured Format)

```python
# Notification with title and message
term.process_str("\x1b]777;notify;Build Status;Compilation successful\x07")

# Get and clear pending notifications
notifications = term.take_notifications()

# Check if notifications pending
if term.has_notifications():
    notifications = term.drain_notifications()
```

### OSC 99 (Kitty Detailed Notifications)

Kitty's desktop notification protocol adds metadata the simpler formats cannot carry: an identifier for grouping or updating, an urgency level, requested actions, chunked payloads, and optional base64 encoding.

**Format:** `OSC 99 ; <metadata> ; <payload> ST` where `<metadata>` is zero or more colon-separated `key=value` pairs and `<payload>` is the title or body text.

| Key | Meaning | Values |
| --- | --- | --- |
| `i` | Notification id (groups/updates a notification) | Any string |
| `d` | Done flag | `1` last chunk (default), `0` more chunks follow |
| `p` | Payload type | `title` (default), `body`. Others are ignored: `?`, `close` and `alive` do nothing, and the payload of `icon`, `buttons` or an unknown type is dropped while the rest of the message applies |
| `e` | Payload encoding | `0` raw (default), `1` base64 |
| `u` | Urgency | `0` low, `1` normal (default), `2` critical |
| `a` | Requested actions | Comma-separated, e.g. `focus,report` |

Unknown metadata keys are ignored for forward compatibility. Chunked notifications accumulate: repeated sequences sharing the same `i` append their payloads to the title or body until a chunk arrives with `d=1`. If no explicit body chunk arrives, the accumulated title text is treated as the message, mirroring OSC 9/777's single-string semantics. A notification with no title and no body is not shown.

```python
term = Terminal(80, 24)

# Simple single-chunk notification (message only)
term.process_str("\x1b]99;;Build finished\x1b\\")
((title, message),) = term.take_notifications()  # ('', 'Build finished')

# Chunked notification: title chunk, then body chunk that completes it
term.process_str("\x1b]99;i=build:d=0:p=title;Build Status\x1b\\")
term.process_str("\x1b]99;i=build:d=1:p=body;Compilation successful\x1b\\")

# Urgency and requested actions
term.process_str("\x1b]99;u=2:a=focus,report;Alert\x1b\\")

# Base64-encoded payload
term.process_str("\x1b]99;e=1;SGVsbG8=\x1b\\")  # payload is "Hello"

# Detailed retrieval exposes the OSC 99 metadata
for n in term.take_notifications_detailed():
    print(n.title, n.message, n.id, n.urgency, n.actions)
```

`take_notifications()` and `drain_notifications()` still return `(title, message)` tuples; `take_notifications_detailed()` returns `Notification` objects whose `id`, `urgency` (`"low"`, `"normal"`, `"critical"`), and `actions` fields carry the OSC 99 metadata. For OSC 9/777 notifications, `id` is `None`, `urgency` is `"normal"`, and `actions` is empty.

### Use Cases

- Long-running command completion alerts
- CI/CD pipeline status updates
- Background process notifications
- Error/warning alerts
- System monitoring alerts
- Test completion notices

> **Note:** Works with iTerm2, ConEmu, Kitty, and other terminal emulators supporting notification protocols

## Progress Bars (OSC 9;4)

ConEmu/Windows Terminal style progress bar support for displaying build progress, download status, and task completion.

### Overview

The OSC 9;4 sequence enables applications to display progress indicators that can be rendered in the terminal emulator's UI (titlebar, tab, taskbar, etc.).

**Supported Progress States:**
- `Hidden` (0): No progress indicator visible
- `Normal` (1): Regular progress bar (0-100%)
- `Error` (2): Progress with error state (red)
- `Indeterminate` (3): Unknown progress (spinner/animation)
- `Warning` (4): Progress with warning state (yellow/amber)

### Usage

```python
from par_term_emu_core_rust import Terminal, ProgressState

term = Terminal(80, 24)

# Show normal progress at 50%
term.process_str("\x1b]9;4;1;50\x07")

# Check progress state
progress = term.progress_bar()
print(f"State: {progress.state}")  # ProgressState.NORMAL
print(f"Progress: {progress.progress}%")  # 50

# Error state at 100%
term.process_str("\x1b]9;4;2;100\x07")

# Indeterminate progress (unknown duration)
term.process_str("\x1b]9;4;3\x07")

# Warning state at 75%
term.process_str("\x1b]9;4;4;75\x07")

# Hide progress bar
term.process_str("\x1b]9;4;0\x07")
# or
term.clear_progress()
```

### Programmatic API

```python
from par_term_emu_core_rust import Terminal, ProgressState

term = Terminal(80, 24)

# Set progress directly using ProgressState enum
term.set_progress(ProgressState.Normal, 33)

# Get progress state and value
if term.has_progress():
    progress = term.progress_bar()
    print(f"State: {progress.state}")  # e.g., ProgressState.NORMAL
    print(f"Progress: {progress.progress}%")  # e.g., 33

# Clear progress
term.clear_progress()
```

### Sequence Format

```text
ESC ] 9 ; 4 ; state [ ; progress ] ST
```

**Parameters:**
- `state`: Progress state (0-4)
  - `0` = Hidden
  - `1` = Normal
  - `2` = Error
  - `3` = Indeterminate
  - `4` = Warning
- `progress`: Progress value (0-100), optional for state 0 and 3

**Examples:**
- `\x1b]9;4;0\x07` - Hide progress
- `\x1b]9;4;1;25\x07` - Normal progress at 25%
- `\x1b]9;4;2;100\x07` - Error state at 100%
- `\x1b]9;4;3\x07` - Indeterminate progress
- `\x1b]9;4;4;80\x07` - Warning at 80%

### Use Cases

**Build Systems:**
```python
# Compilation progress
for i, file in enumerate(source_files):
    progress = int((i / len(source_files)) * 100)
    term.set_progress(ProgressState.Normal, progress)
    compile(file)
term.set_progress(ProgressState.Normal, 100)
term.clear_progress()
```

**Download Progress:**
```python
def download_with_progress(url, dest):
    response = requests.get(url, stream=True)
    total = int(response.headers.get("content-length", 0))
    downloaded = 0

    term.set_progress(ProgressState.Normal, 0)
    with open(dest, "wb") as f:
        for chunk in response.iter_content(chunk_size=8192):
            f.write(chunk)
            downloaded += len(chunk)
            percent = int((downloaded / total) * 100)
            term.set_progress(ProgressState.Normal, percent)
    term.clear_progress()
```

**Test Suites:**
```python
passed = 0
failed = 0
for test in tests:
    result = run_test(test)
    if result.passed:
        passed += 1
    else:
        failed += 1

    progress = int(((passed + failed) / len(tests)) * 100)
    state = ProgressState.Error if failed > 0 else ProgressState.Normal
    term.set_progress(state, progress)

term.clear_progress()
```

**Long-Running Tasks:**
```python
# Show indeterminate progress for unknown duration
term.set_progress(ProgressState.Indeterminate, 0)
perform_task()
term.clear_progress()
```

### Terminal Emulator Support

- **ConEmu**: Native support with taskbar progress
- **Windows Terminal**: Taskbar integration
- **Custom terminals**: Can query via `progress_bar()` API and render in UI

> **Note:** Progress values are automatically clamped to 0-100 range

## Shell Integration

Shell integration (OSC 133) allows terminals to understand the structure of shell prompts and command output.

### Markers

| Marker | Description | Sequence |
|--------|-------------|----------|
| A | Prompt start | `\x1b]133;A\x07` |
| B | Command input start | `\x1b]133;B\x07` |
| C | Command execution start | `\x1b]133;C\x07` |
| D | Command finished | `\x1b]133;D;{exit_code}\x07` |

### Usage

```python
term = Terminal(80, 24)

# Prompt start
term.process_str("\x1b]133;A\x07")
term.process_str("$ ")

# Command input
term.process_str("\x1b]133;B\x07")
term.process_str("ls -la")

# Command execution
term.process_str("\x1b]133;C\x07\n")
term.process_str("total 42\nfile1.txt\nfile2.txt\n")

# Command finished with exit code
term.process_str("\x1b]133;D;0\x07")

# Check state
state = term.shell_integration_state()
print(f"In prompt: {state.in_prompt}")
print(f"In command input: {state.in_command_input}")
print(f"In command output: {state.in_command_output}")
print(f"Current command: {state.current_command}")
print(f"Last exit code: {state.last_exit_code}")
print(f"CWD: {state.cwd}")
```

### Working Directory Tracking

```python
# OSC 7 cwd tracking is opt-in by default (SEC-005): enable it first.
term.set_accept_osc7(True)

# Set current working directory via OSC 7
term.process_str("\x1b]7;file:///home/user/project\x07")

state = term.shell_integration_state()
print(f"CWD: {state.cwd}")  # "/home/user/project"
```

### Remote Host Detection

Remote host information can be reported via OSC 7 (with `user@host` in the URL) or via the dedicated iTerm2 `RemoteHost` sequence:

```python
# OSC 1337 RemoteHost - iTerm2 shell integration
term.process_str("\x1b]1337;RemoteHost=alice@server1.example.com\x07")

state = term.shell_integration_state()
print(f"Hostname: {state.hostname}")  # "server1.example.com"
print(f"Username: {state.username}")  # "alice"

# Also available via badge session variables
vars = term.get_badge_session_variables()
print(f"Host: {vars.get('hostname')}")
```

The `RemoteHost` sequence supports:
- `user@hostname` — sets both username and hostname
- `hostname` — sets hostname only (no username)
- `user@localhost` — clears hostname (treats localhost as local)

A `cwd_changed` event is emitted when the remote host changes, allowing frontends to update their UI.

### Benefits

1. **Jump to prompts**: Navigate command history easily
2. **Command status**: Visual indicators for success/failure
3. **Smart selection**: Click to select commands or output
4. **Command rerun**: Right-click to rerun commands
5. **Directory tracking**: Open new tabs in same directory
6. **Remote host awareness**: Detect SSH sessions and display host info
7. **Duration tracking**: Measure command execution time

### Supported Terminals

- iTerm2
- VS Code integrated terminal
- WezTerm
- Other modern terminals with OSC 133 support

## Triggers & Automation

Register regex patterns to automatically match terminal output and execute actions — highlight matches, send notifications, set bookmarks, update session variables, or emit events for frontend handling.

### Overview

Triggers allow you to create automated behaviors based on terminal content. Key features include:
- **High-performance matching**: Uses `RegexSet` for scanning multiple patterns simultaneously
- **Capture support**: Use `$1`, `$2` capture groups in action parameters. Captured text is inserted as it is, and `$10` is group 10 when the pattern has one
- **Visual feedback**: Highlight matches with custom colors and optional expiry
- **Integration**: Trigger notifications, bookmarks, and shell integration variables

### Usage

```python
from par_term_emu_core_rust import Terminal, TriggerAction

term = Terminal(80, 24)

# Action 1: Highlight "ERROR:" in red
highlight = TriggerAction(
    "highlight",
    {
        "bg_r": "255",
        "bg_g": "0",
        "bg_b": "0",
        "fg_r": "255",
        "fg_g": "255",
        "fg_b": "255",
        "duration_ms": "5000",  # Optional expiry
    },
)

# Action 2: Send notification
notify = TriggerAction(
    "notify",
    {
        "title": "Build Error",
        "message": "Error detected: $1",  # $1 is replaced by capture group 1
    },
)

# Register trigger
term.add_trigger("error_detection", r"ERROR:\s+(.+)", [highlight, notify])

# Process output, then scan it
term.process_str("Compiling...\nERROR: Syntax error in main.rs\n")
term.process_trigger_scans()

# Poll results (for frontend integration)
results = term.poll_action_results()
# results = [{"type": "notify", "title": "Build Error", "message": "Error detected: Syntax error in main.rs", ...}]
```

### Trigger Actions

| Action Type | Parameters | Description |
|-------------|------------|-------------|
| `highlight` | `bg_r/g/b`, `fg_r/g/b`, `duration_ms` | Visually highlight the matched text |
| `notify` | `title`, `message` | Emit a notification event |
| `mark_line` | `label`, `color` | Add a bookmark at the matched line |
| `set_variable` | `name`, `value` | Set a user variable (e.g., for badges), under the `SetUserVar` limits (256 variables, 1 MiB) |
| `run_command` | `command`, `args` | Emit a command execution event |
| `play_sound` | `sound_id`, `volume` | Emit a sound playback event |
| `send_text` | `text`, `delay_ms` | Emit a text input event |
| `split_pane` | `direction`, `command`, `focus_new_pane`, `target` | Emit a pane-split request for the frontend to handle |
| `stop` | (none) | Stop processing subsequent triggers for this match |

### Highlighting

Highlights are overlay regions that move with their text when the screen or a scroll region scrolls, and are dropped when the line leaves the screen. Bookmarks added by `mark_line` (or by hand) move too, and follow their line into the scrollback with a negative row. A resize and scrolls inside left/right margins move neither. A highlight is returned only while the screen it was made on is shown and its cells hold the text it was made on; blanking the alternate screen (modes 1047 and 1049) drops its highlights. You can query active highlights for rendering:

```python
highlights = term.get_trigger_highlights()
for row, start_col, end_col, fg, bg in highlights:
    # Render highlight at (row, start_col) to (row, end_col)
    pass
```

## Coprocess Management

Run external processes alongside the terminal session with automatic output piping. This is useful for status bars, watch scripts, or sidecar processes that need to interact with the terminal.

### Usage

```python
from par_term_emu_core_rust import PtyTerminal, CoprocessConfig
import time

with PtyTerminal(80, 24) as term:
    term.spawn_shell()

    # Configure a coprocess (e.g., a script that monitors a log file)
    config = CoprocessConfig(
        command="tail",
        args=["-f", "/var/log/system.log"],
        copy_terminal_output=False,  # Don't pipe terminal output to this process
        restart_policy="on_failure",  # Restart if it crashes
        restart_delay_ms=1000,  # Wait 1s before restart
    )

    # Start the coprocess
    cid = term.start_coprocess(config)

    # Read output from the coprocess
    while term.is_running():
        output = term.read_from_coprocess(cid)
        for line in output:
            print(f"[Log Monitor] {line}")

        # Check errors
        errors = term.read_coprocess_errors(cid)
        if errors:
            print(f"[Log Error] {errors}")

        time.sleep(0.1)

    term.stop_coprocess(cid)
```

### Features

- **Output Feed**: Optionally pipe all terminal output to the coprocess stdin (`copy_terminal_output=True`)
- **Restart Policies**: `never` (default), `always`, `on_failure`
- **Stderr Capture**: Separate reading of stdout and stderr
- **Lifecycle Management**: Start, stop, and query status of sidecar processes

## Badge Format Support

iTerm2-style badge support allows displaying a text overlay on the terminal with dynamic variable interpolation.

### Usage

```python
# Set badge format with variables
term.set_badge_format(r"\(session.env)/\(session.branch)")

# Set custom variables. Built-in names such as username and hostname cannot
# be set this way: the terminal fills them from OSC 1337 and shell integration.
term.set_badge_session_variable("env", "prod")
term.set_badge_session_variable("branch", "main")

# Evaluate to get display text
badge_text = term.evaluate_badge()  # "prod/main"
```

### Built-in Variables

- `session.hostname`, `session.username`, `session.path` (CWD)
- `session.profile_name`, `session.tty`, `session.term_id`
- `session.columns`, `session.rows`
- `session.last_command`

Variables are automatically updated by Shell Integration (OSC 133, OSC 7, OSC 1337).

When output or a resize changes a variable the format shows, the terminal raises `BadgeChanged` with the new text. Values the host sets itself raise nothing.

## Sixel Graphics

The core decodes Sixel DCS sequences into RGBA graphics. Frontends choose how to render the decoded images.

### Usage

```python
term = Terminal(80, 30)

# Load and display a Sixel image (DCS format)
with open("image.sixel", "rb") as f:
    sixel_data = f.read()
    term.process(sixel_data)

# Check graphics at specific row
graphics = term.graphics_at_row(5)
for graphic in graphics:
    col, row = graphic.position
    print(f"Graphic at row {row}, col {col}")
    print(f"Size: {graphic.width}x{graphic.height} pixels")

# Get total graphics count
count = term.graphics_count()
print(f"Total graphics: {count}")

# Clear all graphics
term.clear_graphics()
```

### Resource Limits and Safety

Graphics (Sixel and Kitty) can be large, so the core enforces per-terminal limits to prevent
pathological memory usage:

- Default limits per terminal:
  - Max bitmap width and height: 16,384 pixels
  - Max pixels: 67,108,864 (64 Mi)
  - Max total memory: 256 MB, shared by both screens
  - Max in-memory graphics: 1,000 per screen (primary and alternate)
  - Max scrollback graphics: 500

### Use Cases

- Display charts and graphs in terminal
- Preview images without GUI
- Data visualization
- Logo/banner display
- Terminal-based image viewers

> **Note:** The core exposes pixel data and placement metadata. Character-based frontends can use half-block rendering, while graphical frontends can draw the image directly.

## Kitty Graphics Protocol

Comprehensive support for the Kitty graphics protocol, including image transmission, display, animation, and Unicode placeholders.

### Overview

The Kitty graphics protocol provides advanced features beyond Sixel:

- **Image Reuse**: Transmit once, display multiple times with shared memory
- **Virtual Placements**: Unicode placeholder-based image rendering
- **Animation Support**: Multi-frame animations with control and timing
- **File Transmission**: Load images from local files
- **Relative Positioning**: `P=`/`Q=` name a parent placement and `H=`/`V=` offset the child from it in cells. The child moves and is deleted with the parent. Refusals reply `ENOPARENT`, `ECYCLE` or `ETOODEEP` (more than 8 levels, counting the children the placement already has); a child of a virtual or scrolled-off parent is placed at the cursor

Reference: [Kitty Graphics Protocol Documentation](https://sw.kovidgoyal.net/kitty/graphics-protocol/)

### Basic Image Display

```python
import base64
from par_term_emu_core_rust import Terminal

term = Terminal(80, 24)

# Read PNG file and encode as base64
with open("image.png", "rb") as f:
    png_data = f.read()
    encoded = base64.standard_b64encode(png_data).decode("ascii")

# Transmit and display (action=T)
# Format: f=100 (PNG), transmission: t=d (direct)
sequence = f"\x1b_Ga=T,f=100,t=d;{encoded}\x1b\\"
term.process_str(sequence)
```

### Image Reuse

```python
# Transmit image without displaying (action=t) with ID=42
sequence = f"\x1b_Ga=t,i=42,f=100,t=d;{encoded}\x1b\\"
term.process_str(sequence)

# Display the same image multiple times at different positions
term.process_str("\x1b_Ga=p,i=42\x1b\\")  # Display at cursor
term.process_str("\x1b[10;20H")  # Move cursor
term.process_str("\x1b_Ga=p,i=42\x1b\\")  # Display again
```

### Animation

```python
import base64
import time

term = Terminal(80, 24)

# Create animation frames
# Frame 1 is the image itself: transmit and display it, then set its gap
with open("frame1.png", "rb") as f:
    frame1 = base64.standard_b64encode(f.read()).decode("ascii")
    term.process_str(f"\x1b_Ga=T,i=100,f=100;{frame1}\x1b\\")
    term.process_str("\x1b_Ga=a,i=100,r=1,z=500\x1b\\")

# Frame 2 (action=f without r= appends a frame)
with open("frame2.png", "rb") as f:
    frame2 = base64.standard_b64encode(f.read()).decode("ascii")
    term.process_str(f"\x1b_Ga=f,i=100,z=500,f=100;{frame2}\x1b\\")

# Set infinite loops (v=1) and start animation (s=3)
term.process_str("\x1b_Ga=a,i=100,v=1\x1b\\")  # Infinite loops
term.process_str("\x1b_Ga=a,i=100,s=3\x1b\\")  # Enable looping

# Update animations (call regularly, e.g., 60Hz)
changed_ids = term.update_animations()
if changed_ids:
    print(f"Animation frames changed for IDs: {changed_ids}")

# Stop animation
term.process_str("\x1b_Ga=a,i=100,s=1\x1b\\")  # Stop
```

### Animation Control

| Control | Parameter | Description |
|---------|-----------|-------------|
| Stop | `s=1` | Stop animation and reset loop counter. The current frame stays shown |
| Loading Mode | `s=2` | Run, and wait at the last frame for more frames instead of looping |
| Enable Looping | `s=3` | Start/resume normal looping playback |
| Loop Count | `v=N` | `v=0`: ignored, `v=1`: infinite, `v=N` (N > 1): N total plays |

### Virtual Placements and Unicode Placeholders

Virtual placements with `U=1` create template images that are displayed where the program prints Unicode placeholder characters. This enables inline image display within text flow.

**How it works:**

1. **Create virtual placement** - Image stored as template, not directly displayed
2. **Placeholder printing** - The program writes the U+10EEEE cells itself, as text. The terminal writes none and does not move the cursor for `U=1`
3. **Metadata encoding** - The program sets colors and diacritics to name the image, the placement and the position
4. **Frontend rendering** - Renderer detects placeholders and looks up virtual placement

```python
# Create virtual placement (U=1, columns x rows specifies placeholder grid size)
term.process_str(f"\x1b_Ga=T,U=1,i=50,p=1,c=3,r=2,f=100;{encoded}\x1b\\")

# Print the 3x2 cells. The foreground color is the image id (50), the
# underline color the placement id (1), and the two diacritics after U+10EEEE
# are the row and the column (U+0305 = 0, U+030D = 1, U+030E = 2).
marks = ["\u0305", "\u030d", "\u030e"]
term.process_str("\x1b[38;2;0;0;50m\x1b[58;2;0;0;1m")
for row in range(2):
    cells = "".join("\U0010eeee" + marks[row] + marks[col] for col in range(3))
    term.process_str(cells + "\r\n")
term.process_str("\x1b[39m\x1b[59m")
```

**Implementation details:**
- Placeholder character: U+10EEEE (Unicode private use area)
- Image ID encoded in foreground RGB: `(r, g, b)` = `((id>>16)&0xFF, (id>>8)&0xFF, id&0xFF)`
- Placement ID encoded in underline color using same RGB encoding
- MSB support: Image IDs > 24 bits encode upper byte in third diacritic
- Diacritics: 297 combining marks, for the values 0-296
- Grid: the program prints one placeholder per cell of the `cols × rows` area

**Frontend integration:**
```text
For each cell containing U+10EEEE:
    Decode the image ID from the foreground color and optional third diacritic.
    Decode the placement ID from the underline color.
    Decode the row and column from the first two diacritics.
    Look up the virtual placement with GraphicsStore::get_virtual_placement.
    Render the corresponding portion of the virtual placement.
```

This is renderer pseudocode using the Rust graphics store, not a Python API.

Raster screenshots draw placeholder cells this way: a diacritic a cell leaves out comes from the placeholder to its left, a placement id of 0 matches any placement of the image, and the image keeps its aspect ratio, centred in its `cols × rows` area. `sixel_mode="disabled"` leaves the cells blank, and SVG screenshots hold no images.

### File Transmission

```python
# Transmit from file (t=f)
# Note: File path data is base64 encoded (like all payload data)
file_path = "/path/to/image.png"
file_path_b64 = base64.standard_b64encode(file_path.encode()).decode()
term.set_allow_file_media("all")  # t=f is refused by default ("temp_only")
term.process_str(f"\x1b_Ga=T,f=100,t=f;{file_path_b64}\x1b\\")

# The parser will:
# 1. Decode the base64 to get the file path string
# 2. Read the image data from the file
# 3. Decode the image (PNG format)
# 4. Display the image
```

> **Note:** `t=f` loads only after the embedder opts in with `set_allow_file_media("all")`. The default `"temp_only"` mode refuses `t=f` and loads `t=t` only for spec-named temp files under an allowed temp root. See [SECURITY.md](SECURITY.md#kitty-graphics-protocol-file-transmission).

### Delete Images

```python
# Delete all images
term.process_str("\x1b_Ga=d,d=a\x1b\\")

# Delete all placements of an image, keeping its data
term.process_str("\x1b_Ga=d,d=i,i=42\x1b\\")

# Delete all placements of an image and free its data
term.process_str("\x1b_Ga=d,d=I,i=42\x1b\\")

# Delete the placements that cover a cell (column 3, row 2; 1-based)
term.process_str("\x1b_Ga=d,d=p,x=3,y=2\x1b\\")
```

### Key Parameters

| Parameter | Key | Description | Example |
|-----------|-----|-------------|---------|
| Action | `a` | Action to perform | `a=T` (transmit and display) |
| Image ID | `i` | Image identifier for reuse | `i=42` |
| Placement ID | `p` | Placement identifier | `p=1` |
| Format | `f` | Image format | `f=100` (PNG), `f=32` (RGBA), `f=24` (RGB) |
| Transmission | `t` | Transmission medium | `t=d` (direct), `t=f` (file; requires `set_allow_file_media("all")`) |
| Frame Number | `r` | Animation frame to edit in place (on `a=f`; without it a frame is appended) | `r=1` |
| Frame Delay | `z` | Delay in milliseconds | `z=500` |
| Virtual | `U` | Virtual placement flag | `U=1` |
| Columns | `c` | Columns for virtual placement. Missing or 0: the image width divided by the cell width, rounded up; at most 16384 | `c=3` |
| Rows | `r` | Rows for virtual placement. Missing or 0: the image height divided by the cell height, rounded up; at most 16384 | `r=2` |
| Loop Count | `v` | Animation loop count | `v=1` (infinite) |

**Note:** The `r` parameter is context-dependent - it's used for frame number in animations and row count in virtual placements. The `v` parameter is used for both image height and animation loop count depending on context.

### Actions

| Action | Code | Description |
|--------|------|-------------|
| Transmit | `a=t` | Transmit image without displaying |
| Transmit & Display | `a=T` | Transmit and display |
| Query | `a=q` | Query terminal capabilities |
| Put | `a=p` | Display previously transmitted image |
| Delete | `a=d` | Delete images/placements |
| Frame | `a=f` | Add an animation frame to an image, or edit one in place (`r=`) |
| Animation Control | `a=a` | Control animation playback |

### Use Cases

- Display high-quality images with efficient memory usage
- Create animated graphics in the terminal
- Build interactive UIs with image-based elements
- Preview images in terminal-based file managers
- Display charts and visualizations with animations

> **Tip:** Kitty protocol is more efficient than Sixel for repeated image display due to image reuse capability

## Synchronized Updates

Synchronized updates (DEC 2026) enable flicker-free terminal rendering by batching screen updates.

### Usage

```python
term = Terminal(80, 24)

# Enable synchronized updates
term.process_str("\x1b[?2026h")

# Perform multiple updates
term.process_str("\x1b[2J")  # Clear screen
term.process_str("\x1b[1;1HLine 1\n")
term.process_str("Line 2\n")
term.process_str("Line 3\n")

# Flush all updates at once (flicker-free)
term.flush_synchronized_updates()

# Disable synchronized updates
term.process_str("\x1b[?2026l")
```

### Benefits

1. **Eliminates flicker** during complex screen updates
2. **Improves performance** by reducing redraws
3. **Smoother animations** in TUI applications
4. **Batch processing** of multiple escape sequences

### Use Cases

- TUI frameworks (Textual, Rich, etc.)
- Game rendering in terminal
- Dashboard updates
- Live data visualization
- Progress bar animations

## Kitty Keyboard Protocol

Progressive enhancement for keyboard handling with flags for disambiguation and event reporting. Each screen has its own keyboard flags and a stack of 4096 entries. Leaving the alternate screen drops that screen's flags and brings back the main screen's.

### Usage

```python
term = Terminal(80, 24)

# Set keyboard protocol flags
# Flags: 1=disambiguate, 2=report events, 4=alternate keys, 8=report all, 16=associated text
flags = 1 | 2  # Disambiguate + report events
term.set_keyboard_flags(flags, mode=1)  # mode: 1=replace flags, 2=add flags

# Query current flags
term.query_keyboard_flags()
responses = term.drain_responses()
print(f"Keyboard responses: {responses}")

# Get current flags
current_flags = term.keyboard_flags()
print(f"Active flags: {current_flags}")

# Push flags to stack
term.push_keyboard_flags(flags)

# Pop flags from stack
term.pop_keyboard_flags(count=1)
```

> **Note:** Each screen has its own keyboard flags and a stack of 4096 entries. Leaving the alternate screen drops that screen's flags and brings back the main screen's. A full-screen program that ends without its pop therefore leaves nothing behind in the shell.

### Flag Meanings

| Flag | Value | Description |
|------|-------|-------------|
| Disambiguate | 1 | Distinguish special keys (Ctrl+I vs Tab) |
| Report Events | 2 | Report key press and release events |
| Alternate Keys | 4 | Enable alternate key representations |
| Report All | 8 | Report all text/special keys |
| Associated Text | 16 | Include associated text with events |

### Use Cases

- Advanced key binding in editors
- Distinguishing Ctrl+I from Tab
- Capturing key release events
- Full keyboard event handling in TUI apps
- Game controls in terminal

> **Note:** A push past 4096 entries drops the oldest.

## Underline Styles

Modern underline styles (SGR 4:x) for text decoration beyond basic underlining.

### Styles

```python
term = Terminal(80, 24)

# No underline
term.process_str("\x1b[4:0mNo underline\x1b[0m\n")

# Straight underline (default)
term.process_str("\x1b[4:1mStraight underline\x1b[0m\n")
term.process_str("\x1b[4mAlso straight\x1b[0m\n")

# Double underline
term.process_str("\x1b[4:2mDouble underline\x1b[0m\n")

# Curly underline (spell check, errors)
term.process_str("\x1b[4:3mCurly underline\x1b[0m\n")

# Dotted underline
term.process_str("\x1b[4:4mDotted underline\x1b[0m\n")

# Dashed underline
term.process_str("\x1b[4:5mDashed underline\x1b[0m\n")

# Colored underline (if supported)
term.process_str("\x1b[4:1;58:2:255:0:0mRed underline\x1b[0m\n")
```

### Use Cases

- Spell checking indicators (curly underline)
- Grammar errors (different style from spelling)
- Hyperlink styling (dotted/dashed)
- Emphasis variations (double underline)
- Syntax highlighting in editors

> **Tip:** Combine with underline color (SGR 58) for rich text decoration

## VT420 Rectangle Operations

VT420 rectangle operations provide advanced text editing capabilities that work on rectangular regions of the screen, enabling efficient manipulation of specific areas without affecting surrounding content.

### Overview

Rectangle operations are powerful tools for:
- Filling regions with specific characters
- Copying rectangular text blocks
- Erasing specific areas
- Modifying attributes in rectangular regions
- Verifying screen content with checksums

All rectangle coordinates are 1-indexed (following VT convention).

### Fill Rectangular Area (DECFRA)

Fill a rectangle with a specific character using current text attributes.

```python
from par_term_emu_core_rust import Terminal

term = Terminal(80, 24)

# Set attributes for the fill
term.process_str("\x1b[1;31m")  # Bold red

# Fill rectangle from (5,10) to (10,40) with 'X' (ASCII 88)
# ESC [ Pc ; Pt ; Pl ; Pb ; Pr $ x
term.process_str("\x1b[88;5;10;10;40$x")

term.process_str("\x1b[0m")  # Reset
```

**Parameters:**
- `Pc`: Character code (e.g., 88='X', 42='*', 32=' ')
- `Pt`: Top row (1-indexed)
- `Pl`: Left column (1-indexed)
- `Pb`: Bottom row (1-indexed)
- `Pr`: Right column (1-indexed)

### Copy Rectangular Area (DECCRA)

Copy a rectangular region to a different location on screen.

```python
# Copy rectangle from (2,5) to (8,25) to position (12,5)
# ESC [ Pts ; Pls ; Pbs ; Prs ; Pps ; Ptd ; Pld ; Ppd $ v
term.process_str("\x1b[2;5;8;25;1;12;5;1$v")
```

**Parameters:**
- `Pts`, `Pls`, `Pbs`, `Prs`: Source rectangle (top, left, bottom, right)
- `Pps`: Source page (use 1 for current screen)
- `Ptd`, `Pld`: Destination (top, left)
- `Ppd`: Destination page (use 1 for current screen)

**Use Cases:**
- Duplicating text blocks
- Moving UI elements
- Copying menu items
- Implementing undo/redo buffers

### Erase Rectangular Areas

Two types of erase operations with different behaviors:

#### DECSERA - Selective Erase (Respects Protection)

```python
# Selectively erase rectangle (skips protected characters)
# ESC [ Pt ; Pl ; Pb ; Pr $ {
term.process_str("\x1b[5;10;15;60${")
```

#### DECERA - Unconditional Erase

```python
# Erase rectangle unconditionally (ignores protection)
# ESC [ Pt ; Pl ; Pb ; Pr $ z
term.process_str("\x1b[5;10;15;60$z")
```

**Difference:**
- **DECSERA** (`${`): Respects character protection (set via DECSCA)
- **DECERA** (`$z`): Erases all characters regardless of protection

### Change Attributes in Rectangle (DECCARA)

Apply SGR attributes to text in a rectangular region without changing the text itself.

```python
# Make text in rectangle bold and underlined
# ESC [ Pt ; Pl ; Pb ; Pr ; Ps $ r
term.process_str("\x1b[5;10;15;60;1;4$r")
```

**Supported Attributes:**
- `0`: Reset attributes
- `1`: Bold
- `4`: Underline
- `5`: Blink
- `7`: Reverse video
- `8`: Hidden

**Example - Highlight Code Block:**

```python
term = Terminal(80, 30)

# Write code
term.process_str("def hello():\n")
term.process_str("    print('Hello')\n")
term.process_str("    return True\n")

# Apply bold to the entire function (rows 1-3, cols 1-20)
term.process_str("\x1b[1;1;3;20;1$r")
```

### Reverse Attributes in Rectangle (DECRARA)

Toggle (reverse) specific attributes in a rectangular region.

```python
# Toggle bold attribute in rectangle
# ESC [ Pt ; Pl ; Pb ; Pr ; Ps $ t
term.process_str("\x1b[5;10;15;60;1$t")
```

**Reversible Attributes:**
- `0`: Toggle bold, underline, blink, and reverse video
- `1`: Bold
- `4`: Underline
- `5`: Blink
- `7`: Reverse video
- `8`: Hidden

**Behavior:**
- If attribute is **set**, it's **cleared**
- If attribute is **cleared**, it's **set**

### Request Checksum of Rectangle (DECRQCRA)

Calculate and retrieve a 16-bit checksum of a rectangular area for verification.

```python
# Request checksum of rectangle
# ESC [ Pi ; Pg ; Pt ; Pl ; Pb ; Pr * y
term.process_str("\x1b[42;1;5;10;15;60*y")

# Get response: DCS 42 ! ~ xxxx ST
responses = term.drain_responses()
for response in responses:
    print(f"Checksum response: {response}")
```

**Parameters:**
- `Pi`: Request ID (echoed in response)
- `Pg`: Page number (use 1 for current screen)
- `Pt`, `Pl`, `Pb`, `Pr`: Rectangle coordinates

**Response Format:** `DCS Pi ! ~ xxxx ST`
- `Pi`: Request ID (from request)
- `xxxx`: 16-bit checksum (4 hex digits)

**Use Cases:**
- Verifying screen updates
- Testing terminal emulation accuracy
- Detecting screen corruption
- Automated testing

### Select Attribute Change Extent (DECSACE)

Control how DECCARA and DECRARA apply attributes - either in stream mode (wrapping at line boundaries) or rectangle mode (strict boundaries).

```python
# Set rectangle mode (default, strict boundaries)
# ESC [ Ps * x
term.process_str("\x1b[2*x")

# Apply attributes in rectangle mode
term.process_str("\x1b[5;10;15;60;1$r")

# Set stream mode (wraps at line boundaries)
term.process_str("\x1b[1*x")

# Apply attributes in stream mode
term.process_str("\x1b[5;10;15;60;1$r")
```

**Modes:**
- `Ps = 0` or `1`: **Stream mode** - attributes flow with text, wrapping at line boundaries
- `Ps = 2`: **Rectangle mode** (default) - strict rectangular boundaries

### Complete Example - Text Editor Highlighting

```python
from par_term_emu_core_rust import Terminal

term = Terminal(80, 30)

# Draw a simple code editor interface
term.process_str("\x1b[2J\x1b[H")  # Clear and home

# Write some code
code = """
def calculate(x, y):
    result = x + y
    return result

value = calculate(10, 20)
print(f"Result: {value}")
"""

term.process_str(code)

# Highlight function definition (rows 2-4, bold)
term.process_str("\x1b[2;1;4;25;1$r")  # DECCARA changes attributes, not colors

# Highlight variable name (row 6, reverse video)
term.process_str("\x1b[6;1;6;25;7$r")  # Reverse video

# Fill a margin indicator (column 80, rows 1-30)
term.process_str("\x1b[124;1;80;30;80$x")  # Fill with '|' (ASCII 124)

# Get checksum of highlighted area
term.process_str("\x1b[1;1;2;1;6;30*y")
responses = term.drain_responses()
print(f"Checksum: {responses}")

print(term.content())
```

### Use Cases

**Text Editors:**
- Syntax highlighting rectangles
- Block selection and editing
- Column editing mode
- Visual block mode (vim)

**UI Applications:**
- Drawing borders and boxes
- Clearing menu areas
- Highlighting selections
- Status bar updates

**Games and Visualization:**
- Drawing game boards
- Clearing play areas
- Updating score regions
- Animation frames

**Testing and Verification:**
- Checksums for regression testing
- Screen update validation
- Terminal emulation testing

### Compatibility Notes

- All rectangle operations use 1-indexed coordinates (VT convention)
- Coordinates are clamped to screen boundaries
- DECCARA and DECRARA behavior affected by DECSACE mode
- Character protection (DECSCA) affects DECSERA but not DECERA
- Page parameters default to 1 (current screen/page)

## Unicode Support

par-term-emu-core-rust has full Unicode support, including:

### Wide Characters

Characters that occupy two terminal columns:
- **CJK characters**: 你好, こんにちは, 안녕하세요
- **Emoji**: 😀 🎉 🚀 ❤️
- **Fullwidth characters**: ＡＢＣ１２３

```python
term = Terminal(80, 24)

# Wide characters are properly handled
term.process_str("Hello 世界 🌍\n")

# The cursor advances by 2 for wide characters
term.process_str("😀")  # Cursor advances by 2 columns
```

### Character Support

- **Basic Latin**: A-Z, a-z, 0-9
- **Latin Extended**: àáâã, ñ, ç, etc.
- **Greek**: αβγδ, ΑΒΓ∆
- **Cyrillic**: абвг, АБВГ
- **Arabic**: العربية
- **Hebrew**: עברית
- **CJK**: 中文, 日本語, 한국어
- **Emoji**: 😀🎉🚀❤️💯
- **Symbols**: ←→↑↓, ✓✗, ★☆
- **Math**: ∀∃∅∞∑∏√∫
- **Box drawing**: ┌─┐│└┘

### Normalization

The terminal handles:
- Combining characters (e.g., é = e + ́)
- Emoji modifiers (skin tones, gender variants)
- Zero-width joiners
- Variation selectors

### Example

```python
from par_term_emu_core_rust import Terminal

term = Terminal(100, 30)

# Mix of different scripts
term.process_str("English, 中文, 日本語, 한국어, العربية\n")

# Emoji
term.process_str("😀 😃 😄 😁 😆 😅 🤣 😂\n")

# Box drawing
term.process_str("┌─────────┐\n")
term.process_str("│ Hello! │\n")
term.process_str("└─────────┘\n")

# Colored emoji
term.process_str("\x1b[31m❤️ 🔴 🌹\x1b[0m\n")
```

### Configurable Unicode Width

Control how character widths are calculated for proper terminal alignment:

```python
from par_term_emu_core_rust import (
    Terminal,
    WidthConfig,
    UnicodeVersion,
    AmbiguousWidth,
    char_width,
    str_width,
    is_east_asian_ambiguous,
)

term = Terminal(80, 24)

# Default: Western settings (ambiguous chars = 1 cell)
print(term.char_width("α"))  # 1

# CJK environment: ambiguous chars = 2 cells
term.set_width_config(WidthConfig.cjk())
print(term.char_width("α"))  # 2

# Fine-grained control
term.set_ambiguous_width(AmbiguousWidth.Wide)
term.set_unicode_version(UnicodeVersion.Unicode15)

# Get current config
config = term.width_config()
print(f"Version: {config.unicode_version}")
print(f"Ambiguous: {config.ambiguous_width}")

# Standalone width functions
print(char_width("日"))  # 2 - CJK
print(char_width("α", WidthConfig.cjk()))  # 2 - Greek with CJK config
print(str_width("Hello日本"))  # 9 - mixed text
print(is_east_asian_ambiguous("α"))  # True

# Convenience functions for CJK
from par_term_emu_core_rust import char_width_cjk, str_width_cjk

print(char_width_cjk("α"))  # 2
print(str_width_cjk("αβγ"))  # 6
```

**Width Configuration:**

| Setting | Description |
|---------|-------------|
| `UnicodeVersion.Auto` | Default version preference; widths use the `unicode-width` dependency |
| `UnicodeVersion.Unicode9` - `Unicode16` | Stored version preference; currently does not select different width tables |
| `AmbiguousWidth.Narrow` | Ambiguous characters = 1 cell (Western default) |
| `AmbiguousWidth.Wide` | Ambiguous characters = 2 cells (CJK environments) |

**East Asian Ambiguous Characters:**

These characters have uncertain width depending on context:
- Greek letters (α, β, γ, Ω)
- Cyrillic letters (А, Б, В)
- Mathematical symbols (∀, ∃, ∞)
- Box-drawing characters (─, │, ┌, ┐)
- Various punctuation and symbols

Use `AmbiguousWidth.Wide` for CJK-centric applications where these should occupy 2 cells. Width calculation uses the `unicode-width` dependency regardless of the stored Unicode version preference. The standalone `str_width()` sums individual character widths rather than shaping grapheme clusters.

## Buffer Export

**Feature:** Export entire terminal buffer (scrollback + current screen) as plain text or with ANSI styling.

### Overview

Buffer export allows you to save the complete terminal session including all scrollback history. Two export modes are available:

1. **Plain text export** (`export_text()`) - Clean text without any styling or escape sequences
2. **Styled export** (`export_styled()`) - Full ANSI sequences preserved for color and formatting

### Usage

#### Plain Text Export

Export the entire buffer as plain text, stripping all formatting:

```python
from par_term_emu_core_rust import Terminal

term = Terminal(80, 24, scrollback=1000)

# Generate some content
for i in range(100):
    term.process_str(f"\x1b[1;{31 + i % 7}mLine {i}\x1b[0m\n")

# Export as plain text (no styling)
plain_text = term.export_text()

# Save to file
with open("session.txt", "w") as f:
    f.write(plain_text)
```

**Characteristics:**
- All ANSI escape sequences removed
- Colors and text attributes stripped
- Trailing spaces trimmed from each line
- Wrapped lines properly handled (no newline between wrapped segments)
- Empty lines preserved
- Graphics (Sixel, etc.) excluded

#### Styled Export

Export the entire buffer with all ANSI styling preserved:

```python
from par_term_emu_core_rust import Terminal

term = Terminal(80, 24, scrollback=1000)

# Generate styled content
term.process_str("\x1b[1;31mError:\x1b[0m Connection failed\n")
term.process_str("\x1b[1;33mWarning:\x1b[0m Retrying...\n")
term.process_str("\x1b[1;32mSuccess:\x1b[0m Connected\n")

# Export with ANSI styling
styled_text = term.export_styled()

# Save to file (viewable with cat or less -R)
with open("session.ansi", "w") as f:
    f.write(styled_text)
```

**Characteristics:**
- Full ANSI escape sequences for colors and text attributes
- Efficient generation (only emits changes, not redundant escapes)
- Trailing spaces trimmed from each line
- Wrapped lines properly handled
- Preserves bold, italic, underline, colors, etc.
- Graphics (Sixel) excluded (use styled text only)

### PTY Session Export

Buffer export works seamlessly with PTY sessions to capture interactive shell output:

```python
from par_term_emu_core_rust import PtyTerminal
import time

with PtyTerminal(80, 24, scrollback=5000) as pty:
    pty.spawn_shell()

    # Run some commands
    pty.write_str("ls -la --color=always\n")
    time.sleep(0.5)

    pty.write_str("git status\n")
    time.sleep(0.5)

    pty.write_str("neofetch\n")
    time.sleep(1)

    # Export entire session with colors
    session_log = pty.export_styled()

    # Save session log
    with open("shell_session.log", "w") as f:
        f.write(session_log)

    # Also save plain text version
    plain_log = pty.export_text()
    with open("shell_session.txt", "w") as f:
        f.write(plain_log)
```

#### Graphics Limits for PTY Sessions

When using `PtyTerminal`, you can configure graphics limits for both Sixel and Kitty protocols. This is especially useful if the PTY will display untrusted content that might emit large images:

```python
from par_term_emu_core_rust import PtyTerminal

with PtyTerminal(80, 24, scrollback=5000) as pty:
    # Access the underlying terminal to configure graphics limits
    # Note: Graphics limits are managed through the GraphicsStore
    pty.spawn_shell()
    pty.write_str("cat image.sixel\n")
    # ... interact as normal ...
```

Graphics limits apply to both Sixel and Kitty protocol images and are enforced by the GraphicsStore.

### Use Cases

#### Session Logging

Record terminal sessions for later review:

```python
# Development debugging
with PtyTerminal(120, 40, scrollback=10000) as pty:
    pty.spawn_shell()
    # ... interactive work ...

    # Save full session with colors
    with open(f"session_{datetime.now().isoformat()}.log", "w") as f:
        f.write(pty.export_styled())
```

#### Automated Testing

Capture test output for comparison or archival:

```python
term = Terminal(80, 24)
run_tests(term)  # Function that writes test output

# Compare against expected output
actual = term.export_text()
expected = open("expected_output.txt").read()
assert actual == expected
```

#### Documentation Generation

Extract terminal output for documentation:

```python
term = Terminal(100, 30)
term.process_str("$ mycommand --help\n")
# ... command output ...

# Export for inclusion in docs
help_text = term.export_text()
with open("docs/cli-help.txt", "w") as f:
    f.write(help_text)
```

#### Clipboard Integration

Copy entire terminal session to clipboard:

```python
import pyperclip

term = Terminal(80, 24)
# ... work in terminal ...

# Copy plain text to clipboard
pyperclip.copy(term.export_text())
```

### API Reference

Both `Terminal` and `PtyTerminal` classes provide:

- **`export_text() -> str`**
  - Returns entire buffer (scrollback + current screen) as plain text
  - No styling, colors, or graphics
  - Suitable for processing, searching, or archival

- **`export_styled() -> str`**
  - Returns entire buffer with ANSI escape sequences
  - Full color and text attribute preservation
  - Viewable with standard tools (`cat`, `less -R`, `bat`)
  - Suitable for session replay or visual archival

### Performance Notes

- Pre-allocated buffers minimize allocations
- Efficient string building optimized for large outputs
- Styled export only emits escape sequence changes (not redundant)
- Both methods handle large scrollback buffers efficiently (10K+ lines)

## Scrollback Storage and Resize

**Feature:** Per-line scrollback storage — resizing never rebuilds history.

### Overview

Scrollback is stored as one boxed row per line, oldest first. Each line keeps the column width it had when it scrolled off the screen. When the terminal is resized, only the visible screen is reflowed; stored scrollback lines are never reallocated, copied, or re-wrapped — resize cost is bounded by the viewport rows, regardless of scrollback depth (a resize with a full 10k-line scrollback no longer copies 180+ MB).

### Behavior

**Width Increase (e.g., 80 to 120 columns):**
- The visible screen is reflowed; stored scrollback lines keep their 80-column width
- Renderers pad short history lines to the current width when drawing

**Width Decrease (e.g., 120 to 80 columns):**
- The visible screen is reflowed; stored scrollback lines keep their wider original width
- Existing history rows are not re-wrapped
- If visible-screen reflow produces excess rows, they enter scrollback and can evict the oldest history at `max_scrollback`

**Height-Only Changes:**
- A shrink keeps the cursor's line, on each screen: rows below the cursor go first, then rows leave from the top
- Rows that leave the primary screen enter scrollback (and can evict the oldest history at `max_scrollback`); the alternate screen keeps none
- The cursor, the saved cursor and images move up with their lines
- Growing adds blank rows at the bottom and pulls nothing back from scrollback

**Where the cursor lands after a width change:**
- On its own text: the same column of the same logical line, so a shell that redraws its prompt in place rewrites the prompt's row and no other
- On the screen's first row when the reflow pushed its own row into the scrollback
- On its line's last row when it stood past the line's text, as far past the text as the row has room
- On its own row when it stood below the last text: it is not moved back onto the text
- A pending wrap survives only where the cursor lands in the last column; the saved cursor follows its line the same way, unless an application saved it on the alternate screen

### Preserved for Retained History

- All text content, colors, attributes, and hyperlink associations of retained lines
- Wrap flags of retained lines
- Oldest-first line ordering and `max_scrollback` eviction semantics (each eviction drops one small allocation)

### Example

```python
from par_term_emu_core_rust import Terminal

# Create terminal with scrollback
term = Terminal(80, 24, scrollback=1000)

# Write content that wraps
term.process_str("A" * 100 + "\n")  # Wraps at 80 cols

# Scroll into scrollback
for _ in range(30):
    term.process_str("\n")

print(f"Scrollback: {term.scrollback_len()} lines")

# Resize wider - scrollback content is untouched (line count and text unchanged)
term.resize(120, 24)
print(f"After resize to 120: {term.scrollback_len()} lines")

# History lines carry their original 80-col width; the visible screen reflows
```

### Opt-In Resize and Storage Modes (Rust)

Three Rust-only `Terminal` settings change the behavior above. They have no Python bindings (the flat `Terminal` class is frozen) and are all off by default. Usage and a code sample are in [RUST_USAGE.md](RUST_USAGE.md#resize-and-scrollback-modes).

| Mode | Enable with | Resize and storage behavior |
|------|-------------|-----------------------------|
| Default | (nothing) | Only the visible screen reflows. Stored scrollback lines keep the width they scrolled off at. Each stored line keeps its full width. The cursor and the saved cursor follow their lines on the visible screen, to the first row at the least. |
| xterm.js reflow | `set_xterm_resize(true)` | The primary screen and its scrollback reflow as one buffer. The cursor, saved cursor, and viewport follow their lines. A taller screen pulls lines back from the scrollback. `take_buffer_reflow()` reports where each line went. |
| Compact storage | `set_compact_scrollback(true)` | Lines enter the scrollback without their trailing default cells. Reads, snapshots, and resize behavior are unchanged. |

The modes combine freely. Compact storage is orthogonal to the resize mode, and the xterm.js reflow test suite runs with both on.

**When to choose each:**

- **Default** for a host that renders history at each line's stored width and wants resize cost bounded by the viewport rows.
- **xterm.js reflow** for a host that mirrors xterm.js behavior or needs history to rewrap to the new width. Resize cost grows with scrollback depth, because every logical line is rewrapped across the scrollback and the screen.
- **Compact storage** for deep scrollback of mostly short lines, where full-width rows waste memory and copy time. It costs nothing on the read side because a short line reads like one padded with default cells. Wrapped lines keep their full width.

Two further settings are independent of the resize mode. `set_max_scrollback(n)` changes the scrollback capacity of a running terminal and drops the oldest lines like a scroll at capacity when it shrinks. `set_codepoint_widths(true)` counts emoji sequences per code point (`wcwidth`-style) instead of per grapheme cluster, so the grid agrees with hosts that measure text with `wcwidth`.

### Technical Details

- Storage is `Vec<Box<[Cell]>>` (one allocation per line at its own width)
- The snapshot payload (`GridSnapshot.scrollback_cells`) stays a flat, oldest-first, one-line-per-`cols` serialization for wire compatibility
- Wide characters are never split: a stored line carries the same cells it had on screen

## Terminal Notifications

Advanced notification system for terminal events with configurable triggers and alerts.

### Overview

The notification system provides a comprehensive framework for handling terminal events through various notification mechanisms:

- **Multiple Trigger Types**: Bell, Activity, Silence, and Custom
- **Alert Mechanisms**: Desktop notifications, sound alerts, visual alerts
- **Event Logging**: Track all notification events with timestamps
- **Configurable Thresholds**: Fine-tune when notifications trigger
- **Custom Notifications**: Register and trigger custom events

### Configuration

```python
from par_term_emu_core_rust import Terminal

term = Terminal(80, 24)

# Get current notification configuration
config = term.get_notification_config()

# Configure bell notifications
config.bell_desktop = True  # Enable desktop notifications
config.bell_sound = 75  # Sound volume (0-100, 0 = disabled)
config.bell_visual = True  # Enable visual alerts

# Configure activity detection
config.activity_enabled = True
config.activity_threshold = 10  # Minimum seconds between activity notifications

# Configure silence detection
config.silence_enabled = True
config.silence_threshold = 300  # Seconds of silence before trigger

# Apply configuration
term.set_notification_config(config)
```

### Triggering Notifications

```python
# Manual notification triggers
term.trigger_notification("Bell", "Desktop", "Terminal bell rang")
term.trigger_notification("Activity", "Sound(50)", None)
term.trigger_notification("Silence", "Visual", None)

# Bell event integration
term.handle_bell_notification()  # Uses configured bell alerts

# Custom notifications
term.register_custom_trigger(1, "Build completed")
term.register_custom_trigger(2, "Test failed")

term.trigger_custom_notification(1, "Desktop")
term.trigger_custom_notification(2, "Sound(100)")
```

### Event Management

```python
# Get notification events
events = term.get_notification_events()
for event in events:
    print(f"Trigger: {event.trigger}")
    print(f"Alert: {event.alert}")
    print(f"Message: {event.message}")
    print(f"Timestamp: {event.timestamp}")
    print(f"Delivered: {event.delivered}")

# Mark events as delivered
for i, event in enumerate(events):
    if not event.delivered:
        # Handle notification (send to system, play sound, etc.)
        send_system_notification(event.message or event.trigger)
        # Mark as delivered
        term.mark_notification_delivered(i)

# Clear processed events
term.clear_notification_events()
```

### Activity and Silence Detection

```python
# Update activity timestamp (call when terminal receives input/output)
term.update_activity()


# Call this on each event-loop tick, including ticks with no terminal output.
def notification_tick(data: bytes = b"") -> None:
    if data:
        term.process(data)
        term.update_activity()

    term.check_silence()  # Triggers notification if threshold exceeded
    term.check_activity()  # Rate-limited notification for activity since the last event
```

### Notification Types

**Trigger Types:**
- `Bell`: Terminal bell event (BEL character or visual bell)
- `Activity`: Activity since the previous activity event, rate-limited by `activity_threshold`
- `Silence`: Silence after period of activity
- `Custom(id)`: Custom notification with numeric ID

**Alert Types:**
- `Desktop`: Desktop/system notification
- `Sound(volume)`: Sound alert with volume 0-100
- `Visual`: Visual alert (flash, border, etc.)

### Use Cases

1. **Long-Running Commands**: Notify when silence detected after activity
2. **Build Systems**: Custom notifications for build events
3. **Monitoring**: Activity detection for log monitoring
4. **Terminal Bells**: Configurable bell handling (desktop, sound, visual)
5. **Focus Management**: Alert when terminal needs attention

## Session Recording and Replay

Record terminal sessions with precise timing information compatible with asciinema and custom players.

### Overview

The recording system captures complete terminal sessions including:

- **All I/O Events**: Input, output, resize events, markers
- **Precise Timing**: Millisecond-precision timestamps
- **Session Metadata**: Environment variables, terminal size, title
- **Export Formats**: Asciicast v2, JSON
- **Playback Compatible**: Works with asciinema and custom players

### Recording Sessions

```python
from par_term_emu_core_rust import Terminal
import time

term = Terminal(80, 24)

# Start recording
term.start_recording("Build Session")

# Check recording status
if term.is_recording():
    print("Recording active")

# Record terminal activity
term.process_str("echo 'Building project...'\n")
term.record_output(b"Building project...\n")

term.record_input(b"make all\n")
term.record_output(b"[Building...]\n")

# Add markers for important events
term.record_marker("Build started")
time.sleep(2)
term.record_marker("Build completed")

# Record resize events
term.record_resize(100, 30)

# Get session info while recording
session = term.get_recording_session()
if session:
    print(f"Events recorded: {len(session.events)}")
    print(f"Duration: {session.duration}ms")
    print(f"Initial size: {session.initial_size}")

# Stop recording
final_session = term.stop_recording()
```

### Exporting Sessions

```python
# Export to asciicast v2 format (asciinema compatible)
asciicast = term.export_asciicast(final_session)
with open("session.cast", "w") as f:
    f.write(asciicast)

# Playback with asciinema
# $ asciinema play session.cast

# Export to JSON format
json_data = term.export_json(final_session)
with open("session.json", "w") as f:
    f.write(json_data)
```

### PTY Session Recording

```python
from par_term_emu_core_rust import PtyTerminal
import time

with PtyTerminal(80, 24) as pty:
    # Start recording before spawning shell
    pty.start_recording("Shell Session")

    # Spawn shell
    pty.spawn_shell()

    # Execute commands
    pty.write_str("ls -la\n")
    time.sleep(0.5)

    pty.record_marker("After ls")

    pty.write_str("cd /tmp\n")
    time.sleep(0.5)

    pty.write_str("pwd\n")
    time.sleep(0.5)

    # Stop and export
    session = pty.stop_recording()
    if session:
        asciicast = pty.export_asciicast(session)
        with open("shell.cast", "w") as f:
            f.write(asciicast)
```

### Asciicast v2 Format

The exported asciicast format is compatible with asciinema:

```json
{"version": 2, "width": 80, "height": 24, "timestamp": 1234567890, "title": "Session", "env": {...}}
[0.1, "o", "$ "]
[0.5, "i", "echo hello\n"]
[0.6, "o", "echo hello\r\n"]
[0.7, "o", "hello\r\n"]
[1.2, "r", "100x30"]
[1.5, "m", "Marker text"]
```

**Event Types:**
- `o`: Output event
- `i`: Input event
- `r`: Resize event (format: "WIDTHxHEIGHT")
- `m`: Marker event

### Session Metadata

```python
session = term.get_recording_session()

# Access session properties
print(f"Start time: {session.created_at}")  # UNIX timestamp (ms)
print(f"Duration: {session.duration}ms")
print(f"Initial size: {session.initial_size}")  # (cols, rows) tuple
print(f"Title: {session.title}")
print(f"Events: {len(session.events)}")

# Session info
print(f"Environment: {session.env}")  # Dictionary of env vars
```

### Recording Events

```python
# Record different event types
term.record_input(b"command\n")  # User input
term.record_output(b"output\n")  # Terminal output
term.record_resize(100, 30)  # Terminal resize
term.record_marker("Important moment")  # Named marker

# Events are timestamped automatically
# Timestamps are relative to recording start time
```

### Use Cases

1. **Documentation**: Record terminal sessions for tutorials
2. **Debugging**: Capture and replay terminal issues
3. **Testing**: Record expected behavior for regression tests
4. **Demos**: Create demonstration recordings
5. **Training**: Record sessions for educational purposes
6. **CI/CD**: Record build outputs with timing
7. **Analysis**: Analyze terminal session patterns

### Performance Considerations

- Memory usage scales with event count and payload size
- Export serializes the recorded events into a new string
- Stop or export recordings periodically when capturing long sessions

## Instant Replay

While Session Recording captures an input/output stream for later playback (like `asciinema`), **Instant Replay** captures the full cell-level state of the terminal at frequent intervals. This allows you to "rewind" the terminal to see exactly what was on screen at a specific point in time, including all attributes, modes, and alternate screens.

### Overview

- **Snapshot-based**: Captures full grid state (cells, colors, attributes, modes)
- **Delta compression**: Stores input stream deltas between snapshots for precise reconstruction
- **Rolling buffer**: Automatically manages memory usage with size-based eviction (default 4 MiB)
- **Timeline navigation**: Seek to specific timestamps or step forward/backward

### Usage

```python
from par_term_emu_core_rust import Terminal

term = Terminal(80, 24)

# 1. Capture a snapshot (typically done periodically or on interesting events)
snapshot = term.capture_replay_snapshot()
print(f"Captured state at {snapshot['timestamp']}")
```

Timeline navigation is a Rust API (`SnapshotManager` and `ReplaySession`); see [INSTANT_REPLAY.md](INSTANT_REPLAY.md) for the full reference:

```rust
use par_term_emu_core_rust::terminal::replay::ReplaySession;
use par_term_emu_core_rust::terminal::snapshot_manager::SnapshotManager;

let mut manager = SnapshotManager::with_defaults();
manager.take_snapshot(&term);
// after each term.process(bytes):
manager.record_input(bytes);

if let Some(mut replay) = ReplaySession::new(&manager) {
    replay.seek_to_timestamp(target_unix_ms);
    let restored = replay.current_frame(); // &Terminal at that point in time
}
```

Instant Replay is primarily designed for integration into the Rust-based streaming server or native applications, allowing users to scroll back in time through the visual history of their session.

## Macro Recording and Playback

High-level macro system for recording keyboard input, delays, and screenshot triggers with YAML serialization and timed playback.

### Overview

While Session Recording captures raw I/O events, the macro system provides a higher-level abstraction focused on user input sequences with friendly key notation, making it ideal for demos, tutorials, and automated testing.

**Key Differences from Session Recording:**

| Feature | Session Recording | Macro Recording |
|---------|------------------|-----------------|
| **Focus** | Raw I/O events | User input sequences |
| **Format** | Asciicast JSON | YAML with friendly keys |
| **Key Notation** | Raw bytes | Human-readable (`ctrl+c`, `enter`) |
| **Use Case** | Complete session replay | Demos, tutorials, testing |
| **Timing** | Automatic timestamps | Explicit delays |
| **Output** | Asciinema compatible | Streaming server compatible |

### Basic Usage

```python
from par_term_emu_core_rust import Macro

# Manual macro creation
macro = Macro("Demo Session")
macro.add_key("e")
macro.add_key("c")
macro.add_key("h")
macro.add_key("o")
macro.add_key("space")
macro.add_key("'")
macro.add_key("H")
macro.add_key("e")
macro.add_key("l")
macro.add_key("l")
macro.add_key("o")
macro.add_key("'")
macro.add_key("enter")
macro.add_delay(1000)  # 1 second pause
macro.add_screenshot("after_hello")  # Screenshot with label

# Save to YAML
macro.save_yaml("demo.yaml")

# Load and inspect
loaded = Macro.load_yaml("demo.yaml")
print(f"Macro: {loaded.name}")
print(f"Duration: {loaded.duration}ms")
print(f"Event count: {len(loaded.events)}")
```

### Key Features

**Friendly Key Notation:**
- Single keys: `a`, `space`, `enter`, `tab`, `escape`
- Modified keys: `ctrl+c`, `shift+tab`, `alt+f4`
- Function keys: `f1` through `f12`
- Arrow keys: `up`, `down`, `left`, `right`
- Special keys: `home`, `end`, `pageup`, `pagedown`, `delete`
- Playback encodes keys with the shared key encoder against the terminal's live modes, so `up` becomes `ESC O A` once the app enables application cursor keys

**YAML Format:**
```yaml
name: Demo Macro
description: Example demonstration
created: 1700000000000
terminal_size: [80, 24]
events:
  - type: key
    key: echo
    timestamp: 0
  - type: key
    key: space
    timestamp: 100
  - type: key
    key: enter
    timestamp: 200
  - type: delay
    duration: 1000
    timestamp: 1200
  - type: screenshot
    label: demo_complete
    timestamp: 1200
duration: 1200
```

### Integration with Streaming

Macros integrate seamlessly with the streaming server for automated demos:

```bash
# Play macro to connected web clients
par-term-streamer --macro-file demo.yaml --macro-speed 1.5 --macro-loop
```

### Use Cases

1. **Interactive Demos**: Pre-record complex command sequences
2. **Tutorials**: Create step-by-step learning sessions
3. **Testing**: Automated regression tests with screenshot checkpoints
4. **Presentations**: Professional live coding without typos
5. **Documentation**: Generate terminal session recordings

> **Note:** For complete macro documentation including playback control, speed adjustment, and advanced features, see [MACROS.md](MACROS.md)

## Terminal Streaming

Real-time terminal streaming over WebSocket with browser-based frontend for remote terminal access and multi-viewer support.

### Overview

The streaming system enables terminal sessions to be viewed and controlled through web browsers using WebSocket connections. It consists of a Rust/Python streaming server and a Next.js/React web frontend with xterm.js rendering.

**Architecture:**
- **Backend**: Streaming server captures terminal output and forwards via WebSocket
- **Frontend**: Next.js application with xterm.js for browser rendering
- **Protocol**: Binary Protocol Buffers with optional zlib compression
- **Security**: Optional TLS/SSL encryption and API key authentication

### Quick Start

**Python Server:**
```python
from par_term_emu_core_rust import PtyTerminal, StreamingServer

# Create PTY terminal
pty_term = PtyTerminal(80, 24)
pty_term.spawn_shell()

# Create and start streaming server
server = StreamingServer(pty_term, "127.0.0.1:8099")
server.start()

# Server now streams terminal to ws://127.0.0.1:8099
# Connect with web browser or custom client
```

**Rust Standalone Server:**
```bash
# Build the standalone server without Python extension-module linkage
cargo build --release --no-default-features --bin par-term-streamer --features streaming-bin

# Run server
par-term-streamer --host 127.0.0.1 --port 8099 --theme dracula

# Or run with macro playback
par-term-streamer --macro-file demo.yaml --macro-loop --macro-speed 1.5
```

**Web Frontend:**
```bash
cd web-terminal-frontend
npm install
npm run dev  # Development server on http://localhost:3000
```

### Key Features

**Server Features:**
- Multiple concurrent viewers (configurable limit)
- Read-only and read-write client modes
- Color theme synchronization
- Automatic resize handling
- Macro playback mode
- HTTP static file serving
- Optional API key authentication

**Frontend Features:**
- Modern Next.js/React/TypeScript stack
- xterm.js with WebGL rendering
- Automatic reconnection
- Theme synchronization
- Responsive design
- Full Unicode and emoji support

### Protocol

**Wire Format:**
The protocol uses binary Protocol Buffers over WebSocket.

Every message is prefixed with a 1-byte flag. For payloads larger than 256 bytes, the encoder tries zlib compression and uses it only when it reduces the payload size:

```text
[1 byte: flag][N bytes: protobuf payload]
```

Where `flag` is `0x01` for zlib-compressed payloads or `0x00` for uncompressed payloads sent inline for minimal latency.

**Message Types:**

**Server → Client:**
- `Connected`: Initial connection with terminal size, session ID, theme, badge, faint_text_alpha, cwd, modify_other_keys, client_id, readonly, initial_screen
- `Output`: Terminal output data (text/ANSI sequences)
- `Resize`: Terminal dimension change
- `CursorPosition`: Cursor position update
- `Refresh`: Full-screen refresh response
- `Title`: Terminal title update
- `Bell`: Bell/alert event
- `CwdChanged`: Working directory change (OSC 7)
- `TriggerMatched`: Trigger pattern matched
- `ActionNotify`: Trigger action notification
- `ActionMarkLine`: Trigger bookmark action
- `ModeChanged`: Terminal mode changed (cursor visibility, mouse tracking, bracketed paste, etc.)
- `GraphicsAdded`: Graphics/image added (Sixel, iTerm2, Kitty)
- `HyperlinkAdded`: Hyperlink added (OSC 8)
- `UserVarChanged`: User variable set or changed (OSC 1337 SetUserVar or a trigger's `set_variable` action)
- `ProgressBarChanged`: Named progress bar changed (OSC 934)
- `BadgeChanged`: Badge text changed (OSC 1337 SetBadgeFormat, or a change to a variable the badge shows, including the size)
- `SelectionChanged`: Selection changed
- `ClipboardSync`: Clipboard sync event (OSC 52), sent to the session when a viewer sets the clipboard (operation `set`) and to the asking viewer as the reply to a get (`get_response`); a program's OSC 52 is not reported by it but stays in the output
- `ShellIntegrationEvent`: Shell integration event (FinalTerm sequences)
- `SystemStats`: System resource statistics (CPU, memory, disk, network)
- `ZoneOpened`: Semantic zone opened (prompt, command, output)
- `ZoneClosed`: Semantic zone closed
- `ZoneScrolledOut`: A zone left the scrollback, or a program deleted all of its lines
- `ScreenCleared`: Screen cleared (ED 2J), scrollback cleared with the screen kept (ED 3J), or both (`ESC c`). `include_scrollback` is true for the last two. ED 3J on the alternate screen clears nothing and raises no event. `lines_dropped` is the number of saved lines that were stored and are gone, and `screen_top_row` is the absolute row of the screen's first row before the clear, by which zones and other absolute rows are renumbered. The two differ once the history has dropped lines at its capacity. Both are 0 when the history was kept, and after `ESC c` they are the values of the primary screen before the reset. `alternate` is true when ED 2J erased the alternate screen, and false for the main screen, for ED 3J and for `ESC c`
- `AgentRoster`: Agent roster updated (par-mux agent integrations)
- `AgentStateChanged`: Agent state changed (par-mux agent integrations)
- `PointerShapeChanged`: Pointer shape requested by OSC 22
- `EnvironmentChanged`: Environment variable changed
- `RemoteHostTransition`: Remote host transition detected
- `SubShellDetected`: Sub-shell detected
- `SemanticSnapshot`: Semantic snapshot of terminal state
- `FileTransferStarted`: File transfer started
- `FileTransferProgress`: File transfer progress
- `FileTransferCompleted`: File transfer completed
- `FileTransferFailed`: File transfer failed
- `UploadRequested`: Upload requested by terminal application
- `Error`: Error notification
- `Shutdown`: Server shutdown notification
- `Pong`: Keepalive response

**Client → Server:**
- `Input`: User keyboard input
- `Resize`: Request terminal resize
- `Ping`: Keepalive request
- `RequestRefresh`: Request full screen refresh
- `Subscribe`: Subscribe to specific event types
- `Mouse`: Mouse input (press, release, move, scroll)
- `FocusChange`: Focus change notification
- `Paste`: Paste input
- `SelectionRequest`: Selection request
- `ClipboardRequest`: Clipboard request (set/get)
- `SnapshotRequest`: Request semantic snapshot

> **Note:** The protocol definition is in `proto/terminal.proto`. See [STREAMING.md](STREAMING.md) for complete protocol specification and examples.

### Configuration

```python
from par_term_emu_core_rust import StreamingConfig, StreamingServer

config = StreamingConfig(
    max_clients=100,  # Maximum concurrent clients
    send_initial_screen=True,  # Send screen snapshot on connect
    keepalive_interval=30,  # Ping interval in seconds
    default_read_only=False,  # New clients read-only by default
)

server = StreamingServer(pty_term, "0.0.0.0:8099", config)
```

### TLS/SSL Configuration

Enable secure connections with TLS/SSL encryption:

```python
from par_term_emu_core_rust import StreamingConfig, StreamingServer, PtyTerminal

# Create PTY terminal
pty_term = PtyTerminal(80, 24)
pty_term.spawn_shell()

# Create config with TLS
config = StreamingConfig()

# Option 1: Separate certificate and key files
config.set_tls_from_files(cert_path="/path/to/cert.pem", key_path="/path/to/key.pem")

# Option 2: Combined PEM file (cert + key)
config.set_tls_from_pem("/path/to/combined.pem")

# Check TLS status
if config.tls_enabled:
    print("TLS is enabled")

# Create server with TLS (uses wss:// instead of ws://)
server = StreamingServer(pty_term, "0.0.0.0:8099", config)
server.start()
# Server now accessible via wss://0.0.0.0:8099

# Disable TLS if needed
config.disable_tls()
```

**Rust Server with TLS:**
```bash
# Using separate cert and key
par-term-streamer --host 0.0.0.0 --port 8099 \
    --tls-cert /path/to/cert.pem \
    --tls-key /path/to/key.pem

# Using combined PEM file
par-term-streamer --host 0.0.0.0 --port 8099 \
    --tls-pem /path/to/combined.pem

# Generate self-signed certificate for testing
openssl req -x509 -newkey rsa:4096 -keyout key.pem -out cert.pem -days 365 -nodes
```

### Use Cases

1. **Remote Access**: Access terminals from web browsers anywhere
2. **Training/Education**: Multiple students viewing instructor's terminal
3. **Demos/Presentations**: Stream terminal to audience
4. **Collaboration**: Multiple developers watching build/deployment
5. **Monitoring**: Central dashboard for multiple terminal sessions
6. **Testing**: Automated testing with visual verification

### Security Considerations

> **Security:** Streaming exposes shell access over the network

**Best Practices:**
- **Always use TLS/SSL** for production deployments over public networks
- Bind to `127.0.0.1` for local-only access
- Use API key authentication for remote access
- Consider VPN or SSH tunneling as additional security layer
- Implement read-only mode for viewers when appropriate
- Configure maximum client limits to prevent resource exhaustion
- Monitor connection logs for suspicious activity
- Use firewall rules to restrict access

**Example with TLS:**
```bash
# Production deployment with TLS
par-term-streamer \
    --host 0.0.0.0 --port 8099 \
    --tls-cert /path/to/cert.pem \
    --tls-key /path/to/key.pem

# Connect from browser using wss://
```

**Note:** API key authentication is available through the StreamingConfig API and via the `--api-key <secret>` CLI flag in the standalone server (also settable via the `PAR_TERM_API_KEY` environment variable, with `--allow-api-key-in-query` to additionally permit `?api_key=...` in the URL).

**Certificate Requirements:**
- Use trusted CA certificates for production
- Self-signed certificates work for testing/internal use
- Browsers will warn about self-signed certificates
- Certificate must match the hostname/domain

### Technology Stack

**Backend:**
- Rust: tokio, axum, tokio-tungstenite for async WebSocket server
- Protocol Buffers: prost for binary encoding
- TLS: rustls for secure connections
- Python: PyO3 bindings for easy integration

**Frontend:**
- Next.js with React (versions per `web-terminal-frontend/package.json`)
- TypeScript
- xterm.js with WebGL renderer (@xterm/xterm)
- Tailwind CSS
- Protocol Buffers: @bufbuild/protobuf
- Compression: pako (zlib)

**Protocol:**
- Definition: `proto/terminal.proto` (Protocol Buffers schema)
- Wire format: One-byte compression flag followed by binary protobuf payload
- Compression: Zlib is attempted for payloads >256 bytes and used only when smaller
- Generation: `prost-build` (Rust), `@bufbuild/buf` (TypeScript)

> **Note:** For complete streaming documentation including protocol specification, frontend setup, performance tuning, and troubleshooting, see [STREAMING.md](STREAMING.md)

## Complete Example

Comprehensive example combining multiple advanced features:

```python
from par_term_emu_core_rust import Terminal

# Create terminal with scrollback
term = Terminal(80, 30, scrollback=1000)

# Enable all advanced features
term.process_str("\x1b[?1049h")  # Alternate screen buffer
term.process_str("\x1b[?1000h")  # Normal mouse tracking
term.process_str("\x1b[?1006h")  # SGR mouse encoding
term.process_str("\x1b[?2004h")  # Bracketed paste mode
term.process_str("\x1b[?1004h")  # Focus tracking
term.process_str("\x1b[?2026h")  # Synchronized updates
term.process_str("\x1b]7;file:///home/user\x07")  # Set current directory
term.set_allow_clipboard_read(True)  # Enable clipboard operations

# Set keyboard protocol for advanced key handling
term.set_keyboard_flags(1 | 2, mode=1)  # Disambiguate + report events

# Draw a colorful TUI with various features
term.process_str("\x1b[2J\x1b[H")  # Clear screen and home cursor

# Title bar with hyperlink
term.process_str("\x1b[48;2;50;50;50m")  # Dark gray background
term.process_str("\x1b[1m\x1b[38;2;100;200;255m")  # Bold bright blue
term.process_str(" Terminal Features Demo ")
term.process_str("\x1b]8;;https://github.com/paulrobello/par-term-emu-core-rust\x07")
term.process_str("(Documentation)")
term.process_str("\x1b]8;;\x07")  # End hyperlink
term.process_str("\x1b[0m\n\n")

# Menu with different underline styles
term.process_str("\x1b[38;2;100;200;255m╔══════════════════════╗\x1b[0m\n")
term.process_str(
    "\x1b[38;2;100;200;255m║\x1b[0m   \x1b[1mMenu Options\x1b[0m 📋   \x1b[38;2;100;200;255m║\x1b[0m\n"
)
term.process_str("\x1b[38;2;100;200;255m╠══════════════════════╣\x1b[0m\n")
term.process_str(
    "\x1b[38;2;100;200;255m║\x1b[0m \x1b[4:1m1. Basic Feature\x1b[0m  \x1b[38;2;100;200;255m║\x1b[0m\n"
)
term.process_str(
    "\x1b[38;2;100;200;255m║\x1b[0m \x1b[4:2m2. Advanced Mode\x1b[0m \x1b[38;2;100;200;255m║\x1b[0m\n"
)
term.process_str(
    "\x1b[38;2;100;200;255m║\x1b[0m \x1b[4:3m3. Beta Feature\x1b[0m  \x1b[38;2;100;200;255m║\x1b[0m\n"
)
term.process_str(
    "\x1b[38;2;100;200;255m║\x1b[0m \x1b[38;2;255;100;100m4. Exit ❌\x1b[0m       \x1b[38;2;100;200;255m║\x1b[0m\n"
)
term.process_str("\x1b[38;2;100;200;255m╚══════════════════════╝\x1b[0m\n")

# Flush synchronized updates for flicker-free rendering
term.flush_synchronized_updates()

# Simulate mouse click at menu position
mouse_event = term.simulate_mouse_event(
    button=0,  # Left button
    col=5,  # Column position
    row=5,  # Row position
    pressed=True,  # Button press
)

# Get clipboard content
if term.clipboard():
    print(f"Clipboard: {term.clipboard()}")

# Check focus state
if term.focus_tracking():
    focus_in = term.get_focus_in_event()
    focus_out = term.get_focus_out_event()
    print(f"Focus events configured: IN={focus_in}, OUT={focus_out}")

# Get shell integration state
si_state = term.shell_integration_state()
if si_state.in_prompt:
    print(f"Currently in prompt")
if si_state.cwd:
    print(f"Current directory: {si_state.cwd}")

# Check keyboard protocol
flags = term.keyboard_flags()
print(f"Keyboard protocol flags: {flags}")

# Check mouse mode
mouse_mode = term.mouse_mode()
print(f"Mouse tracking mode: {mouse_mode}")

# Get terminal dimensions
cols, rows = term.size()
print(f"Terminal size: {cols}x{rows}")

# Get cursor position
cursor_col, cursor_row = term.cursor_position()
print(f"Cursor at: ({cursor_col}, {cursor_row})")

# Check if alt screen is active
if term.is_alt_screen_active():
    print("Using alternate screen buffer")

# Clean up and return to primary screen
term.process_str("\x1b[?2026l")  # Disable synchronized updates
term.process_str("\x1b[?1004l")  # Disable focus tracking
term.process_str("\x1b[?2004l")  # Disable bracketed paste
term.process_str("\x1b[?1006l")  # Disable SGR mouse
term.process_str("\x1b[?1000l")  # Disable mouse tracking
term.process_str("\x1b[?1049l")  # Return to primary screen

print("\nFeature demonstration complete!")
```

### Output

The example demonstrates:

1. **Alternate Screen Buffer**: Full-screen TUI without affecting main terminal
2. **True Color**: RGB colors for visual appeal
3. **Mouse Tracking**: SGR encoding for reliable mouse events
4. **Bracketed Paste**: Safe multi-line text handling
5. **Focus Tracking**: Application awareness of focus changes
6. **Synchronized Updates**: Flicker-free rendering
7. **Shell Integration**: Current directory tracking
8. **OSC 8 Hyperlinks**: Clickable documentation link
9. **Kitty Keyboard**: Advanced keyboard protocol
10. **Underline Styles**: Different underline types for menu items
11. **Unicode Support**: Emoji and box-drawing characters

> **Note:** See [examples/](../examples/) directory for more focused demonstrations of individual features including Kitty graphics animations

## Related Documentation

- [README.md](../README.md) - Main documentation and API reference
- [QUICKSTART.md](../QUICKSTART.md) - Getting started guide
- [ARCHITECTURE.md](ARCHITECTURE.md) - Internal architecture
- [SECURITY.md](SECURITY.md) - Security guidelines for PTY usage
- [VT_TECHNICAL_REFERENCE.md](VT_TECHNICAL_REFERENCE.md) - Complete VT compatibility matrix and implementation details
- [MACROS.md](MACROS.md) - Macro recording and playback system
- [STREAMING.md](STREAMING.md) - WebSocket streaming server and web frontend
- [examples/](../examples/) - Example scripts and demonstrations

## References

- [XTerm Control Sequences](https://invisible-island.net/xterm/ctlseqs/ctlseqs.html)
- [ANSI Escape Codes](https://en.wikipedia.org/wiki/ANSI_escape_code)
- [iTerm2 Proprietary Escape Codes](https://iterm2.com/documentation-escape-codes.html)
- [Kitty Graphics Protocol](https://sw.kovidgoyal.net/kitty/graphics-protocol/)
- [VS Code Terminal Shell Integration](https://code.visualstudio.com/docs/terminal/shell-integration)
