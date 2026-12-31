# VT Technical Reference

**Comprehensive technical reference with implementation details, compatibility matrices, and behavior specifications.**

This document provides detailed VT terminal sequence support information including:
- Implementation details (which Rust modules handle each sequence)
- Compatibility matrices for VT100/VT220/VT320/VT420/VT520
- Detailed parameter handling and edge cases
- Known limitations and testing information

For a quick sequence lookup, see [VT_SEQUENCES.md](VT_SEQUENCES.md).

## Table of Contents

- [Overview](#overview)
- [CSI Sequences](#csi-sequences)
- [ESC Sequences](#esc-sequences)
- [OSC Sequences](#osc-sequences)
- [DCS Sequences](#dcs-sequences)
- [APC Sequences](#apc-sequences)
- [Character Handling](#character-handling)
  - [Wide Character Support](#wide-character-support)
  - [Grapheme Cluster Support](#grapheme-cluster-support)
- [Compatibility Matrix](#compatibility-matrix)
- [Known Limitations](#known-limitations)
- [Testing and Validation](#testing-and-validation)
- [References](#references)
- [See Also](#see-also)

---

## Overview

### Compatibility Level

par-term-emu-core-rust implements extensive VT terminal compatibility:

- ✅ **VT100** - Full support
- ✅ **VT220** - Full support including editing sequences
- ✅ **VT320** - Full support
- ✅ **VT420** - Rectangle operations supported
- ✅ **VT520** - Conformance level control, bell volume control
- ✅ **xterm** - Modern extensions (256-color, true color, mouse, etc.)
- ✅ **Modern protocols** - Kitty keyboard, Kitty graphics, iTerm2 images, synchronized updates, OSC 133

### Implementation Location

The terminal implementation uses a modular structure:

**Primary directory:** `crates/par-term-emu-core/src/terminal/`

**Sequence handlers** (in `crates/par-term-emu-core/src/terminal/sequences/`):
- `crates/par-term-emu-core/src/terminal/sequences/csi/mod.rs` - CSI sequence handler (`csi_dispatch_impl()`) with submodules for color_stack, cursor, edit, erase, keyboard, mode, report, scroll, style, window
- `esc.rs` - ESC sequence handler (`esc_dispatch_impl()`)
- `crates/par-term-emu-core/src/terminal/sequences/osc/mod.rs` - OSC sequence handler (`osc_dispatch_impl()`) with submodules for clipboard, color, image, iterm, notify, pointer, shell, title
- `crates/par-term-emu-core/src/terminal/sequences/dcs/mod.rs` - DCS sequence handler (`dcs_hook()`, `dcs_put()`, `dcs_unhook()`) with submodules for query, sixel and cell borders

**Core components:**
- `crates/par-term-emu-core/src/terminal/mod.rs` - Terminal core, VTE callbacks, Kitty APC pre-filter (`filter_apc_and_advance()`)
- `crates/par-term-emu-core/src/terminal/write.rs` - Character writing and text handling
- `crates/par-term-emu-core/src/grid/mod.rs` - Screen buffer and cell grid
- `crates/par-term-emu-core/src/conformance_level.rs` - VT conformance level management

**Graphics support** (in `crates/par-term-emu-core/src/graphics/`):
- `mod.rs` - Unified graphics store and protocol-agnostic representation
- `kitty/` - Kitty graphics protocol parser (APC G), split into `mod.rs` (types and `KittyParser`), `parse.rs` (payload parsing), `dispatch.rs` (command dispatch), `decode.rs` (image decoding)
- `iterm.rs` - iTerm2 inline images parser (OSC 1337)
- `animation.rs` - Animation frame and state management
- `placeholder.rs` - Unicode placeholder support for Kitty virtual placements
- `crates/par-term-emu-core/src/sixel.rs` - Sixel graphics parser (DCS q)

**Unicode and grapheme support:**
- `crates/par-term-emu-core/src/grapheme.rs` - Grapheme cluster detection, emoji sequences, variation selectors, ZWJ handling

---

## CSI Sequences

CSI (Control Sequence Introducer) sequences follow the pattern: `ESC [ params intermediates final`

### Cursor Movement

| Sequence | Name | VT Level | Notes |
|----------|------|----------|-------|
| `CSI n A` | CUU (Cursor Up) | VT100 | Param 0→1, stops at top |
| `CSI n B` | CUD (Cursor Down) | VT100 | Param 0→1, stops at bottom |
| `CSI n C` | CUF (Cursor Forward) | VT100 | Param 0→1, stops at right |
| `CSI n D` | CUB (Cursor Back) | VT100 | Param 0→1, stops at left |
| `CSI n ; m H` | CUP (Cursor Position) | VT100 | Respects origin mode, 1-indexed |
| `CSI n ; m f` | HVP (Horiz/Vert Position) | VT100 | Identical to CUP |
| `CSI n E` | CNL (Cursor Next Line) | VT100 | Param 0→1, move to start of line |
| `CSI n F` | CPL (Cursor Previous Line) | VT100 | Param 0→1, move to start of line |
| `CSI n G` | CHA (Cursor Horiz Absolute) | VT100 | Param 0→1, 1-indexed column |
| `CSI n d` | VPA (Vertical Position Absolute) | VT100 | Param 0→1, 1-indexed row |

**Key Implementation Details:**
- All cursor movement respects terminal boundaries
- Parameter 0 is treated as 1 per VT specification
- Origin mode (DECOM) affects CUP/HVP addressing
- Left/right margins (DECLRMM) constrain horizontal movement

### Erasing and Clearing

| Sequence | Name | VT Level | Notes |
|----------|------|----------|-------|
| `CSI n J` | ED (Erase in Display) | VT100 | 0=below, 1=above, 2=all (removes the screen's images; the scrollback and its images stay), 3=scrollback only (the screen stays) |
| `CSI n K` | EL (Erase in Line) | VT100 | 0=right, 1=left, 2=entire line |
| `CSI n X` | ECH (Erase Characters) | VT220 | Param 0→1, erase n chars from cursor |

**Erase Behavior:**
- Erased cells use current background color
- Attributes are reset to defaults
- Cursor position unchanged (except ED which may clear graphics)

### Scrolling

| Sequence | Name | VT Level | Notes |
|----------|------|----------|-------|
| `CSI n S` | SU (Scroll Up) | VT100 | Param 0→1, scroll region n lines up |
| `CSI n T` | SD (Scroll Down) | VT100 | Param 0→1, scroll region n lines down |
| `CSI t ; b r` | DECSTBM (Set Scroll Region) | VT100 | Set top/bottom margins (1-indexed) |

**Scroll Region Behavior:**
- Default region is entire screen (rows 1 to n)
- Affects IL, DL, IND, RI, LF behavior
- Origin mode makes cursor relative to region

### Color Stack Operations (xterm)

| Sequence | Name | Notes |
|----------|------|-------|
| `CSI # P` | XTPUSHCOLORS | ✅ Implemented (see [Color Palette Stack](#color-palette-stack)) |
| `CSI # Q` | XTPOPCOLORS | ✅ Implemented |
| `CSI # R` | XTREPORTCOLORS | ✅ Implemented |

**Notes:**
- Dispatched in `csi_dispatch_impl()` (`crates/par-term-emu-core/src/terminal/sequences/csi/mod.rs`) via `#`-intermediate arms; the handlers live in `crates/par-term-emu-core/src/terminal/sequences/csi/color_stack.rs`.
- Parameterized slot forms (`CSI Pi # P` / `CSI Pi # Q`) are also implemented: Pi selects the stack slot to store/restore without pushing/popping; Pi 0 or omitted keeps push/pop semantics.

**Note:** `CSI P` without the `#` intermediate is DCH (Delete Characters) — see Line and Character Editing below.

### Line and Character Editing (VT220)

| Sequence | Name | VT Level | Notes |
|----------|------|----------|-------|
| `CSI n L` | IL (Insert Lines) | VT220 | Param 0→1, respects scroll region, cursor moves to line start |
| `CSI n M` | DL (Delete Lines) | VT220 | Param 0→1, respects scroll region, cursor moves to line start |
| `CSI n @` | ICH (Insert Characters) | VT220 | Param 0→1, shifts line right |
| `CSI n P` | DCH (Delete Characters) | VT220 | Param 0→1, shifts line left (see note) |

**Note:** `CSI P` without '#' intermediate is DCH. `CSI # P` (XTPUSHCOLORS) routes to the color stack — see Color Stack Operations above.

**Line Editing Behavior:**
- IL/DL only affect rows within scroll region
- New/revealed lines are blank with default attributes
- Respects left/right margins when DECLRMM is enabled

### Rectangle Operations (VT420)

| Sequence | Name | VT Level | Notes |
|----------|------|----------|-------|
| `CSI Pc;Pt;Pl;Pb;Pr $ x` | DECFRA (Fill Rectangle) | VT420 | Fill area with character Pc |
| `CSI Pts;Pls;Pbs;Prs;Pps;Ptd;Pld $ v` | DECCRA (Copy Rectangle) | VT420 | Copy rectangular region |
| `CSI Pt;Pl;Pb;Pr $ z` | DECERA (Erase Rectangle) | VT420 | Unconditional erase (ignores protection) |
| `CSI Pt;Pl;Pb;Pr $ {` | DECSERA (Selective Erase) | VT420 | Selective erase (respects protection) |
| `CSI Pt;Pl;Pb;Pr;Ps $ r` | DECCARA (Change Attributes) | VT420 | Change attributes in rectangle |
| `CSI Pt;Pl;Pb;Pr;Ps $ t` | DECRARA (Reverse Attributes) | VT420 | Reverse attributes in rectangle |
| `CSI Pi;Pg;Pt;Pl;Pb;Pr * y` | DECRQCRA (Request Checksum) | VT420 | Request rectangle checksum |

**Rectangle Operation Notes:**
- All coordinates are 1-indexed
- DECFRA fills with a single character (default space)
- DECCRA supports page parameter but uses current screen
- DECERA erases rectangular area unconditionally (ignores character protection)
- DECSERA selectively erases, preserving protected/guarded characters (set via DECSCA)
- DECCARA applies SGR attributes: 0 (reset), 1 (bold), 4 (underline), 5 (blink), 7 (reverse), 8 (hidden)
- DECRARA reverses attributes: 0 (all), 1 (bold), 4 (underline), 5 (blink), 7 (reverse), 8 (hidden)
- DECRQCRA returns DCS Pi ! ~ xxxx ST with 16-bit checksum

### Tab Control

| Sequence | Name | VT Level | Notes |
|----------|------|----------|-------|
| `CSI n I` | CHT (Cursor Forward Tab) | VT100 | Param 0→1, advance n tab stops |
| `CSI n Z` | CBT (Cursor Backward Tab) | VT100 | Param 0→1, back n tab stops |
| `CSI n g` | TBC (Tab Clear) | VT100 | 0=current, 3=all tabs |

**Tab Stop Behavior:**
- Default tab stops every 8 columns
- HTS (ESC H) sets tab at current column
- Tabs respect left/right margins
- A resize keeps the stops of existing columns; RIS restores the default stops

### SGR (Select Graphic Rendition)

`CSI n [; n ...] m` - Set character attributes

**Implementation:** `csi_dispatch_impl()` in `crates/par-term-emu-core/src/terminal/sequences/csi/mod.rs`

#### Basic Attributes

| Code | Attribute | VT Level | Notes |
|------|-----------|----------|-------|
| 0 | Reset all | VT100 | Clear all attributes, default colors |
| 1 | Bold | VT100 | Bright/bold text |
| 2 | Dim | VT100 | Faint/dim text |
| 3 | Italic | VT100 | Italic text |
| 5 | Blink | VT100 | Blinking text |
| 7 | Reverse | VT100 | Swap foreground/background |
| 8 | Hidden | VT100 | Invisible text |
| 9 | Strikethrough | VT100 | Crossed-out text |

#### Underline Styles

| Code | Style | VT Level | Notes |
|------|-------|----------|-------|
| 4 | Single underline | VT100 | Standard underline |
| 4:0 | No underline | xterm | Sub-parameter syntax |
| 4:1 | Single underline | xterm | Straight line |
| 4:2 | Double underline | xterm | Two lines |
| 4:3 | Curly underline | xterm | Wavy/curly |
| 4:4 | Dotted underline | xterm | Dotted line |
| 4:5 | Dashed underline | xterm | Dashed line |

#### Reset Attributes

| Code | Reset | VT Level |
|------|-------|----------|
| 22 | Not bold/dim | VT100 |
| 23 | Not italic | VT100 |
| 24 | Not underlined | VT100 |
| 25 | Not blinking | VT100 |
| 27 | Not reversed | VT100 |
| 28 | Not hidden | VT100 |
| 29 | Not strikethrough | VT100 |

#### Standard Colors (3-bit / 4-bit)

| Code | Color | Type |
|------|-------|------|
| 30-37 | Black, Red, Green, Yellow, Blue, Magenta, Cyan, White | Foreground |
| 40-47 | Black, Red, Green, Yellow, Blue, Magenta, Cyan, White | Background |
| 90-97 | Bright Black...Bright White | Foreground (aixterm) |
| 100-107 | Bright Black...Bright White | Background (aixterm) |

#### Extended Colors

**256-Color Mode:**
```text
CSI 38 ; 5 ; n m    - Set foreground to color n (0-255)
CSI 48 ; 5 ; n m    - Set background to color n (0-255)
```

**24-bit True Color:**
```text
CSI 38 ; 2 ; r ; g ; b m    - Set foreground RGB
CSI 48 ; 2 ; r ; g ; b m    - Set background RGB
```

**Underline Color (xterm):**
```text
CSI 58 ; 2 ; r ; g ; b m    - Set underline color to RGB
CSI 58 ; 5 ; n m            - Set underline color to palette index n
CSI 59 m                     - Reset underline color (use foreground)
```

**Default Colors:**
```text
CSI 39 m    - Default foreground
CSI 49 m    - Default background
```

**Implementation:** Extended color parsing in `parse_extended_color()` (`crates/par-term-emu-core/src/terminal/sequences/csi/style.rs`)

**Color Parsing Notes:**
- Supports both colon (`:`) and semicolon (`;`) separators for sub-parameters
- 256-color palette: 0-15 (standard), 16-231 (6×6×6 cube with xterm's levels 0, 95, 135, 175, 215, 255), 232-255 (grayscale)
- True color uses 8-bit RGB values (0-255)
- Underline color (SGR 58) is independent from foreground/background colors
- When underline color is not set, foreground color is used for underline rendering

### Mode Setting

#### Standard Modes (SM/RM)

`CSI n h` - Set Mode
`CSI n l` - Reset Mode

| Mode | Name | Default |
|------|------|---------|
| 4 | IRM (Insert/Replace Mode) | Replace |
| 20 | LNM (Line Feed/New Line Mode) | LF only |

#### DEC Private Modes (DECSET/DECRST)

`CSI ? n h` - Set Private Mode
`CSI ? n l` - Reset Private Mode

**Implementation:** `csi_dispatch_impl()` in `crates/par-term-emu-core/src/terminal/sequences/csi/mod.rs`

##### Cursor and Display Modes

| Mode | Name | Default | Description |
|------|------|---------|-------------|
| 1 | DECCKM | Normal | Application cursor keys |
| 6 | DECOM | Absolute | Origin mode (scroll region relative) |
| 7 | DECAWM | Enabled | Auto wrap mode |
| 25 | DECTCEM | Visible | Text cursor enable |
| 69 | DECLRMM | Disabled | Left/right margin mode |

##### Screen Buffer Modes

| Mode | Name | Default | Description |
|------|------|---------|-------------|
| 47 | Alt Screen | Primary | ✅ Alternate screen switch, contents preserved (no clear, no cursor save) |
| 1047 | Alt Screen | Primary | ✅ Alternate screen switch, cleared on entry and exit |
| 1048 | Save Cursor | - | ✅ Save/restore cursor (DECSC/DECRC equivalent), no screen switch |
| 1049 | Save + Alt | Primary | ✅ Save cursor + alternate screen |

**Alternate Screen Notes:**
- No scrollback buffer in alternate screen
- Commonly used by full-screen applications (vim, less, etc.)
- Mode 1049 combines cursor save with screen switch
- Modes 47, 1047 and 1049 keep one cursor for both screens on entry: switching leaves it where it is (1049 restores its saved cursor on exit)
- Alt screens do not nest: setting 47/1047/1049 while already on the
  alternate screen is a no-op, and any of the three resets returns to primary

##### Mouse Tracking Modes

| Mode | Name | Default | Description |
|------|------|---------|-------------|
| 9 | X10 Mouse | Off | Press-only tracking (no release/motion/modifiers; legacy `CSI M` encoding unless 1006 is also set) |
| 1000 | VT200 Mouse | Off | Normal tracking (press + release) |
| 1002 | Button Event | Off | Press + release + drag |
| 1003 | Any Event | Off | All mouse motion |
| 1004 | Focus | Off | Focus in/out events |

##### Mouse Encoding Modes

| Mode | Name | Default | Description |
|------|------|---------|-------------|
| 1005 | UTF-8 Mouse | Off | UTF-8 extended coordinates |
| 1006 | SGR Mouse | Off | SGR encoding (recommended) |
| 1015 | URXVT Mouse | Off | URXVT extended coordinates |

**Mouse Encoding Notes:**
- Default encoding limited to 223 columns/rows
- SGR (`CSI < ... M/m`) is recommended for modern applications
- SGR supports button release distinction

##### Modern Extensions

| Mode | Name | Default | Description |
|------|------|---------|-------------|
| 2004 | Bracketed Paste | Off | Wrap pasted text in escape sequences |
| 2026 | Synchronized Update | Off | Batch updates for flicker-free rendering |
| 2032 | Drop-Target Reporting | Off | A tracking host reports each file dropped onto the program's pane as `CSI ? 2032 ; col ; row n` (1-based pane-grid cell) ahead of its normal drop handling |
| 80 | Sixel Display (DECSDM) | Off | Sixel paints at the home position without scrolling; off = scrolling placement at the cursor |

### Attribute Change Extent (VT420)

`CSI Ps * x` - DECSACE (Select Attribute Change Extent)

**Status:** Implemented. `handle_decsace()` (`crates/par-term-emu-core/src/terminal/sequences/csi/window.rs`) sets the extent that DECCARA/DECRARA apply with; the sequence never emits a reply.

**Parameters:**
- `Ps = 0` or `1`: Stream mode — attribute changes cover everything in reading order from the start corner to the end corner (tail of the first row, full intermediate rows, head of the last row)
- `Ps = 2`: Rectangle mode — exact rectangular boundaries

**Default:** Rectangle. The terminal starts in rectangle extent (preserving the pre-DECSACE behavior of this library; VT420 powers on in stream mode) and DECSTR/RIS restore it.

### Character Protection (VT420)

`CSI Ps " q` - DECSCA (Select Character Protection Attribute)

**Parameters:**
- `Ps = 0` or `2`: Characters are NOT protected (default) - DECSED, DECSEL and DECSERA can erase
- `Ps = 1`: Characters ARE protected - DECSED, DECSEL and DECSERA cannot erase

**Notes:**
- When protection is enabled (Ps=1), subsequently printed characters are marked as "guarded"
- DECSED (`CSI ? Ps J`) and DECSEL (`CSI ? Ps K`) skip protected cells over the same ranges as ED and EL, which themselves erase protected cells; `CSI ? 3 J` clears the saved lines like ED 3, and keeps the screen as it does
- DECSERA (Selective Erase Rectangular Area) respects the guarded flag and skips protected cells
- DECERA (Erase Rectangular Area) does NOT respect protection and erases all cells
- The guarded flag is stored per-cell as the `GUARDED` bit in `CellFlags` (`crates/par-term-emu-core/src/cell.rs`, accessed via `CellFlags::guarded()`)
- Commonly used for protecting status lines or menu headers from accidental erasure

**Implementation:**
- DECSCA handler in `crates/par-term-emu-core/src/terminal/sequences/csi/erase.rs` (CSI ? Ps " q)
- SPA/EPA handlers in `crates/par-term-emu-core/src/terminal/sequences/esc.rs` (ESC V/W)
- Character printing applies guarded flag in `crates/par-term-emu-core/src/terminal/write.rs`
- Selective erase (DECSERA) is implemented inline in `handle_decsera()` (`crates/par-term-emu-core/src/terminal/sequences/csi/erase.rs`) — it resets only unguarded cells with current-background erase (BCE)
- Unconditional erase uses `Grid::erase_rectangle_unconditional()` in `crates/par-term-emu-core/src/grid/rect.rs`

**Sequence Examples:**
```text
CSI ? 1 " q        Enable protection (or ESC V for SPA)
Hello World        (these chars are protected)
CSI ? 0 " q        Disable protection (or ESC W for EPA)
Normal text        (these chars are NOT protected)
CSI 1 ; 1 ; 5 ; 20 $ {    DECSERA - only erases unprotected text
```

**Alternative Sequences:**
- `ESC V` (SPA - Start of Protected Area) - Enable character protection
- `ESC W` (EPA - End of Protected Area) - Disable character protection

See also: [ESC Sequences](#esc-sequences) for ESC V/W details

### Cursor Style

| Sequence | Style | VT Level |
|----------|-------|----------|
| `CSI 0 SP q` | Blinking block | xterm |
| `CSI 1 SP q` | Blinking block | xterm |
| `CSI 2 SP q` | Steady block | xterm |
| `CSI 3 SP q` | Blinking underline | xterm |
| `CSI 4 SP q` | Steady underline | xterm |
| `CSI 5 SP q` | Blinking bar | xterm |
| `CSI 6 SP q` | Steady bar | xterm |

**Note:** Cursor rendering is handled by the host application.

### Device Queries

#### Primary Device Attributes (DA)

`CSI c` or `CSI 0 c` - Request terminal identity

**Response:** Varies based on conformance level (see DECSCL)

**Default Response (VT520):** `CSI ? 65 ; 1 ; 4 ; 6 ; 9 ; 15 ; 22 ; 52 c`

**Terminal IDs:**
- `1` - VT100
- `62` - VT220
- `63` - VT320
- `64` - VT420
- `65` - VT520 (default)

**Feature Codes:**
- `1` - 132 columns
- `4` - Sixel graphics (omitted while the host has graphics disabled: `set_graphics_enabled(false)`, C `ptec_terminal_set_graphics_enabled`)
- `6` - Selective erase
- `9` - National replacement character sets
- `15` - Technical character set
- `22` - Color text
- `52` - Reported by implementation (capability tag emitted in DA response)

**Implementation:** `csi_dispatch_impl()` in `crates/par-term-emu-core/src/terminal/sequences/csi/mod.rs`

#### Secondary Device Attributes

`CSI > c` - Request terminal version

**Response:** `CSI > 82 ; 10000 ; 0 c`
- `82` - par-term version marker
- `10000` - Scrollback capacity
- `0` - ROM cartridge

**Implementation:** `csi_dispatch_impl()` in `crates/par-term-emu-core/src/terminal/sequences/csi/mod.rs`

#### Device Status Report (DSR)

| Sequence | Query | Response |
|----------|-------|----------|
| `CSI 5 n` | Status | `CSI 0 n` (OK) |
| `CSI 6 n` | Cursor Position | `CSI row ; col R` |

**CPR (Cursor Position Report) Notes:**
- Row and column are 1-indexed
- Respects origin mode (reports relative to scroll region if DECOM is set)

#### Mode Query (DECRQM)

`CSI ? mode $ p` - Query DEC private mode state

**Response:** `CSI ? mode ; state $ y`

**States:**
- `0` - Not recognized
- `1` - Set
- `2` - Reset
- `3` - Permanently set
- `4` - Permanently reset

**Implementation:** `csi_dispatch_impl()` in `crates/par-term-emu-core/src/terminal/sequences/csi/mod.rs`

**Supported Modes:**
- DEC private (`CSI ? mode $ p`): 1, 6, 7, 9, 25, 47, 69, 80, 1000, 1002, 1003, 1004, 1005, 1006, 1015, 1047, 1048, 1049, 2004, 2026, 2032
- ANSI (`CSI mode $ p`): 4, 20

All other mode numbers return state `0` (not recognized).

**Note:** Mode query returns state: 0 (not recognized), 1 (set), 2 (reset), 3 (permanently set), 4 (permanently reset)

#### Terminal Parameters (DECREQTPARM)

`CSI x` or `CSI 0 x` or `CSI 1 x` - Request terminal parameters

**Response:** `CSI sol ; 1 ; 1 ; 120 ; 120 ; 1 ; 0 x`
- `sol` - Solicited (2) or unsolicited (3)
- Parity, bits, transmission speed, receive speed, clock, flags

**Implementation:** `csi_dispatch_impl()` in `crates/par-term-emu-core/src/terminal/sequences/csi/mod.rs`

### Window Operations (XTWINOPS)

`CSI Ps ; ... t`

| Ps | Operation | Response | Notes |
|----|-----------|----------|-------|
| 11 | Report window state | `CSI 1 t` | Always reports non-iconified (no window in a headless core) |
| 13 | Report window position | `CSI 3 ; x ; y t` | Pixel position; always `0;0` (no window) |
| 14 | Report pixel size | `CSI 4 ; height ; width t` | Reports terminal pixel dimensions |
| 16 | Report cell size | `CSI 6 ; height ; width t` | Character cell size in pixels |
| 18 | Report text size | `CSI 8 ; rows ; cols t` | Reports character grid size |
| 19 | Report screen size | `CSI 9 ; rows ; cols t` | Screen size in characters |
| 22 | Push title | None | Push current title to stack |
| 23 | Pop title | None | Pop title from stack and apply |
| Other | No-op | None | Window manipulation (1-6, 9, 10) and resize (≥24) accepted as no-ops (headless core has no window to act on) |

**Notes:**
- A single title stack is used for both icon and window titles (no distinction). It holds 10 titles, and a further push drops the oldest
- Window manipulation commands are accepted as no-ops because the library core has no window
- Pixel dimensions default to 0 if not configured via `set_pixel_size`

### Kitty Keyboard Protocol

#### Set Keyboard Flags

`CSI = flags ; mode u`

**Modes:**
- `1` or omitted - Set: replace the current flags with `flags`
- `2` - Add: bitwise OR `flags` into the current flags
- `3` - Report: reply `CSI ? flags u`
- Any other value is treated as Set

**Implementation:** `csi_dispatch_impl()` in `crates/par-term-emu-core/src/terminal/sequences/csi/mod.rs`

#### Query Flags

`CSI ? u` - Query current keyboard flags

**Response:** `CSI ? flags u`

**Implementation:** `csi_dispatch_impl()` in `crates/par-term-emu-core/src/terminal/sequences/csi/mod.rs`

#### Push/Pop Flags

| Sequence | Operation |
|----------|-----------|
| `CSI > flags u` | Push current flags and set new flags |
| `CSI < count u` | Pop flags (count times, default 1) |

**Notes:**
- Each screen has its own flags and stack. The alternate screen starts with flags 0 and an empty stack; leaving it drops them and brings back the main screen's
- A stack holds 4096 entries; a further push drops the oldest
- Flags control event reporting and key disambiguation
- A pop that finds no saved state resets all flags to 0

**Implementation:** `csi_dispatch_impl()` in `crates/par-term-emu-core/src/terminal/sequences/csi/mod.rs`

### VT520 Conformance Level Control

#### DECSCL - Set Conformance Level

`CSI Pl ; Pc " p` - Set terminal conformance level

**Parameters:**
- `Pl` - Conformance level:
  - `1` or `61` - VT100
  - `2` or `62` - VT220
  - `3` or `63` - VT320
  - `4` or `64` - VT420
  - `5` or `65` - VT520 (default)
- `Pc` - 8-bit control mode:
  - `0` - 7-bit controls
  - `1` or `2` - 8-bit controls (accepted and ignored)

**Notes:**
- Changes the terminal's conformance level, affecting which sequences are recognized
- The 8-bit control mode parameter is ignored. 8-bit C1 controls are not supported: U+0080 to U+009F are ignored and the bytes after them are printed as text. The raw byte `0x9C` still ends a DCS or Kitty APC string
- Device Attributes (DA) response reflects the current conformance level
- Default conformance level is VT520

**Implementation:**
- Handler in `crates/par-term-emu-core/src/terminal/sequences/csi/report.rs` (`handle_csi_report()`, the `"`-intermediate arm)
- Conformance level types in `crates/par-term-emu-core/src/conformance_level.rs`

**Example:**
```text
CSI 62 ; 1 " p    # Set to VT220 (the second parameter is ignored)
CSI 5 " p         # Set to VT520 (short form)
CSI 65 " p        # Set to VT520 (long form)
```

**See Also:** `crates/par-term-emu-core/src/conformance_level.rs` for feature-level support checking

#### DECSWBV - Set Warning-Bell Volume

`CSI Ps SP t` - Set warning bell volume (VT520)

**Parameters:**
- `Ps` - Volume level:
  - `0` - Off
  - `1` - Low
  - `2-4` - Medium levels
  - `5-8` - High levels

**Notes:**
- Controls the volume of the warning bell
- Values above 8 are clamped to 8
- Default volume is 4 (moderate)

**Implementation:** `handle_xtwinops()` in `crates/par-term-emu-core/src/terminal/sequences/csi/window.rs`. Without the space, `CSI Ps t` is a window operation and leaves the volume.

**Example:**
```text
CSI 0 SP t    # Turn off warning bell
CSI 4 SP t    # Set to medium volume
CSI 8 SP t    # Set to maximum volume
```

#### DECSMBV - Set Margin-Bell Volume

`CSI Ps SP u` - Set margin bell volume (VT520)

**Parameters:**
- `Ps` - Volume level:
  - `0` - Off
  - `1` - Low
  - `2-4` - Medium levels
  - `5-8` - High levels

**Notes:**
- Controls the volume of the margin bell
- Values above 8 are clamped to 8
- Default volume is 4 (moderate)
- Independent from warning bell volume

**Implementation:** `handle_csi_cursor()` in `crates/par-term-emu-core/src/terminal/sequences/csi/cursor.rs` (dispatched from `csi_dispatch_impl()` in `crates/par-term-emu-core/src/terminal/sequences/csi/mod.rs`)

**Example:**
```text
CSI 0 SP u    # Turn off margin bell
CSI 4 SP u    # Set to medium volume
CSI 8 SP u    # Set to maximum volume
```

### Left/Right Margins

`CSI Pl ; Pr s` - DECSLRM (Set Left/Right Margins)

**Notes:**
- Only works when DECLRMM (mode ?69) is enabled
- Otherwise, `CSI s` saves cursor position (ANSI.SYS)
- Margins are 1-indexed
- Affects cursor movement, scrolling, and editing

**Implementation:** `csi_dispatch_impl()` in `crates/par-term-emu-core/src/terminal/sequences/csi/mod.rs`

### Cursor Save/Restore (ANSI.SYS)

| Sequence | Operation | Notes |
|----------|-----------|-------|
| `CSI s` | Save Cursor | Only if DECLRMM disabled |
| `CSI u` | Restore Cursor | Only if no intermediates |

**Note:** These are legacy ANSI.SYS sequences. Prefer `ESC 7` / `ESC 8` (DECSC/DECRC).

---

## ESC Sequences

ESC (Escape) sequences follow the pattern: `ESC final`

**Implementation:** `esc_dispatch_impl()` in `crates/par-term-emu-core/src/terminal/sequences/esc.rs`

| Sequence | Name | VT Level | Description |
|----------|------|----------|-------------|
| `ESC 7` | DECSC | VT100 | Save cursor (position, colors, attributes) |
| `ESC 8` | DECRC | VT100 | Restore cursor state |
| `ESC H` | HTS | VT100 | Set tab stop at current column |
| `ESC M` | RI | VT100 | Reverse index (move up, scroll down at top) |
| `ESC D` | IND | VT100 | Index (move down, scroll up at bottom) |
| `ESC E` | NEL | VT100 | Next line (CR + LF with scroll) |
| `ESC c` | RIS | VT100 | Reset to initial state (full terminal reset) |
| `ESC V` | SPA | VT420 | Start of Protected Area (enable char protection) |
| `ESC W` | EPA | VT420 | End of Protected Area (disable char protection) |

### Cursor Save/Restore Details

**DECSC (ESC 7) saves**, as do `CSI s`, mode 1048 and mode 1049 on entry. The primary and the alternate screen each have their own slot:
- Cursor position (column, row)
- Graphic rendition (SGR attributes: foreground, background, underline color, cell flags) and the border pen
- Character sets: the G0 and G1 designations and which of them is invoked. G2, G3, GR and single shifts are not implemented
- Pending wrap (xterm's "wrap flag"). Autowrap mode itself is not saved
- Origin mode (DECOM)
- Selective erase attribute (DECSCA)

**DECRC (ESC 8) restores** all of the above:
- The position is absolute. Under a restored origin mode it is held within the bottom and right margins
- With nothing saved, the cursor goes home with default rendition and character sets, origin mode off and protection off (VT510, xterm)
- Cursor style (DECSCUSR) and visibility (DECTCEM) are not saved, so DECRC and leaving the alternate screen keep the current ones
- RIS empties both slots. DECSTR fills the slot of the screen in use with the home position and defaults
- A screen replay (`export_screen_restore_sequence`) ends with the current border pen and restores the one that ESC 7 saved

Mode 1049 saves into the primary screen's slot on entry and restores from it on exit, so a save made on the alternate screen does not reach the primary. A second `CSI ? 1049 h` on the alternate screen saves into the alternate slot.

### Reverse Index (RI) Behavior

- Moves cursor up one line
- If at top of scroll region, scrolls region down
- Respects scroll region boundaries
- New line filled with blanks using the current background

**Background color erase (bce):** the blank cells these operations create take the current background color, and no other attribute: ED, EL, ECH and the selective erases (DECSED, DECSEL, DECSERA), LF, IND, NEL and autowrap when they scroll at the bottom margin, RI, SU, SD, IL, DL, ICH, DCH and insert mode (IRM), with or without left/right margins. This is the `bce` capability that `TERM=xterm-256color`, which a PTY session sets, declares. After `SGR 49` or `SGR 0` the scrolls and edits leave plain default cells. tmux differs in one case: the row an autowrap scrolls in keeps the default background there. xterm.js differs for SD, which it fills with the default background. The bundled web page corrects this, so it shows what the server does.

### Index (IND) Behavior

- Moves cursor down one line
- If at bottom of scroll region, scrolls region up
- Respects scroll region boundaries
- Similar to LF but always moves down (ignoring LNM mode)

### Reset (RIS) Behavior

**Full terminal reset includes:**
- Clear primary and alternate screens
- Reset all modes to defaults (DECAWM, DECOM, etc.)
- Clear scroll regions
- Reset tabs to default (every 8 columns)
- Clear title
- Reset character attributes (SGR)
- Clear the border pen and all cell borders, including in scrollback (the cell border switches are host configuration and stay as they are)
- Move cursor to home (0, 0)
- Clear saved cursor state
- Reset mouse tracking and encoding
- Clear keyboard protocol flags

---

## OSC Sequences

OSC (Operating System Command) sequences follow: `ESC ] Ps ; Pt ST`
where `ST` is either `ESC \` or `BEL` (`\x07`)

**Implementation:** `osc_dispatch_impl()` in `crates/par-term-emu-core/src/terminal/sequences/osc/mod.rs`

### Title and Icon

| Sequence | Operation | Notes |
|----------|-----------|-------|
| `OSC 0 ; title ST` | Set icon + window title | Sets both simultaneously |
| `OSC 2 ; title ST` | Set window title | Window title only |
| `OSC 21 ; title ST` | Push title to stack | Pushes title or current if empty |
| `OSC 22 ST` | Reset pointer shape | Does not change the title stack |
| `OSC 23 ST` | Pop window/icon title from stack | Restores previously pushed title |

**Note:** Title stack operations are also available via XTWINOPS (CSI 22 t / CSI 23 t).

### Directory Tracking

| Sequence | Operation | Notes |
|----------|-----------|-------|
| `OSC 7 ; file://[user@]host[:port]/cwd ST` | Set working directory | Percent-decodes path/username, strips query/fragment, ignores `localhost`, records hostname & username in session variables, can be disabled via `accept_osc7` |

**Format:** `file://hostname/path` (URL-encoded path)

### Hyperlinks (OSC 8)

`OSC 8 ; params ; URI ST`

**Implementation:** `osc_dispatch_impl()` in `crates/par-term-emu-core/src/terminal/sequences/osc/mod.rs`

**Features:**
- Full URI support (http, https, file, etc.)
- Optional `id=...` parameter for link deduplication
- Links stored separately from text
- Can be disabled via `disable_insecure_sequences`

**Example:**
```text
OSC 8 ; ; https://example.com ST clickable text OSC 8 ; ; ST
OSC 8 ; id=unique123 ; https://example.com ST same link OSC 8 ; ; ST
```

### Notifications and Progress

#### iTerm2 Notifications

`OSC 9 ; message ST`

**Implementation:** `osc_dispatch_impl()` in `crates/par-term-emu-core/src/terminal/sequences/osc/mod.rs`
**Security:** Can be blocked via `disable_insecure_sequences`

#### Progress Bar (OSC 9;4)

`OSC 9 ; 4 ; state [; progress] ST` - ConEmu/Windows Terminal style progress reporting

**Implementation:**
- OSC handler in `crates/par-term-emu-core/src/terminal/sequences/osc/notify.rs` (`handle_osc9_progress()`, dispatched from `osc_dispatch_impl()` in `osc/mod.rs`)
- Progress types in `crates/par-term-emu-core/src/terminal/progress.rs`

**States:**
| State | Code | Progress Required | Description |
|-------|------|-------------------|-------------|
| Hidden | 0 | No | Hide progress bar |
| Normal | 1 | Yes (0-100) | Normal progress display |
| Error | 2 | Yes (0-100) | Failed operation |
| Indeterminate | 3 | No | Busy/unknown progress indicator |
| Warning | 4 | Yes (0-100) | Operation with potential issues |

**Examples:**
```text
OSC 9 ; 4 ; 1 ; 50 ST    # Set progress to 50%
OSC 9 ; 4 ; 0 ST         # Hide progress bar
OSC 9 ; 4 ; 2 ; 100 ST   # Show error state at 100%
OSC 9 ; 4 ; 3 ST         # Show indeterminate progress
OSC 9 ; 4 ; 4 ; 75 ST    # Show warning state at 75%
```

**Features:**
- Progress values automatically clamped to 0-100
- Can be used for file transfers, compilation, deployments
- Terminal UI can display in tab bar, title bar, or dedicated UI
- Indeterminate state for operations with unknown duration

#### Named Progress Bars (OSC 934)

`OSC 934 ; action ; id [; key=value ...] ST` - Named progress bar protocol for concurrent progress tracking

**Implementation:**
- OSC handler in `crates/par-term-emu-core/src/terminal/sequences/osc/notify.rs` (`handle_osc934()`)
- Named progress types in `crates/par-term-emu-core/src/terminal/progress.rs` (`NamedProgressBar`, `ProgressBarCommand`)

**Actions:**
| Action | Description |
|--------|-------------|
| `set` | Create or update a named progress bar |
| `remove` | Remove a specific progress bar by ID |
| `remove_all` | Remove all progress bars |

**Parameters (for `set` action):**
| Parameter | Values | Description |
|-----------|--------|-------------|
| `percent=N` | 0-100 | Progress percentage (clamped) |
| `label=text` | String | Descriptive label for the progress bar |
| `state=S` | `normal`, `indeterminate`, `warning`, `error`, `hidden` | Progress state |

**Examples:**
```text
OSC 934 ; set ; dl-1 ; percent=50 ; label=Downloading ST
OSC 934 ; set ; build ; state=indeterminate ; label=Compiling ST
OSC 934 ; set ; job ; state=error ; label=Build failed ST
OSC 934 ; remove ; dl-1 ST
OSC 934 ; remove_all ST
```

**Features:**
- Multiple concurrent progress bars with unique IDs
- Optional labels for user-friendly descriptions
- All states from OSC 9;4 supported
- Progress percentage clamped to 0-100

**Python API:**
```python
# Get progress state
progress = terminal.progress_bar()
has_progress = terminal.has_progress()
value = terminal.progress_value()
state = terminal.progress_state()

# Set progress
terminal.set_progress(ProgressState.Normal, 50)
terminal.clear_progress()
```

#### urxvt Notifications

`OSC 777 ; notify ; title ; body ST`

**Implementation:** `osc_dispatch_impl()` in `crates/par-term-emu-core/src/terminal/sequences/osc/mod.rs`
**Security:** Can be blocked via `disable_insecure_sequences`

### Clipboard (OSC 52)

`OSC 52 ; selection ; data ST`

**Implementation:** `osc_dispatch_impl()` in `crates/par-term-emu-core/src/terminal/sequences/osc/mod.rs`

**Selection targets:**
- `c` - Clipboard
- `p` - Primary selection
- `s` - Secondary selection

**Operations:**
- Write: `OSC 52 ; c ; base64_data ST`
- Query: `OSC 52 ; c ; ? ST` (requires `allow_clipboard_read`)

**Security:**
- Write always permitted
- Read requires `allow_clipboard_read = true`
- Can be fully blocked via `disable_insecure_sequences`

**Response (when querying):** `OSC 52 ; c ; base64_data ST`

### Color Queries and Modification

#### Query Colors

| Sequence | Query | Response |
|----------|-------|----------|
| `OSC 10 ; ? ST` | Default foreground | `OSC 10 ; rgb:rrrr/gggg/bbbb ST` |
| `OSC 11 ; ? ST` | Default background | `OSC 11 ; rgb:rrrr/gggg/bbbb ST` |
| `OSC 12 ; ? ST` | Cursor color | `OSC 12 ; rgb:rrrr/gggg/bbbb ST` |

**Format:** 16-bit RGB values (0000-ffff) per component

**Example response:** `OSC 10 ; rgb:ffff/ffff/ffff ST` (white)

#### Set Colors

| Sequence | Operation | Security |
|----------|-----------|----------|
| `OSC 4 ; idx ; colorspec [; idx ; colorspec ...] ST` | Set palette colors 0-255 (16 up are replayed to viewers, not rendered) | Requires insecure sequences enabled |
| `OSC 10 ; colorspec ST` | Set default foreground | Requires insecure sequences enabled |
| `OSC 11 ; colorspec ST` | Set default background | Requires insecure sequences enabled |
| `OSC 12 ; colorspec ST` | Set cursor color | Requires insecure sequences enabled |
| `OSC 104 ST` | Reset all palette colors to the host's configured ones | Requires insecure sequences enabled |
| `OSC 104 ; idx [; idx ...] ST` | Reset the named palette colors to the host's configured ones | Requires insecure sequences enabled |
| `OSC 110 ST` | Reset default foreground to the host-configured color, else the built-in | Requires insecure sequences enabled |
| `OSC 111 ST` | Reset default background to the host-configured color, else the built-in | Requires insecure sequences enabled |
| `OSC 112 ST` | Reset cursor color to the host-configured color, else the built-in | Requires insecure sequences enabled |

**Color specification formats:**
- `rgb:RR/GG/BB` (hex values, case-insensitive)
- `#RRGGBB` (hex format, exactly six digits)

An `rgb:` part is 1 to 4 hex digits. One digit `d` means `d` times 17 (`f` is full intensity); two to four digits give their first two. A value with a sign or an empty part is ignored.

#### Color Palette Stack

XTPUSHCOLORS/XTPOPCOLORS (xterm extension): save/restore the dynamic colors (OSC 10/11/12 targets) plus the ANSI palette (OSC 4 target) on a 10-deep stack.

| Sequence | Operation | Notes |
|----------|-----------|-------|
| `CSI # P` | XTPUSHCOLORS — push current colors | Silently ignored when the stack is full (depth 10) |
| `CSI # Q` | XTPOPCOLORS — pop and restore top entry | No-op on an empty stack |
| `CSI # R` | XTREPORTCOLORS — report stack state | Response: `CSI ? used ; last # Q` |

Implementation: `crates/par-term-emu-core/src/terminal/sequences/csi/color_stack.rs`. The report reply matches xterm byte-for-byte (`used` = current depth, `last` = high-water mark, private-marker `?`, intermediate `#`, final `Q`). Parameterized forms: `CSI Pi # P` stores the current colors into stack slot Pi (1-10, padding intermediate slots with current-color snapshots when the slot is beyond the current depth) and `CSI Pi # Q` restores slot Pi without popping; Pi 0 or omitted keeps the push/pop semantics. RIS and DECSTR clear the stack.

### Shell Integration (OSC 133)

`OSC 133 ; marker ; ... ST`

**Implementation:** `handle_osc_shell()` in `crates/par-term-emu-core/src/terminal/sequences/osc/shell.rs` (dispatched from `osc_dispatch_impl()` in `osc/mod.rs`)

**Markers:**
- `A` - Prompt start
- `B` - Prompt end / command start
- `C` - Command end / output start. `C ; text` names the command, semicolons included, up to the parser's limit of 16 OSC parameters. Of the semantic-prompt options only `cmdline_url=` (percent-encoded) and `cmdline=` name a command. Empty text clears the stored command
- `D ; exit_code` - Output end with exit code

**Usage:** Enables semantic markup of shell prompt, command, and output zones for:
- Smart scrolling (jump between commands)
- Command extraction
- Exit code tracking
- Output selection

**Example sequence:**
```text
OSC 133 ; A ST           # Prompt starts
OSC 133 ; B ST           # Command starts
(user types command)
OSC 133 ; C ST           # Output starts
(command output)
OSC 133 ; D ; 0 ST       # Command finished with exit code 0
```

### iTerm2 Inline Images (OSC 1337)

`OSC 1337 ; File=name=<base64>;size=<bytes>;inline=1:<base64-data> ST`

**Implementation:**
- OSC handler in `crates/par-term-emu-core/src/terminal/sequences/osc/mod.rs`
- iTerm2 parser in `crates/par-term-emu-core/src/graphics/iterm.rs`
- Graphics store in `crates/par-term-emu-core/src/graphics/mod.rs`

**Parameters:**

| Parameter | Required | Description |
|-----------|----------|-------------|
| `name` | No | Filename (base64-encoded) |
| `size` | No | File size in bytes. A multipart transfer with `size=` completes when that many bytes have arrived; without it `FileEnd` completes it |
| `width` | No | Display width (auto, Npx, N%, Ncells) |
| `height` | No | Display height (auto, Npx, N%, Ncells) |
| `preserveAspectRatio` | No | 0=stretch, 1=preserve (default=1) |
| `inline` | Yes | Must be `1` for display |

**Supported Formats:**
- PNG (detected automatically)
- JPEG (detected automatically)
- GIF (static only, first frame)
- Base64-encoded image data follows colon (`:`)

**Width/Height Specifications:**
- `auto` - Original dimensions (also `0`, and any value that is not above zero)
- `Npx` - Exact pixels (e.g., `100px`)
- `N%` - Percentage of terminal width/height (e.g., `50%`)
- `N` or `Ncells` - Terminal cells (e.g., `10` or `10cells`)

The size is turned into whole cells (rounded up), stored as the placement's `columns` and `rows`, and sets how far the cursor moves. With one of `width`/`height`, the other follows the aspect ratio. With both, the image is fitted inside that box, or fills it when `preserveAspectRatio=0`. The pixel data is not resampled, and `requested_width`/`requested_height` keep the values as sent.

**Example:**
```text
OSC 1337 ; File=inline=1:iVBORw0KGgoAAAA... ST
```

**Multipart transfers:** `MultipartFile=<args>`, then one or more `FilePart=<base64>`, then `FileEnd`. `FileEnd` closes an open transfer and does nothing when none is open. A `FileEnd` that arrives before the declared `size=` fails the transfer (`FileTransferFailed` for a download, `InlineImageDropped` for an image) with a reason that names both byte counts. Without `size=`, an inline image is bounded by the graphics memory limit and a download by the maximum transfer size.

**Malformed input:** iTerm2 ends the parameter section at the *first* `:`
(`VT100XtermParser.m` in the iTerm2 sources treats it as the header end for
`File=`/`Copy=`), so arguments must be `;`-separated with a single `:` before
the base64 payload. Sequences that join arguments with `:` are therefore
rejected here as well — the remainder lands in the payload and fails base64
decode. Every dropped `File=`/`MultipartFile=`/`FilePart=` sequence emits an
`InlineImageDropped` terminal event (see `poll_events`) so a malformed emitter
is distinguishable from a sequence never sent.

**Features:**
- Automatic image format detection (PNG, JPEG, GIF)
- Dimension specification in multiple units
- Aspect ratio preservation
- Base64 decoding with padding tolerance; bits past the last byte are ignored (Kitty image data too)

**Security:** `disable_insecure_sequences` drops the OSC 1337 `File`, `MultipartFile`, `FilePart`, `FileEnd` and `RequestUpload` commands without an image, event or reply.

**Note:** Graphics are converted to RGBA pixel data and stored in the unified `GraphicsStore` alongside Sixel and Kitty graphics.

### iTerm2 User Variables (OSC 1337 SetUserVar)

`OSC 1337 ; SetUserVar=<name>=<base64_value> ST`

**Implementation:** `handle_set_user_var()` in `crates/par-term-emu-core/src/terminal/sequences/osc/iterm.rs` (storage in `BadgeState::set_user_var()`, `crates/par-term-emu-core/src/terminal/state.rs`)

Shell integration scripts use this sequence to report session metadata such as hostname, username, and current directory. The value is base64-encoded UTF-8 text.

**Behavior:**
1. Payload is split on the first `=` to extract name and encoded value
2. Value is base64-decoded (STANDARD alphabet) and validated as UTF-8
3. Stored in `session_variables.custom` HashMap on the terminal
4. A `UserVarChanged` event is emitted if the value actually changed (includes old value)
5. No event is emitted if the new value equals the existing value

**Example shell script:**
```bash
printf '\e]1337;SetUserVar=%s=%s\a' "hostname" "$(printf '%s' "$(hostname)" | base64 | tr -d '\n')"
```

**Error Handling:**
- Missing `=` separator: silently ignored
- Empty variable name: silently ignored
- Invalid base64: silently ignored
- Invalid UTF-8 after decoding: silently ignored

---

## DCS Sequences

DCS (Device Control String) sequences follow: `ESC P ... ESC \`

**Implementation:** `crates/par-term-emu-core/src/terminal/sequences/dcs/mod.rs`

### Sixel Graphics (DCS q)

`DCS Pa ; Pb ; Ph q ... ST`

**Implementation:**
- DCS handlers in `crates/par-term-emu-core/src/terminal/sequences/dcs/mod.rs` (`dcs_hook()`, `dcs_put()`, `dcs_unhook()`)
- Sixel parser in `crates/par-term-emu-core/src/sixel.rs`
- Graphics store in `crates/par-term-emu-core/src/graphics/mod.rs`

**Raster Attributes:**
- `Pa` - Pixel aspect ratio
- `Pb` - Background mode (1=leave current, 2=use background color). Every value behaves the same here: a pixel nothing drew is transparent, so the terminal background shows through. No background fill is added, which would cost the declared image size. Pixels drawn with color 0 are opaque
- `Ph` - Horizontal grid size

**Placement:** `CSI ? 80 h/l` (DECSDM) selects the placement mode — set (display): the image paints at the home position and the cursor stays put; reset (scrolling, the default): the image paints at the cursor and the cursor advances below it. DECRQM reports mode 80.

**Sixel Commands:**

| Command | Syntax | Operation |
|---------|--------|-----------|
| Color select | `#Pc` | Select color Pc |
| Color define | `#Pc ; Pu ; Px ; Py ; Pz` | Define color RGB or HLS |
| Raster attributes | `" Pa ; Pb ; Ph ; Pv` | Declare image dimensions; drawn pixels beyond them are kept, up to the size limits |
| Repeat | `! Pn s` | Repeat sixel s count Pn times |
| Graphics CR | `$` | Carriage return (column 0) |
| Graphics LF | `-` | Line feed (next sixel row) |
| Sixel data | `? - ~` | Draw sixels (6 pixels vertical) |

**Color Definition Modes:**
- `Pu = 1` - DEC HLS: hue in degrees with blue at 0 (red 120, green 240), then lightness and saturation in percent
- `Pu = 2` - RGB color space, in percent (values over 100 count as 100)

**Features:**
- Up to 256 colors (palette indices 0-255)
- Repeat operator for compression
- Raster attributes for size declaration
- Half-block rendering fallback for terminals without Sixel support

**Resource Limits:**
- Sixel graphics are subject to per-terminal limits to prevent pathological memory usage:
  - Default: 1024x1024 pixels, max repeat count 10,000, max 1,000 graphics
  - Hard ceilings: 4096x4096 pixels, repeat count ≤ 10,000, max 1024 graphics
- Limits can be tuned via:
  - Rust: `Terminal::set_sixel_limits(max_width, max_height, max_repeat)` and `Terminal::set_max_sixel_graphics(max_count)` (clamped to 1024)
  - Python: `Terminal.set_sixel_limits(...)` and `Terminal.set_sixel_graphics_limit(...)`

**Security:** Can be blocked via `disable_insecure_sequences`

### Cell Borders (DCS 1 + b)

`DCS 1 + b cell-border ; OP [ ; FIELD ]* ST`

> **Experimental:** The cell border protocol is an unratified draft (version 1), not registered with any standards body. A Ghostty fork is the reference implementation. The framing and feature list may change.

Cell borders are thin, independently styled lines drawn on the edges and centrelines of terminal cells. They do not consume character positions: a bordered panel uses the same cells as an unbordered one. A border is a cell attribute, like a background color, so it moves, scrolls, erases and reflows with the cells that carry it. The reference draft is `specs/cell-border-protocol.md` on the `joshka/cell-borders` branch of <https://github.com/joshka/ghostty>; the design record for this implementation is `docs/superpowers/plans/2026-11-29-cell-border-protocol.md`.

**Implementation:**
- Framing and payload cap in `crates/par-term-emu-core/src/terminal/sequences/dcs/mod.rs`, the payload handler in `sequences/dcs/cell_border.rs`
- Grammar in `crates/par-term-emu-core/src/cell_borders/parse.rs` (`parse_cell_border`)
- Data model, caps and shared-edge resolution in `crates/par-term-emu-core/src/cell_borders/mod.rs`; the interned store in `store.rs`; the drawing rules in `geometry.rs` (`border_geometry`)
- Pen, switches and rectangle painting in `crates/par-term-emu-core/src/terminal/cell_border_api.rs`; table reclamation in `terminal/border_reclaim.rs`

#### Framing

- `DCS` is `ESC P` and `ST` is `ESC \`. The 8-bit `ST` is accepted wherever this terminal accepts it for other DCS strings. Applications send the 7-bit forms.
- The DCS carries exactly one numeric parameter, `1` (the protocol version), the intermediate `+` and the final `b`. The sequence is ignored when the parameter, intermediate or final differ: no parameter, `0` or `2`, a subparameter or a second parameter, no intermediate, `$` or two intermediates, or a final other than `b`.
- The payload starts with the literal namespace `cell-border`. Any other namespace is ignored.
- Fields are separated by `;`. There is no whitespace; spaces in examples are for reading only.
- A payload longer than 256 bytes is ignored whole; one of exactly 256 bytes is parsed.
- A malformed command (unknown operation, missing or extra positional field, out-of-range value, malformed extension field) is ignored entirely. The terminal never applies part of one.
- No command moves the cursor or changes SGR attributes.

#### Operations

| `OP` | Fields | Reply | Effect |
|------|--------|-------|--------|
| `q` | none | yes | Capability query |
| `pen` | `MASK;STROKE` | no | Set the selected pen segments to `STROKE` |
| `pen-clear` | `MASK` | no | Remove the selected pen segments |
| `set` | `MASK;STROKE;ROWS;COLS` | no | Set the selected segments on every cell in a rectangle |
| `clear` | `MASK;ROWS;COLS` | no | Remove the selected segments from every cell in a rectangle |
| `pen-round` | `JOINTS` | no | Round the selected pen joints |
| `pen-square` | `JOINTS` | no | Make the selected pen joints square |
| `round` | `JOINTS;ROWS;COLS` | no | Round the selected joints of every cell in a rectangle |
| `square` | `JOINTS;ROWS;COLS` | no | Make the selected joints of every cell in a rectangle square |

`STROKE` is the four fields `WIDTH;COLOR;PLACEMENT;LAYER`.

| Field | Range | Meaning |
|-------|-------|---------|
| `MASK` | `1..4095` | Bitwise OR of segment bits |
| `JOINTS` | `1..255` | Bitwise OR of joint bits |
| `WIDTH` | `1..64` | Total thickness in 1/256 of the cell width, always at least one device pixel |
| `COLOR` | `RRGGBB`, `pN` (`N` in `0..255`), or `fg` | Opaque RGB (either case), a palette index, or the default foreground |
| `PLACEMENT` | `0` or `1` | `0`: inside the cell. `1`: centred on the cell edge |
| `LAYER` | `0` or `1` | `0`: below text. `1`: above text |
| `ROWS`, `COLS` | `1..65535` | Rectangle size from the cursor |

Decimal fields have no sign and no leading `+`. Leading zeros are allowed. `WIDTH` `0` is malformed; `MASK` and `JOINTS` `0` select nothing and are malformed.

#### Extension Fields

Stroke commands (`pen`, `set`) and the joint operations accept any number of `KEY=VALUE` fields after their last positional field. `KEY` is one or more of `a-z` and `-`; `VALUE` is one or more of `a-z`, `0-9` and `-`. A field without `=`, an empty key or value, or a character outside those sets makes the command malformed, so hex colors in values are lowercase.

The terminal ignores keys it does not know, and known keys with values it does not know or that are out of range, without rejecting the command. A repeated key's last valid value wins. This lets an application request newer styles and get the version 1 rendering on older terminals; an application that needs exact rendering checks the feature list.

| Key | Values | Applies to | Default |
|-----|--------|------------|---------|
| `style` | `solid`, `double`, `dashed`, `dotted` | stroke commands | `solid` |
| `priority` | `0..15` | stroke commands | `0` |
| `outside` | lowercase `rrggbb`, `pN`, or `default` | joint operations | none |
| `radius` | `1..256`, in 1/256 of the cell width | joint operations | terminal default (`128`) |

A joint operation without `outside` or `radius` leaves the stored value unchanged. `radius=0` and out-of-range values leave the radius unset.

#### Capability Query and Detection

```text
-> DCS 1 + b cell-border;q ST
<- DCS 1 + b cell-border;ok;VERSION;FEATURES ST
```

`VERSION` is `1`. `FEATURES` is a comma-separated list. A version 1 terminal reports at least `pen,rect,half,center,palette` and may also report `style`, `round`, `priority`, `outside` and `radius`. Applications ignore feature names they do not recognize. This terminal writes the list in the reference terminal's order: `pen,rect,half,center,palette,priority,style,round,outside,radius`.

| Feature | Meaning |
|---------|---------|
| `pen` | `pen` and `pen-clear` |
| `rect` | `set` and `clear` |
| `half` | Half outer edges (bits 0-7 individually) |
| `center` | Centreline arms (bits 8-11) |
| `palette` | `pN` and `fg` colors |
| `style` | The `style` key |
| `round` | The joint operations: rounded corners and forks |
| `priority` | The `priority` key for shared edges |
| `outside` | The `outside` key: filling the corner a rounded joint cuts off |
| `radius` | The `radius` key: the arc radius of rounded joints |

An application detects support without a timeout by sending the query immediately followed by Primary Device Attributes (`CSI c`). Terminals answer in order, so a border reply before the DA1 reply means support, and a DA1 reply with no border reply before it means no support. Terminals and multiplexers that do not know the protocol discard the DCS and still answer DA1. An application must not infer support from `TERM` or `TERM_PROGRAM`; without a reply it falls back to box-drawing characters and reserves the columns and rows those need.

#### Segments and Joints

Each cell has twelve segments: two halves of each outer edge and four centre arms.

```text
                 TOP_LEFT       TOP_RIGHT
              +--------------+--------------+
     LEFT_TOP |              |              | RIGHT_TOP
              |            V_TOP            |
              +--- H_LEFT ---+--- H_RIGHT --+
              |          V_BOTTOM           |
  LEFT_BOTTOM |              |              | RIGHT_BOTTOM
              +--------------+--------------+
                BOTTOM_LEFT    BOTTOM_RIGHT
```

| Segment | Bit | Mask | | Segment | Bit | Mask |
|---------|-----|------|---|---------|-----|------|
| `TOP_LEFT` | 0 | 1 | | `BOTTOM_RIGHT` | 5 | 32 |
| `TOP_RIGHT` | 1 | 2 | | `LEFT_TOP` | 6 | 64 |
| `RIGHT_TOP` | 2 | 4 | | `LEFT_BOTTOM` | 7 | 128 |
| `RIGHT_BOTTOM` | 3 | 8 | | `H_LEFT` | 8 | 256 |
| `BOTTOM_LEFT` | 4 | 16 | | `H_RIGHT` | 9 | 512 |
| | | | | `V_TOP` | 10 | 1024 |
| | | | | `V_BOTTOM` | 11 | 2048 |

| Group | Mask | | Group | Mask |
|-------|------|---|-------|------|
| `TOP` | 3 | | `OUTLINE` | 255 |
| `RIGHT` | 12 | | `HORIZONTAL` | 768 |
| `BOTTOM` | 48 | | `VERTICAL` | 3072 |
| `LEFT` | 192 | | `ALL` | 4095 |

A full edge is two halves, not a separate slot: setting `TOP`, then `TOP_LEFT` with another stroke, changes only the left half. Half edges and centre arms together outline any Unicode quadrant or half block; `▘` is outlined by `TOP_LEFT|LEFT_TOP|H_LEFT|V_TOP` (mask 1345).

Eight joint flags decide whether two meeting segments form a square or a rounded corner. Each flag names the quadrant that lies inside its own cell, so a widget can round all four of its corners without writing to its neighbours.

| Joint | Bit | Mask | Arms it joins |
|-------|-----|------|---------------|
| `CORNER_TOP_LEFT` | 0 | 1 | `TOP_LEFT` and `LEFT_TOP` |
| `CORNER_TOP_RIGHT` | 1 | 2 | `TOP_RIGHT` and `RIGHT_TOP` |
| `CORNER_BOTTOM_RIGHT` | 2 | 4 | `BOTTOM_RIGHT` and `RIGHT_BOTTOM` |
| `CORNER_BOTTOM_LEFT` | 3 | 8 | `BOTTOM_LEFT` and `LEFT_BOTTOM` |
| `CENTER_TOP_RIGHT` | 4 | 16 | `V_TOP` and `H_RIGHT` |
| `CENTER_BOTTOM_RIGHT` | 5 | 32 | `H_RIGHT` and `V_BOTTOM` |
| `CENTER_BOTTOM_LEFT` | 6 | 64 | `V_BOTTOM` and `H_LEFT` |
| `CENTER_TOP_LEFT` | 7 | 128 | `H_LEFT` and `V_TOP` |

The corner joints are group `CORNERS` (mask 15) and the centre joints `CENTER` (mask 240). All flags start square. A rounded quadrant takes effect only when both of its arms are present after shared-edge merging and this cell's strokes won; otherwise the flag has no effect. The arc takes the horizontal arm's stroke, is clamped to the cell and to the arms present, and continues into the next collinear half segment when that segment has the identical stroke. The `outside` color fills the corner an arc cuts off, above cell backgrounds and below text and both border layers.

#### The Pen

The pen is a border set held in the cursor's rendition state, alongside the SGR attributes. It starts empty. Every cell the terminal writes or blanks takes a copy of the pen as its border set, replacing what was there; with an empty pen that clears the cell's borders. The pen never affects a cell the terminal does not write or blank: moving the cursor, changing margins and scrolling the viewport leave existing borders as they are.

| Operation | Effect on borders |
|-----------|--------------------|
| Printing a character | The cell takes the pen |
| Printing a wide character | Both cells take the pen, except that the right-hand edge segments and right-hand corner joints are omitted from the first cell, and the left-hand ones from the second, so no line appears inside the glyph |
| Overwriting half of a wide character | The other half is blanked and takes the pen |
| ECH, EL, ED (0, 1, 2) | Erased cells take the pen |
| ED 3 (erase scrollback) | Borders in scrollback are removed with the lines |
| DECSED, DECSEL (selective erase) | Erased cells take the pen; protected cells keep their borders |
| ICH, DCH | Shifted cells keep their borders; new blank cells take the pen |
| IL, DL, SU, SD, linefeed at the bottom margin, RI at the top margin | Moved lines keep their borders; new blank lines take the pen |
| DECALN | Every cell on the screen takes the pen; the pen itself is unchanged |
| Any other operation that writes or blanks cells | The written or blanked cells take the pen |
| Rectangle `set`, `clear`, `round` and `square` | Change only the cells in the rectangle; the pen is unchanged |
| SGR 0 (including `CSI m`) | Clears the pen, including joints, outside color and radius |
| Other SGR parameters | The pen is unchanged |
| DECSC, DECRC | The pen is saved and restored with the other rendition state; DECRC with nothing saved gives home and default state, so the pen is empty |
| Modes 1048 and 1049 | Save and restore the pen as DECSC and DECRC do |
| DECSTR | Clears the pen; borders on cells are unchanged |
| RIS | Clears the pen and all borders, including in scrollback |

#### Rectangle Rules

`set`, `clear`, `round` and `square` act on the rectangle whose top-left cell is the cursor position, `ROWS` tall and `COLS` wide, clipped to the screen. Scroll margins do not clip it; origin mode affects only where the cursor already is. The cursor and the pen do not move.

- `set` gives every cell in the rectangle the stroke on the selected segments. It does not draw only the perimeter; to outline a panel, set four one-cell-wide strips.
- `clear` removes the selected segments from every cell in the rectangle.
- `round` and `square` change the selected joint flags of every cell in the rectangle.
- Unselected segments and joints are unchanged.
- Rectangles address physical cells, so a rectangle may give the two cells of a wide character different borders.

#### Shared Edges

A cell's right edge and its right-hand neighbour's left edge are one line, as are a bottom edge and the top edge of the cell below. When both cells have a **centred** stroke on the matching half segment, only one is drawn: the higher `priority`, then the wider, then the right-hand or lower cell. Line style and color do not affect the choice; the winning stroke keeps its own. Inside strokes never merge, and a centred and an inside stroke on the same edge both draw. Merging happens only when drawing: each cell keeps its own border set, so moving or erasing one cell never changes its neighbour, and the result never depends on the order cells were written in.

| Left or upper cell | Right or lower cell |
|--------------------|---------------------|
| `RIGHT_TOP` | `LEFT_TOP` |
| `RIGHT_BOTTOM` | `LEFT_BOTTOM` |
| `BOTTOM_LEFT` | `TOP_LEFT` |
| `BOTTOM_RIGHT` | `TOP_RIGHT` |

#### Multiplexers

A multiplexer must not forward these commands through a passthrough (for example tmux `allow-passthrough`): it redraws panes from its own cell state, so forwarded borders would be lost or land in the wrong place. A multiplexer that does not implement the protocol discards the commands and answers DA1 itself, so applications inside it fall back correctly. One that implements it stores borders as cell attributes, answers the query itself only if the outer terminal supports the protocol, and redraws them to the outer terminal with the pen and rectangle commands. Borders are never copied as characters and keep their own color under inverse, faint, conceal, blink and selection.

#### This Implementation

The following is specific to this terminal and not part of the protocol.

- **Off by default.** The library cannot know what its embedder draws, so a `Terminal` discards every `cell-border` DCS as an unknown sequence and never answers the query until the embedder turns the protocol on. A `Terminal` that only mirrors bytes (a multiplexer's pane emulator, a streaming mirror) stores borders and must never answer, because it does not own the PTY; the `Terminal` that owns the PTY answers only when its viewers can draw what it would advertise.
- **Two switches.** `Terminal::set_cell_borders(enabled)` decides whether commands in the byte stream are applied; off means they are discarded. `Terminal::set_cell_border_features(Some(features))` sets the list the query is answered with and also enables the protocol, because a terminal that advertises borders must store them; `None` stops answering and leaves storing as it was. Advertise only what the active renderer draws: a feature announced and not drawn is silent layout loss for the application. `Terminal::apply_cell_border(command)` applies one parsed command directly and is not gated on either switch; an embedder calling it is making its own choice. See [RUST_USAGE.md](RUST_USAGE.md#cell-borders-experimental).
- **Host configuration.** Both switches are host configuration, not state learned from the stream: they survive RIS and a snapshot restore, are never serialized, and turning storing off leaves the table, the pen and every border already on a cell as they are.
- **Payload cap.** A `cell-border` payload longer than 256 bytes (`MAX_CELL_BORDER_PAYLOAD_BYTES`) trips the DCS buffer at that cap and the whole sequence is dropped at `ST`, whether it arrives in one read or split across reads; the next well-formed command still parses.
- **Table cap and reclamation.** Every distinct border set is interned in a per-terminal table capped at 65,535 sets (`MAX_BORDER_SETS`), and cells hold a 32-bit id into it (0 means no borders). When the table is full and a command needs a new set, the ids that no cell of either grid, the pen, the saved pen or a live wide-character pair references any more are swept: the table is compacted under ids `1..=n`, every holder is rewritten and both grids are marked for a full repaint. A sweep costs one pass over the cells, so it is limited to one per parse pass and one per second. A command that arrives too soon, or one whose table holds no dead set, is refused: a pen command leaves the pen unchanged and interns nothing, and a rectangle stops at the cell that was refused, so the cells before it changed and the rest did not. Existing sets keep working throughout.
- **Wide characters.** The two masked variants a wide character stores on its halves are interned together with the pen, so a pen is only ever committed with every set a printed character will store, and each half keeps its own set through a resize.
- **Damage.** A rectangle command marks the rows it painted and the rows directly above and below them, because a cell's geometry depends on its neighbours.
- **Carried by the styled exports.** `export_screen_restore_sequence`, `export_visible_screen_styled`, `export_visible_screen_styled_lines` and `export_scrollback` in an ANSI format emit pen and rectangle commands, so a terminal with borders enabled rebuilds the stored sets on replay. Python and C expose border masks. par-mux attach redraws borders on capable hosts, and the streaming server sends border state to viewers that declare support. The bundled web client does not declare support. The [screenshot renderer](ARCHITECTURE.md#screenshot-module) draws borders in raster output, not SVG.

### Kitty Graphics Protocol (APC G)

`APC G <key>=<value>,<key>=<value>;<base64-data> ST`

**Note:** The terminal intercepts Kitty APC sequences (`ESC _ G ... ST`) with a byte-level pre-filter before the VTE parser, since vte 0.15 does not deliver APC payload bytes to the `Perform` trait.

**Implementation:**
- Kitty APC pre-filter in `crates/par-term-emu-core/src/terminal/apc_filter.rs`, driven by `filter_apc_and_advance()` in `crates/par-term-emu-core/src/terminal/mod.rs`
- Kitty parser in `crates/par-term-emu-core/src/graphics/kitty/` (payload parsing, command dispatch, image decoding)
- Graphics store in `crates/par-term-emu-core/src/graphics/mod.rs`

#### Actions

| Action | Code | Description |
|--------|------|-------------|
| Transmit | `a=t` | Transmit image data (store only, no display) |
| Transmit and Display | `a=T` | Transmit and display image |
| Query | `a=q` | Query terminal graphics support |
| Display | `a=p` | Display previously transmitted image |
| Delete | `a=d` | Delete images by ID or position |
| Frame | `a=f` | Add an animation frame to an image, or edit one in place (`r=`) |
| Animation Control | `a=a` | Control animation playback |

#### Transmission Format

| Format | Code | Description |
|--------|------|-------------|
| RGBA | `f=32` | Raw 32-bit RGBA pixel data (default) |
| RGB | `f=24` | Raw 24-bit RGB pixel data |
| PNG | `f=100` | PNG image data |

| Medium | Code | Description |
|--------|------|-------------|
| Direct | `t=d` | Data in the escape sequence (default) |
| File | `t=f` | Load from file path (requires file-media mode `all`; refused by default) |
| Temporary File | `t=t` | Load from temporary file (default mode: spec-named temp files only) |
| Shared Memory | `t=s` | Not supported; the image is refused |

#### Parameters

Several keys change meaning with the action. Put `a=` before them in the control list.

**Image Identification:**
- `i=<id>` - Image ID for reuse
- `p=<id>` - Placement ID

**Dimensions:**
- `s=<width>` - Image width in pixels (on `a=a`: playback state, `1` stop, `2` loading, `3` loop)
- `v=<height>` - Image height in pixels (on `a=a`: number of plays)
- `c=<cols>` - Display width in terminal cells (on `a=f`: base frame; on `a=a`: frame to show)
- `r=<rows>` - Display height in terminal cells (on `a=f` and `a=a`: frame number)
- `x=`, `y=`, `w=`, `h=` - Source rectangle in pixels

**Positioning:**
- `X=<offset>` - Left offset in pixels (on `a=f`: composition mode, `0` alpha blend, `1` overwrite)
- `Y=<offset>` - Top offset in pixels (on `a=f`: background color)
- `z=<index>` - Z-index; negative draws under text (on `a=f` and `a=a`: frame gap in milliseconds)
- `P=<parent_id>` - Parent image ID for relative positioning
- `Q=<parent_placement>` - Parent placement ID for relative positioning
- `H=`, `V=` - Offset from the parent in cells

A relative placement moves with its parent and is deleted with it, and placing it never moves the cursor. It is refused with `ENOPARENT` (no such parent), `ECYCLE` (it would be its own ancestor) or `ETOODEEP` (more than 8 levels, counting the children the placement already has). A child of a virtual or scrolled-off parent is placed at the cursor. A negative column is held at 0, and a large `V=` can give a row below the screen.

**Chunking:**
- `m=1` - More chunks follow
- `m=0` - Last chunk (default)

**Other:**
- `d=<letter>` - What `a=d` deletes. Virtual placements go only with `i`, `I`, `r` and `R`, and one that stays keeps its image's data through an uppercase delete
- `q=<level>` - Reply suppression (`1` suppresses `OK`, `2` suppresses all replies)
- `U=1` - Virtual placement (Unicode placeholder mode)
- `o=z` - Compression (z=zlib)
- `C=1` - Suppress cursor movement after display (default: cursor advances below the image)

#### Features

**Cursor Movement:**
- After a display placement (`a=T`/`a=p`), the cursor moves to the first line below the image, spanning the placement's row count (via `c=`/`r=` footprint or pixel-derived size)
- `C=1` suppresses the move; virtual placements (`U=1`) never move the cursor
- The advance flows through the ordinary newline path, so the scroll region and scrollback promotion apply exactly as for a multi-row text write

**Image Reuse:**
- Images transmitted with `a=t` are stored by ID
- Subsequent placements use `a=p,i=<id>` to reuse pixel data
- Reduces memory usage for multiple instances
- Managed by `GraphicsStore` with Arc-based pixel sharing

**Animation Support:**
- Multi-frame animations via `a=f` action: frame 1 is the transmitted image, `a=f` appends
  a frame or, with `r=<frame>`, edits one in place (a rectangle at `x=`,`y=`); no placement
  is created and the cursor does not move
- Frame timing control with the `z=<ms>` gap (`a=a,r=<frame>,z=<ms>` for an existing frame)
- Composition modes (`X=`): alpha blend (0) or overwrite (1)
- A new frame starts from frame `c=` or the background color `Y=`; `a=a,c=<frame>` shows a frame
- Animation state stored in `GraphicsStore`
- Playback controlled via `a=a` action

**Unicode Placeholders:**
- Virtual placements (`U=1`) create template images stored but not displayed
- The program prints the U+10EEEE placeholder cells itself; the terminal inserts none
- Metadata encoded in cell colors and combining characters:
  - Foreground RGB: image_id (lower 24 bits)
  - Underline RGB: placement_id (full 24 bits)
  - Diacritics (combining characters): row/column position and MSB of image_id
    - First diacritic: row (0-296)
    - Second diacritic: column (0-296)
    - Third diacritic: MSB of image_id (0-255, optional)
- Diacritics use special Unicode combining marks (297 different marks for values 0-296)
- Enables inline image display in text flow with inheritance optimization
- Frontend looks up virtual placement using encoded IDs
- See `crates/par-term-emu-core/src/graphics/placeholder.rs` for encoding/decoding implementation

**Chunked Transmission:**
- Large images split across multiple sequences
- `m=1` indicates more chunks follow
- Final chunk uses `m=0` (default)

**Query Response:**
```text
APC G i=<id>;OK ST
```

**Resource Limits:**
- A decoded image is at most 16,384 pixels on a side (`MAX_IMAGE_DIMENSION`) and 64 Mi pixels (`MAX_IMAGE_PIXELS`); the `max_width`, `max_height` and `max_pixels` fields of `GraphicsLimits` are not enforced
- Graphics count limited to prevent memory exhaustion
- Oldest graphics dropped when limit reached
- See `GraphicsLimits` in `crates/par-term-emu-core/src/graphics/mod.rs`

**Implementation Details:**
- RGBA pixel data stored with Arc for sharing
- Position tracked as (col, row) in terminal
- Scroll adjustments automatically applied
- Graphics scrolled off-screen moved to scrollback
- Dropped count tracked for debugging

---

## APC Sequences

APC (Application Program Command) sequences follow: `ESC _ ... ESC \`

**Implementation Note:** The vte 0.15 parser library drops APC payload bytes without invoking the `Perform` trait, so Kitty graphics APC sequences are intercepted by a byte-level pre-filter before the byte stream reaches the parser. The filter lives in `crates/par-term-emu-core/src/terminal/apc_filter.rs` and is driven by `filter_apc_and_advance()` in `crates/par-term-emu-core/src/terminal/mod.rs`.

### Kitty Graphics Protocol

See [Kitty Graphics Protocol](#kitty-graphics-protocol-apc-g) in the DCS Sequences section above.

**Sequence Format:**
```text
APC G <key>=<value>,<key>=<value>;<base64-data> ST
```

**Interception:**
- Only `ESC _ G ...` (Kitty TGP) sequences are intercepted and never reach vte
- Each completed payload is forwarded to `KittyParser::parse_chunk`; when the final chunk arrives (no `m=1`), `build_graphic` commits the result into `GraphicsStore`
- The pre-filter itself recognizes both ST terminators (`ESC \` and the 8-bit `0x9c`)
- All other APC sequences (e.g. `ESC _ X ...`) pass through unchanged and are silently swallowed by vte
- A payload that exceeds the 96 MiB wire cap (`MAX_KITTY_APC_BYTES`, SEC-116) is discarded whole

**Why This Filter?**
- The vte parser library does not expose APC payloads to `Perform`
- Kitty graphics protocol specifies APC format
- Intercepting the bytes lets Kitty compatibility work without modifying vte

**Affected Commands:**
- All Kitty graphics commands (`APC G ...`)

**Implementation:** `crates/par-term-emu-core/src/terminal/apc_filter.rs` (state machine), driven by `filter_apc_and_advance()` in `crates/par-term-emu-core/src/terminal/mod.rs`

---

## Character Handling

**Implementation:** VTE parser callbacks in `crates/par-term-emu-core/src/terminal/mod.rs` and character writing in `crates/par-term-emu-core/src/terminal/write.rs`

### Basic Characters

| Character | Hex | Name | Behavior |
|-----------|-----|------|----------|
| BS | 0x08 | Backspace | Move cursor left (stop at left margin) |
| HT | 0x09 | Tab | Move to next tab stop |
| LF | 0x0A | Line Feed | Move down (scroll at bottom), CR if LNM |
| CR | 0x0D | Carriage Return | Move to start of line (respects left margin) |
| Printable | 0x20-0x7E, 0x80+ | Text | Display character |

### Wide Character Support

**Implementation:** Character width detection and printing in `crates/par-term-emu-core/src/terminal/write.rs`, grapheme utilities in `crates/par-term-emu-core/src/grapheme.rs`

**Features:**
- Detects wide characters (East Asian Width property)
- Allocates 2 columns for wide characters (CJK, emoji)
- Uses spacer cells for wide character continuations
- Proper handling of wide characters at line boundaries
- Full grapheme cluster support for complex emoji sequences

**Width Detection:**
- Uses Unicode `EastAsianWidth` property
- Wide (W) and Fullwidth (F) characters occupy 2 cells
- Combining marks treated as width 0
- Special handling for emoji with modifiers and ZWJ sequences

### Grapheme Cluster Support

**Implementation:** `crates/par-term-emu-core/src/grapheme.rs`

The terminal provides comprehensive support for complex Unicode grapheme clusters:

**Variation Selectors:**
- U+FE0E (VS15) - Text style rendering
- U+FE0F (VS16) - Emoji style rendering
- Example: ⚠ (U+26A0) + U+FE0F = ⚠️ (colored emoji)

**Zero Width Joiner (ZWJ) Sequences:**
- U+200D combines multiple emoji into single glyphs
- In text such as Sinhala, Hindi, Bengali and Persian the joiner adds no column, and it joins no following emoji to a letter
- Examples:
  - 👨‍👩‍👧‍👦 = MAN + ZWJ + WOMAN + ZWJ + GIRL + ZWJ + BOY
  - 🏳️‍🌈 = WHITE FLAG + VS16 + ZWJ + RAINBOW
- Joined emoji are always rendered as wide (2 cells)

**Skin Tone Modifiers (Fitzpatrick):**
- U+1F3FB through U+1F3FF (5 skin tone levels)
- Applied to emoji that support skin tone variation
- Example: 👋🏽 = WAVING HAND + MEDIUM SKIN TONE
- Always rendered as wide (2 cells)

**Regional Indicator Symbols:**
- U+1F1E6 through U+1F1FF (26 indicators for A-Z)
- Used in pairs to form flag emoji
- Examples:
  - 🇺🇸 = U+1F1FA (🇺) + U+1F1F8 (🇸)
  - 🇬🇧 = U+1F1EC (🇬) + U+1F1E7 (🇧)
- Always rendered as wide (2 cells)

**Combining Marks:**
- Diacritics and accents (U+0300-U+036F)
- Combining marks for symbols (U+20D0-U+20FF)
- Hebrew and Arabic combining marks
- Width 0 (overlay on previous character)

**Grapheme Width Determination:**
- Regional indicator pairs: always 2 cells
- ZWJ sequences on an emoji base (U+2600-U+27BF, U+1F000-U+1FFFF): always 2 cells
- Emoji with skin tone modifiers: always 2 cells
- Emoji with variation selector U+FE0F: typically 2 cells
- Fallback to `unicode-width` crate for other cases

### Auto-Wrap Mode (DECAWM)

**Implementation:** Character printing and line wrapping logic in `crates/par-term-emu-core/src/terminal/write.rs`

**Behavior:**
- When enabled (default): Characters at right margin wrap to next line
- When disabled: Characters at right margin overwrite last column
- Delayed wrap: Wrap occurs when next character is written
- Wrap flag persists across cursor movements

### Insert Mode (IRM)

**Implementation:** Character insertion and replacement logic in `crates/par-term-emu-core/src/terminal/write.rs`

**Behavior:**
- When enabled: New characters shift existing characters right
- When disabled (default): New characters replace existing characters
- Shifted characters that exceed right margin are lost

### Tab Stops

**Implementation:**
- Tab handling in character printing (`crates/par-term-emu-core/src/terminal/write.rs`)
- HTS (Set Tab Stop) in `esc_dispatch_impl()` (`crates/par-term-emu-core/src/terminal/sequences/esc.rs`)
- TBC (Tab Clear), CHT (Forward Tab), CBT (Backward Tab) in `csi_dispatch_impl()` (`crates/par-term-emu-core/src/terminal/sequences/csi/mod.rs`)

**Behavior:**
- Default tab stops every 8 columns (columns 8, 16, 24, ...)
- HTS (`ESC H`) sets tab at current column
- TBC (`CSI g`) clears tab stops
  - `CSI 0 g` - Clear tab at current column
  - `CSI 3 g` - Clear all tab stops
- CHT (`CSI I`) advances n tab stops forward
- CBT (`CSI Z`) moves n tab stops backward

---

## Compatibility Matrix

### VT100 Compatibility

| Feature Category | Support | Notes |
|------------------|---------|-------|
| Cursor movement | ✅ Full | CUU, CUD, CUF, CUB, CUP, HVP |
| Erasing | ✅ Full | ED, EL |
| Scrolling | ✅ Full | IND, RI, NEL, DECSTBM |
| Tabs | ✅ Full | HT, HTS, TBC |
| SGR basic | ✅ Full | Bold, reverse, underline, etc. |
| Character sets | ✅ Full | G0/G1 designation (`ESC ( C` / `ESC ) C`), SO/SI shifting, DEC Special Graphics/ACS translation (`crates/par-term-emu-core/src/terminal/sequences/esc.rs`, `crates/par-term-emu-core/src/terminal/perform.rs`, `crates/par-term-emu-core/src/terminal/write.rs`) |
| Keypad modes | ⚠️ Partial | Mode switching only (key translation in host) |

### VT220 Compatibility

| Feature Category | Support | Notes |
|------------------|---------|-------|
| Line editing | ✅ Full | IL, DL, ICH, DCH, ECH |
| 8-bit controls | ❌ Not supported | C1 characters are ignored; use the 7-bit `ESC` forms |
| Soft fonts | ❌ Not implemented | DECDLD (rarely used) |
| DRCS | ❌ Not implemented | Downloadable character sets |

### VT420 Compatibility

| Feature Category | Support | Notes |
|------------------|---------|-------|
| Rectangle operations | ✅ Full | DECFRA, DECCRA, DECERA, DECSERA, DECCARA, DECRARA |
| Rectangle checksum | ✅ Full | DECRQCRA (request checksum) |
| Attribute change extent | ✅ Full | DECSACE selects stream or rectangle extent; rectangle is the default (VT420 powers on in stream) |
| Left/Right margins | ✅ Full | DECLRMM, DECSLRM |
| Character protection | ✅ Full | DECSCA (CSI ? Ps " q), SPA/EPA (ESC V/W), selective erase |

### VT520 Compatibility

| Feature Category | Support | Notes |
|------------------|---------|-------|
| Conformance level control | ✅ Full | DECSCL (set level), DA response varies by level |
| Bell volume control | ✅ Full | DECSWBV (warning bell), DECSMBV (margin bell) |
| Device Attributes | ✅ Full | Reports VT520 (id=65) by default |

### xterm Compatibility

| Feature Category | Support | Notes |
|------------------|---------|-------|
| 256-color | ✅ Full | SGR 38;5;n and 48;5;n |
| True color (24-bit) | ✅ Full | SGR 38;2;r;g;b and 48;2;r;g;b |
| Mouse tracking | ✅ Full | X10 (press-only), Normal, Button, Any modes |
| Mouse encoding | ✅ Full | Default, UTF-8, SGR, URXVT |
| Focus tracking | ✅ Full | Mode 1004 |
| Bracketed paste | ✅ Full | Mode 2004 |
| Alternate screen | ✅ Full | Modes 47, 1047, 1048, 1049 |
| Window ops | ⚠️ Partial | Size reporting and title stack only |
| Sixel graphics | ✅ Full | Full DCS Sixel with half-block fallback |

### Modern Protocol Support

| Protocol | Support | Implementation | Notes |
|----------|---------|----------------|-------|
| Kitty Keyboard | ✅ Full | `crates/par-term-emu-core/src/terminal/sequences/csi/mod.rs` | Flags, push/pop, query |
| Kitty Graphics | ✅ Full | `crates/par-term-emu-core/src/graphics/kitty/` | APC G protocol, animations, image reuse, Unicode placeholders |
| iTerm2 Inline Images | ✅ Full | `crates/par-term-emu-core/src/graphics/iterm.rs` | OSC 1337 File protocol |
| Synchronized Updates | ✅ Full | Mode 2026 | Flicker-free rendering |
| OSC 8 Hyperlinks | ✅ Full | `crates/par-term-emu-core/src/terminal/sequences/osc/mod.rs` | With deduplication |
| OSC 52 Clipboard | ✅ Full | `crates/par-term-emu-core/src/terminal/sequences/osc/mod.rs` | Read/write with security controls |
| OSC 133 Shell Integration | ✅ Full | `crates/par-term-emu-core/src/terminal/sequences/osc/mod.rs` | Prompt/command/output markers |
| OSC 7 Directory Tracking | ✅ Full | `crates/par-term-emu-core/src/terminal/sequences/osc/mod.rs` | Percent-decoded paths, username, hostname, session variable sync, CWD history |
| OSC 9;4 Progress Bar | ✅ Full | `crates/par-term-emu-core/src/terminal/sequences/osc/mod.rs`, `crates/par-term-emu-core/src/terminal/progress.rs` | ConEmu/Windows Terminal style progress |
| OSC 934 Named Progress | ✅ Full | `crates/par-term-emu-core/src/terminal/sequences/osc/mod.rs`, `crates/par-term-emu-core/src/terminal/progress.rs` | Multiple concurrent progress bars with unique IDs |
| OSC 1337 SetUserVar | ✅ Full | `crates/par-term-emu-core/src/terminal/sequences/osc/mod.rs` | Shell integration user variables, base64 decoding, change events |
| Underline styles | ✅ Full | `crates/par-term-emu-core/src/terminal/sequences/csi/mod.rs` | 6 different styles |
| Cell Borders | ⚠️ Experimental | `crates/par-term-emu-core/src/cell_borders/` | Draft protocol; off by default, drawn by the screenshot renderer only. See [Cell Borders (DCS 1 + b)](#cell-borders-dcs-1--b) |

### Unicode Support

| Feature | Support | Implementation | Notes |
|---------|---------|----------------|-------|
| Wide characters (CJK) | ✅ Full | `crates/par-term-emu-core/src/terminal/write.rs` | 2-cell width detection |
| Emoji (base) | ✅ Full | `crates/par-term-emu-core/src/grapheme.rs` | Width detection via unicode-width |
| Variation selectors | ✅ Full | `crates/par-term-emu-core/src/grapheme.rs` | U+FE0E (text), U+FE0F (emoji) |
| ZWJ sequences | ✅ Full | `crates/par-term-emu-core/src/grapheme.rs` | Family emoji, flag combinations |
| Skin tone modifiers | ✅ Full | `crates/par-term-emu-core/src/grapheme.rs` | Fitzpatrick types 1-5 |
| Regional indicators | ✅ Full | `crates/par-term-emu-core/src/grapheme.rs` | Flag emoji (pair detection) |
| Combining marks | ✅ Full | `crates/par-term-emu-core/src/grapheme.rs` | Diacritics, accents (width 0) |
| Grapheme clusters | ✅ Full | `crates/par-term-emu-core/src/grapheme.rs` | Complex emoji rendering |

### Graphics Protocol Support

| Protocol | Format | Implementation | Features |
|----------|--------|----------------|----------|
| Sixel | DCS q | `crates/par-term-emu-core/src/sixel.rs`, `crates/par-term-emu-core/src/graphics/mod.rs` | Palette, repeat, raster attributes |
| Kitty Graphics | APC G | `crates/par-term-emu-core/src/graphics/kitty/` | Animations, image reuse, Unicode placeholders |
| iTerm2 Inline | OSC 1337 | `crates/par-term-emu-core/src/graphics/iterm.rs` | PNG, JPEG, GIF, dimension control |

**Unified Architecture:**
- All protocols normalized to RGBA pixel data
- Stored in `GraphicsStore` with position tracking
- Automatic scroll adjustment and scrollback support
- Resource limits prevent memory exhaustion
- Arc-based pixel sharing for Kitty image reuse

---

## Known Limitations

### Not Implemented

1. **Soft Fonts (DECDLD)**
   - Downloadable character sets
   - **Reason:** Complex, rarely used
   - **Impact:** Very low (almost never used)

2. **Most XTWINOPS Operations**
   - Window resize, minimize, raise, etc.
   - **Reason:** Headless library core has no window to act on
   - **Implemented:** Report queries (11, 13, 14, 16, 18, 19) and title stack (22, 23); manipulation ops accepted as no-ops
   - **Impact:** Low (a library core has no window anyway)

### Implementation Notes: `CSI q` Forms

`CSI q` is overloaded by intermediate bytes (`crates/par-term-emu-core/src/terminal/sequences/csi/report.rs`):

- `CSI Ps SP q` — DECSCUSR (cursor style)
- `CSI Ps " q` — DECSCA (character protection)
- `CSI > q` / `CSI ? > 0 q` — XTVERSION; replies `DCS > | par-term(version) ST`
- Bare `CSI q` (no intermediate, not private) — consumed with no reply

### Implementation Notes

#### Parameter 0 Handling

All cursor movement and editing sequences correctly treat parameter 0 as 1 per VT specification:
- Cursor movement: CUU, CUD, CUF, CUB, CNL, CPL, CHA, VPA
- Editing: IL, DL, ICH, DCH, ECH
- Scrolling: SU, SD
- Tabs: CHT, CBT

**VT Spec Compliance:** When a sequence expects a count parameter and receives 0 or no parameter, it defaults to 1.

#### Origin Mode

Origin mode (DECOM) affects:
- **CUP/HVP:** Cursor positioning relative to scroll region
- **Cursor queries (DSR 6):** Position reported relative to scroll region
- **Home position:** (0,0) in absolute mode, (scroll_region_top, 0) in origin mode

#### Scroll Regions

**Top/Bottom (DECSTBM):**
- Affects: IND, RI, LF (at boundaries), IL, DL, SU, SD
- Default: Entire screen (rows 0 to rows-1)

**Left/Right (DECSLRM):**
- Requires DECLRMM mode enabled
- Affects: Cursor wrapping, line editing (ICH, DCH)
- Default: Entire width (columns 0 to cols-1)

#### Alternate Screen

- **No scrollback:** Scrollback buffer disabled in alternate screen
- **Separate cursor:** Cursor position independent from primary screen
- **Mode variants:**
  - Mode 47: ✅ Alternate screen, contents preserved on both switches
  - Mode 1047: ✅ Alternate screen, cleared on entry and on exit
  - Mode 1048: ✅ Cursor save/restore only (DECSC/DECRC), no screen switch
  - Mode 1049: ✅ Alternate screen + cursor save/restore

---

## Testing and Validation

### VT Test Suites

The implementation is tested with:
- Manual VT sequence testing
- Python integration tests (`tests/test_terminal.py`)
- TUI application testing (Textual integration)

### Recommended Test Applications

To validate VT compatibility, test with:
- `vttest` - Comprehensive VT100/VT220/VT420 test suite
- `vim` - Cursor movement, alternate screen, mouse
- `less` - Alternate screen, scrolling
- `tmux` - Complex scrolling regions, alternate screen
- `htop` - Mouse tracking, color, updates
- `emacs -nw` - Full terminal capabilities

### Known Working Applications

- Vim/Neovim
- Emacs
- Less/More
- Tmux/Screen
- Top/Htop
- SSH/SCP
- Git (interactive rebase, diff, log)
- Midnight Commander
- Ranger file manager
- Python REPL with readline

---

## References

### Specifications

- [ECMA-48 (Fifth Edition)](https://ecma-international.org/publications-and-standards/standards/ecma-48/) - Control Functions for Coded Character Sets
- [DEC VT100 User Manual](https://vt100.net/docs/vt100-ug/) - Original VT100 documentation
- [DEC VT220 Programmer Reference](https://vt100.net/docs/vt220-rm/) - VT220 specifications
- [DEC VT420 Programmer Reference](https://vt100.net/docs/vt420-ug/) - VT420 features
- [xterm Control Sequences](https://invisible-island.net/xterm/ctlseqs/ctlseqs.html) - Comprehensive xterm sequence reference

### Modern Extensions

- [Kitty Keyboard Protocol](https://sw.kovidgoyal.net/kitty/keyboard-protocol/) - Enhanced keyboard event reporting
- [Kitty Graphics Protocol](https://sw.kovidgoyal.net/kitty/graphics-protocol/) - APC-based graphics with animations and image reuse
- [Kitty Unicode Placeholders](https://sw.kovidgoyal.net/kitty/graphics-protocol/#unicode-placeholders) - Virtual placement with U+10EEEE
- [iTerm2 Inline Images](https://iterm2.com/documentation-images.html) - OSC 1337 inline image protocol
- [Synchronized Updates](https://gist.github.com/christianparpart/d8a62cc1ab659194337d73e399004036) - DEC mode 2026
- [OSC 8 Hyperlinks](https://gist.github.com/egmontkob/eb114294efbcd5adb1944c9f3cb5feda) - Terminal hyperlink standard
- [OSC 9;4 Progress Bar](https://conemu.github.io/en/AnsiEscapeCodes.html#ConEmu_specific_OSC) - ConEmu/Windows Terminal progress reporting
- [Sixel Graphics](https://vt100.net/docs/vt3xx-gp/chapter14.html) - DEC Sixel specification
- [OSC 52 Clipboard](https://chromium.googlesource.com/apps/libapps/+/HEAD/nassh/doc/FAQ.md#Is-OSC-52-aka-clipboard-operations_supported) - Clipboard manipulation protocol
- [Unicode Standard](https://www.unicode.org/versions/latest/) - Unicode character properties and emoji specifications

### Implementation References

- [VTE Crate](https://docs.rs/vte/) - ANSI/VT parser library
- [PyO3](https://pyo3.rs/) - Rust-Python bindings
- [image crate](https://docs.rs/image/) - Image decoding (PNG, JPEG, GIF)
- [unicode-width crate](https://docs.rs/unicode-width/) - Unicode character width detection
- par-term-emu-core-rust source:
  - Terminal core: `crates/par-term-emu-core/src/terminal/mod.rs`
  - Sequence handlers: `crates/par-term-emu-core/src/terminal/sequences/` (`csi`, `esc.rs`, `osc`, `dcs` module directories)
  - Character writing: `crates/par-term-emu-core/src/terminal/write.rs`
  - Screen buffer: `crates/par-term-emu-core/src/grid/mod.rs`
  - Graphics:
    - Unified store: `crates/par-term-emu-core/src/graphics/mod.rs`
    - Terminal integration: `crates/par-term-emu-core/src/terminal/graphics.rs`
    - Sixel parser: `crates/par-term-emu-core/src/sixel.rs`
    - Kitty protocol: `crates/par-term-emu-core/src/graphics/kitty/`
    - iTerm2 protocol: `crates/par-term-emu-core/src/graphics/iterm.rs`
    - Animation support: `crates/par-term-emu-core/src/graphics/animation.rs`
    - Unicode placeholders: `crates/par-term-emu-core/src/graphics/placeholder.rs`
    - Session serialization: `crates/par-term-emu-core/src/graphics/serialization.rs`
  - Unicode support:
    - Grapheme utilities: `crates/par-term-emu-core/src/grapheme.rs`
  - Conformance levels: `crates/par-term-emu-core/src/conformance_level.rs`
  - Progress bar support: `crates/par-term-emu-core/src/terminal/progress.rs`
  - Python bindings: `src/python_bindings/`

---

## See Also

- [ADVANCED_FEATURES.md](ADVANCED_FEATURES.md) - Advanced features guide (OSC 52, OSC 133, Sixel, etc.)
- [ARCHITECTURE.md](ARCHITECTURE.md) - System architecture and design
- [README.md](../README.md) - Project overview and API documentation
- [DOCUMENTATION_STYLE_GUIDE.md](DOCUMENTATION_STYLE_GUIDE.md) - Documentation standards
