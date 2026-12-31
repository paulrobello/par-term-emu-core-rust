# VT Sequences Reference

**Quick reference guide for supported ANSI/VT escape sequences.**

This is a concise lookup table of supported sequences. For detailed behavior, implementation notes, compatibility matrices, and edge cases, see [VT_TECHNICAL_REFERENCE.md](VT_TECHNICAL_REFERENCE.md).

**Compatibility Level:** VT100/VT220/VT320/VT420/VT520 + xterm extensions + modern protocols (Kitty keyboard, Kitty graphics, Sixel, iTerm2 images, OSC 8 hyperlinks, OSC 133 shell integration)

## Table of Contents

- [Cursor Movement](#cursor-movement)
- [Display Control](#display-control)
- [Line/Character Editing](#linecharacter-editing)
- [Rectangle Operations](#rectangle-operations)
- [Scrolling](#scrolling)
- [Colors and Attributes](#colors-and-attributes)
- [Tab Stops](#tab-stops)
- [Character Sets](#character-sets)
- [Terminal Modes](#terminal-modes)
- [Mouse Support](#mouse-support)
- [Advanced Features](#advanced-features)
- [Kitty Keyboard Protocol](#kitty-keyboard-protocol)
- [Device Queries](#device-queries)
- [OSC Sequences](#osc-sequences)
- [DCS Sequences](#dcs-sequences)
- [APC Sequences](#apc-sequences)
- [Control Characters](#control-characters)
- [Reset Sequences](#reset-sequences)

## Cursor Movement

VT100 cursor movement sequences.

- `CSI <n> A` - Cursor up n lines (CUU)
- `CSI <n> B` - Cursor down n lines (CUD)
- `CSI <n> C` - Cursor forward n columns (CUF)
- `CSI <n> D` - Cursor back n columns (CUB)
- `CSI <n> E` - Cursor next line (CNL)
- `CSI <n> F` - Cursor previous line (CPL)
- `CSI <n> G` - Cursor horizontal absolute (CHA)
- `CSI <n> \`` - Horizontal position absolute (HPA, alias for CHA)
- `CSI <row> ; <col> H` - Cursor position (CUP)
- `CSI <row> ; <col> f` - Cursor position (HVP - alternative)
- `CSI <n> d` - Line position absolute (VPA)
- `CSI <n> a` - Horizontal position relative (HPR, moves as CUF does)
- `CSI <n> e` - Vertical position relative (VPR, moves as CUD does)
- `CSI s` - Save cursor position (ANSI.SYS/SCOSC)
- `CSI u` - Restore cursor position (ANSI.SYS/SCORC)
- `ESC 7` - Save cursor (DECSC)
- `ESC 8` - Restore cursor (DECRC)

> **Note:** `CSI s` and `CSI u` have dual purposes depending on context. `CSI s` with parameters and DECLRMM mode enabled sets left/right margins (DECSLRM). `CSI Ps SP u` — with a space intermediate byte, distinct from bare `CSI u` — sets margin bell volume (DECSMBV); see the VT520 features list below.

## Display Control

VT100 screen clearing and erasing sequences.

### Erase in Display (ED)

`CSI <n> J`

- `n=0` - Clear from cursor to end
- `n=1` - Clear from beginning to cursor
- `n=2` - Clear entire screen. The images on the screen are removed; the scrollback stays, with its images
- `n=3` - Clear the scrollback and the images in it, as xterm and tmux do. The screen, the images on it and the cursor stay. An image cut by the top of the screen keeps the part showing. Zones, command output rows and bookmarks on the screen move with the restarted row numbers, and those in the scrollback are dropped. On the alternate screen it changes nothing on either screen. `CSI ? 3 J` (DECSED 3) is the same

`n=0` and `n=1` (and DECSED 0 and 1) also remove the Sixel and iTerm2 images of the screen in use whose cells all lie in the erased range. Kitty images, images only partly in the range, the scrollback and the other screen stay. Two limits: text written over an image, EL and ECH do not cut it (xterm does), and a terminal that mirrors images from a stream labels every one of them as iTerm2, so there a Kitty image is removed too.

### Erase in Line (EL)

`CSI <n> K`

- `n=0` - Clear from cursor to end of line; also clears the row's wrapped flag and the pending wrap (xterm `ClearRight` parity)
- `n=1` - Clear from beginning of line to cursor
- `n=2` - Clear entire line; clears the pending wrap (xterm `ClearLine` parity)

### Screen Alignment Pattern (DECALN)

`ESC # 8` - Fill the screen with `E`, reset the margins and home the cursor

## Line/Character Editing

VT220 insert/delete operations.

- `CSI <n> L` - Insert n blank lines (IL)
- `CSI <n> M` - Delete n lines (DL)
- `CSI <n> @` - Insert n blank characters (ICH)
- `CSI <n> P` - Delete n characters (DCH)
- `CSI <n> X` - Erase n characters (ECH)
- `CSI <n> b` - Repeat the preceding graphic character n times (REP). One sequence writes at most one screenful of cells (columns x rows), so a wide character repeats half as many times; larger counts are cut to that. The REP sequences of one read share a budget of four screenfuls; past it, each writes at most one row. Only the last code point repeats, and one that joins the cell before it (a combining mark, a skin tone) repeats nothing

## Rectangle Operations

VT420 advanced text editing operations that work on rectangular regions of the screen. All coordinates are 1-indexed.

- `CSI Pc ; Pt ; Pl ; Pb ; Pr $ x` - DECFRA: Fill rectangle with character `Pc`
- `CSI Pts ; Pls ; Pbs ; Prs ; Pps ; Ptd ; Pld ; Ppd $ v` - DECCRA: Copy rectangular region
- `CSI Pt ; Pl ; Pb ; Pr $ {` - DECSERA: Selective erase (respects protection)
- `CSI Pt ; Pl ; Pb ; Pr $ z` - DECERA: Unconditional erase (ignores protection)
- `CSI Pt ; Pl ; Pb ; Pr ; Ps $ r` - DECCARA: Change attributes in rectangle
- `CSI Pt ; Pl ; Pb ; Pr ; Ps $ t` - DECRARA: Reverse attributes in rectangle
- `CSI Ps * x` - DECSACE: Select attribute change extent for DECCARA/DECRARA (`0`/`1` = stream, `2` = rectangle; see note)
- `CSI Pi ; Pg ; Pt ; Pl ; Pb ; Pr * y` - DECRQCRA: Request rectangle checksum

> An omitted, empty or `0` `Pb` means the last line, and an omitted, empty or
> `0` `Pr` the last column.

> DECSACE note: the terminal starts in rectangle extent (preserving the
> pre-DECSACE behavior); VT420 powers on in stream mode. DECSTR/RIS restore
> rectangle.

> See [VT_TECHNICAL_REFERENCE.md#rectangle-operations](VT_TECHNICAL_REFERENCE.md#rectangle-operations-vt420) for detailed parameter descriptions and behavior.

## Scrolling

VT100/VT220 scrolling operations.

### CSI Scrolling Commands

- `CSI <n> S` - Scroll up n lines (SU)
- `CSI <n> T` - Scroll down n lines (SD)
- `CSI <top> ; <bottom> r` - Set scrolling region (DECSTBM)

### ESC Scrolling Commands

- `ESC M` - Reverse index (RI) - Move cursor up one line, scroll down if at top of scroll region
- `ESC D` - Index (IND) - Move cursor down one line, scroll up if at bottom of scroll region
- `ESC E` - Next line (NEL) - Move to first column of next line, scroll if at bottom

## Colors and Attributes

VT100/ECMA-48 text styling sequences.

### Basic Attributes

- `CSI 0 m` - Reset all attributes (SGR 0)
- `CSI 1 m` - Bold
- `CSI 2 m` - Dim
- `CSI 3 m` - Italic
- `CSI 4 m` - Underline (basic, defaults to straight)
- `CSI 5 m` - Blink
- `CSI 7 m` - Reverse
- `CSI 8 m` - Hidden
- `CSI 9 m` - Strikethrough
- `CSI 21 m` - Double underline
- `CSI 53 m` - Overline
- `CSI 55 m` - Not overlined

### Underline Styles

- `CSI 4 : 0 m` - No underline (explicit)
- `CSI 4 : 1 m` - Straight underline (default)
- `CSI 4 : 2 m` - Double underline
- `CSI 4 : 3 m` - Curly underline (spell check, errors)
- `CSI 4 : 4 m` - Dotted underline
- `CSI 4 : 5 m` - Dashed underline

### Attribute Reset

- `CSI 22 m` - Normal intensity (not bold or dim)
- `CSI 23 m` - Not italic
- `CSI 24 m` - Not underlined
- `CSI 25 m` - Not blinking
- `CSI 27 m` - Not reversed
- `CSI 28 m` - Not hidden
- `CSI 29 m` - Not strikethrough

### Basic Colors

- `CSI 30-37 m` - Foreground colors (black, red, green, yellow, blue, magenta, cyan, white)
- `CSI 40-47 m` - Background colors
- `CSI 90-97 m` - Bright foreground colors (aixterm)
- `CSI 100-107 m` - Bright background colors (aixterm)

### Extended Colors

- `CSI 38 ; 5 ; <n> m` - 256-color foreground (0-255)
- `CSI 48 ; 5 ; <n> m` - 256-color background (0-255)
- `CSI 38 ; 2 ; <r> ; <g> ; <b> m` - RGB/true color foreground
- `CSI 48 ; 2 ; <r> ; <g> ; <b> m` - RGB/true color background
- `CSI 58 ; 2 ; <r> ; <g> ; <b> m` - RGB underline color
- `CSI 58 ; 5 ; <n> m` - 256-color underline color
- `CSI 59 m` - Reset underline color (use foreground)

### Default Colors

- `CSI 39 m` - Default foreground color
- `CSI 49 m` - Default background color

### modifyOtherKeys (xterm)

- `CSI > 4 ; n m` - Set modifyOtherKeys mode (n: 0=off, 1=partial, 2=full; values above 2 clamp to 2)
- `CSI ? 4 m` - Query modifyOtherKeys - Response: `CSI > 4 ; n m`

### Color Palette Stack (xterm extension)

XTPUSHCOLORS/XTPOPCOLORS save and restore the dynamic colors (OSC 10/11/12) plus the ANSI palette (OSC 4) on a 10-deep stack.

- `CSI # P` - XTPUSHCOLORS - Push current colors onto the stack (ignored when the stack is full)
- `CSI # Q` - XTPOPCOLORS - Pop the top entry and restore its colors (no-op when empty)
- `CSI # R` - XTREPORTCOLORS - Report stack state - Response: `CSI ? <used> ; <last> # Q` (`used` = current depth, `last` = high-water mark)

Parameterized forms: `CSI Pi # P` stores the current colors into stack slot Pi (1-10, growing the stack — padded with current-color snapshots — when the slot is beyond the current depth) and `CSI Pi # Q` restores slot Pi without popping. `Pi` 0 or omitted keeps the push/pop semantics. RIS and DECSTR clear the stack.

## Tab Stops

VT100 tab stop management.

- `ESC H` - Set tab stop at current column (HTS)
- `CSI <n> g` - Tab clear (TBC)
  - `n=0` - Clear tab at current column
  - `n=3` - Clear all tabs
- `CSI <n> I` - Cursor forward tabulation (CHT)
- `CSI <n> Z` - Cursor backward tabulation (CBT)

## Character Sets

VT100/VT220 character set designation and shifting (SCS). Two slots (G0, G1); the active slot's charset is applied when writing printable characters.

**Designation (SCS):**

- `ESC ( 0` - Designate G0 = DEC Special Graphics (Line Drawing)
- `ESC ( B` - Designate G0 = US ASCII (default)
- `ESC ) 0` - Designate G1 = DEC Special Graphics (Line Drawing)
- `ESC ) B` - Designate G1 = US ASCII (default)

**Shifting:**

- `SO` (0x0E) - Make G1 the active charset
- `SI` (0x0F) - Make G0 the active charset

**Supported charsets:** US ASCII and DEC Special Graphics (Line Drawing) only. Other VT220 national character sets are not implemented.

**DEC Special Graphics / ACS:** when the active charset is DEC Line Drawing, printable ASCII characters map to line-drawing glyphs (e.g. `q` → `─`, `x` → `│`, `j` → `┘`, `l` → `┌`, `k` → `┐`, `m` → `└`, `t` → `├`, `u` → `┤`, `n` → `┼`, `v` → `┴`, `w` → `┬`, `` ` `` → `◆`, `a` → `▒`, `b` `c` `d` `e` `h` `i` → the control pictures `␉` `␌` `␍` `␊` `␤` `␋`, `y` → `≤`, `z` → `≥`, `{` → `π`, `|` → `≠`, `}` → `£`, `~` → `·`). Control characters pass through unchanged. The translation is applied in `crates/par-term-emu-core/src/terminal/write.rs`; designation is handled in `crates/par-term-emu-core/src/terminal/sequences/esc.rs` and SO/SI in `crates/par-term-emu-core/src/terminal/perform.rs`.

```python
term.process_str("\x1b(0")  # G0 = DEC Line Drawing
term.process_str("lqk\n")  # renders ┌─┐
term.process_str("\x1b(B")  # G0 = ASCII again
```

## Terminal Modes

DEC Private Mode sequences.

### Mode Setting

- `CSI ? <n> h` - Set mode
- `CSI ? <n> l` - Reset mode
- `ESC =` - Application keypad mode (DECPAM)
- `ESC >` - Numeric keypad mode (DECPNM)

### Common Modes

- `?1` - Application cursor keys (DECCKM)
- `?6` - Origin mode (DECOM)
- `?7` - Auto wrap mode (DECAWM)
- `?25` - Show/hide cursor (DECTCEM)
- `?69` - Enable left/right margins (DECLRMM)
- `?47` - Use alternate screen (no clear, no cursor save)
- `?1047` - Use alternate screen, cleared on entry and exit
- Modes 47 and 1047 keep one cursor for both screens: switching leaves it where it is
- `?1048` - Save/restore cursor (like DECSC/DECRC)
- `?1049` - Save cursor as in DECSC and use alternate screen; DECRST restores as in DECRC (the primary screen's slot; each screen has its own for ESC 7/ESC 8)

### Standard Modes

- `4` - Insert mode (IRM)
- `20` - Line feed/new line mode (LNM)

## Mouse Support

xterm mouse tracking modes and encodings.

### Tracking Modes

- `CSI ? 9 h/l` - X10 mouse tracking (press-only: no release, motion, or modifier reports)
- `CSI ? 1000 h/l` - Normal mouse tracking
- `CSI ? 1002 h/l` - Button event mouse tracking
- `CSI ? 1003 h/l` - Any event mouse tracking

### Encoding Modes

- `CSI ? 1005 h/l` - UTF-8 mouse encoding
- `CSI ? 1006 h/l` - SGR mouse encoding
- `CSI ? 1015 h/l` - URXVT mouse encoding

## Advanced Features

Modern terminal features and VT520 extensions.

**Modern protocols:**
- `CSI ? 1004 h/l` - Focus tracking (send CSI I/O on focus in/out)
- `CSI ? 2004 h/l` - Bracketed paste mode (wrap pasted text)
- `CSI ? 2026 h/l` - Synchronized updates (flicker-free rendering). Output after `h` is held until `l` or RIS, including output in the same read. A held update is shown early once it passes 2 MiB, or once it is over 1 s old. A PTY session releases it by timer and when output ends. A terminal fed bytes directly checks the age when the next output arrives. The exception: attached clients and stream viewers see text held behind a half-sent character, image or title only when more output arrives or the program ends.
- `CSI ? 2032 h/l` - Drop-target reporting: while set, a tracking host reports each file dropped onto the program's pane as `CSI ? 2032 ; col ; row n` (1-based pane-grid cell) ahead of its normal drop handling
- `CSI ? 80 h/l` - Sixel display mode, DECSDM (set: paint at home position, no scrolling; reset: paint at the cursor)
- `DCS 1 + b cell-border;...  ST` - Cell borders, draft protocol (off by default; see [DCS Sequences](#dcs-sequences))

**VT520 features:**
- `CSI Ps SP u` - Set Margin-Bell Volume (DECSMBV, Ps = 0-8)
- `CSI Ps SP t` - Set Warning-Bell Volume (DECSWBV, Ps = 0-8)
- `CSI Pl ; Pc " p` - Set Conformance Level (DECSCL, Pl = 61-65 for VT100-VT520, Pc is ignored; 8-bit C1 controls are not supported)

**Character protection:**
- `ESC V` / `ESC W` - Start/End Protected Area (SPA/EPA)
- `CSI Ps " q` - Select Character Protection Attribute (DECSCA, Ps: 0/2=unprotected, 1=protected)
- `CSI ? Ps J` / `CSI ? Ps K` - Selective erase in display / line (DECSED / DECSEL, Ps as for ED / EL; erases only unprotected cells)

> See [VT_TECHNICAL_REFERENCE.md#modern-extensions](VT_TECHNICAL_REFERENCE.md#modern-extensions) for detailed behavior and VT520 conformance level effects.

## Kitty Keyboard Protocol

Progressive enhancement for keyboard handling with flags for disambiguation and event reporting.

- `CSI = flags ; mode u` - Set keyboard protocol (mode: 1=set/replace, 2=add/OR, 3=report)
  - Flags (bitmask): 1=disambiguate, 2=report events, 4=alt keys, 8=all keys, 16=text
- `CSI ? u` - Query current flags - Response: `CSI ? flags u`
- `CSI > flags u` - Push current flags and set new. Each screen has its own flags and a stack of 4096 entries (a further push drops the oldest); leaving the alternate screen drops its flags and brings back the main screen's
- `CSI < count u` - Pop flags from stack; a pop that finds the stack empty resets all flags to 0

> See [VT_TECHNICAL_REFERENCE.md#kitty-keyboard-protocol](VT_TECHNICAL_REFERENCE.md#kitty-keyboard-protocol) for detailed flag behavior and screen buffer handling.

## Device Queries

VT100/VT220 device information requests.

- `CSI 5 n` - Device Status Report (DSR) - Response: `CSI 0 n` (ready)
- `CSI 6 n` - Cursor Position Report (CPR) - Response: `CSI row ; col R` (1-indexed; the row is scroll-region-relative when DECOM is set)
- `CSI ? 6 n` - DECXCPR - Response: `CSI ? row ; col ; page R` (page 1; scroll-region-relative row under DECOM)
- `CSI c` / `CSI 0 c` - Primary Device Attributes - Response: `CSI ? id ; features c`
- `CSI > c` - Secondary Device Attributes - Response: `CSI > 82 ; 10000 ; 0 c`
- `CSI > q` - XTVERSION - Response: DCS with version info
- `CSI ? mode $ p` - DEC Private Mode Request (DECRQM) - Response: `CSI ? mode ; state $ y`
- `CSI 0 x` / `CSI 1 x` - Terminal Parameters (DECREQTPARM) - Response: `CSI sol ; 1 ; 1 ; 120 ; 120 ; 1 ; 0 x`
- `CSI 11 t` - Report window state (XTWINOPS) - Response: `CSI 1 t` (non-iconified; `CSI 2 t` if the host last set iconified via `set_window_iconified`, non-iconified by default)
- `CSI 13 t` / `CSI 13 ; 2 t` - Report window position (XTWINOPS) - Response: `CSI 3 ; 0 ; 0 t`
- `CSI 14 t` - Report pixel size - Response: `CSI 4 ; height ; width t`
- `CSI 16 t` - Report cell size in pixels - Response: `CSI 6 ; height ; width t`
- `CSI 18 t` - Report text size - Response: `CSI 8 ; rows ; cols t`
- `CSI 19 t` - Report screen size in characters (XTWINOPS) - Response: `CSI 9 ; rows ; cols t`
- `CSI 22 t` - Save window title to stack
- `CSI 23 t` - Restore window title from stack; raises `title_changed` when the title differs. The stack holds 10 titles
- `CSI 1/2/3/4/5/6/9/10 t` - Window manipulation (deiconify/iconify/move/resize/raise/lower/maximize/fullscreen) - no-op; a headless/library terminal core has no window to act on
- `CSI Ps t` (Ps >= 24) - DECSLPP resize to Ps lines - no-op

### Cursor Style (DECSCUSR)

- `CSI 0 SP q` / `CSI 1 SP q` - Blinking block (default)
- `CSI 2 SP q` - Steady block
- `CSI 3 SP q` - Blinking underline
- `CSI 4 SP q` - Steady underline
- `CSI 5 SP q` - Blinking bar
- `CSI 6 SP q` - Steady bar

### Left/Right Margins (DECSLRM)

- `CSI Pl ; Pr s` - Set left/right margins (requires DECLRMM mode ?69 enabled)

> See [VT_TECHNICAL_REFERENCE.md#device-queries](VT_TECHNICAL_REFERENCE.md#device-queries) for detailed response formats and parameter meanings.

## OSC Sequences

Operating System Command sequences for advanced features (format: `OSC Ps ; Pt ST` where ST = ESC\ or BEL).

### Window Title and Directory

- `OSC 0;title ST` - Set window and icon title
- `OSC 2;title ST` - Set window title only
- `OSC 21;title ST` - Push title to stack (or `OSC 21 ST` to push current title). The stack holds 10 titles; a further push drops the oldest
- `OSC 23 ST` - Pop window/icon title from stack
- `OSC 22;shape ST` - Pointer shape (kitty/ghostty/iTerm2 meaning — NOT xterm's stack pop): adopt `shape` (`ew-resize`, `text`, …); `OSC 22 ST` or an empty shape resets to the terminal's own pointer; surfaces as the `pointer_shape_changed` event
- `OSC 7;file://[user@]host[:port]/path ST` - Set current working directory (percent-decoded; strips query/fragment; `localhost` is treated as None)

### Hyperlinks and Clipboard

- `OSC 8;;url ST text OSC 8;;ST` - Hyperlinks (iTerm2/VTE compatible)
- `OSC 52;c;data ST` - Clipboard operations (base64-encoded)
  - `data` = base64 text to copy
  - `?` = query clipboard (requires `set_allow_clipboard_read(true)`)

### Shell Integration (OSC 133)

iTerm2/VSCode compatible shell integration markers:

- `OSC 133;A ST` - Prompt start
- `OSC 133;B ST` - Command start
- `OSC 133;C ST` - Command executed. The text after `C;` is the command,
  semicolons included, up to the parser's limit of 16 OSC parameters (the rest
  is lost). If the text is semantic-prompt options, only `cmdline_url=`
  (percent-encoded) and `cmdline=` name a command and the known options are
  ignored. Empty text clears the stored
  command. A command longer than 4096 bytes is cut there, at a character
  boundary, after any `cmdline_url=` decoding
- `OSC 133;D;exit_code ST` - Command finished

### Color Operations

**Palette (ANSI colors 0-15):**
- `OSC 4;index;colorspec[;index;colorspec...] ST` - Set palette entries 0-255; any number of pairs, a bad one is skipped. Entries from 16 up are not rendered by the core, only replayed to viewers; `par-mux attach` render mode paints the entries a program sets, from 16 up too (formats: `rgb:RR/GG/BB` or `#RRGGBB`)
- `OSC 104 ST` - Reset all palette colors to the host's configured ones
- `OSC 104;index[;index...] ST` - Reset the named palette colors to the host's configured ones

**Default colors:**
- `OSC 10;? ST` / `OSC 10;colorspec ST` / `OSC 110 ST` - Query/set/reset foreground
- `OSC 11;? ST` / `OSC 11;colorspec ST` / `OSC 111 ST` - Query/set/reset background
- `OSC 12;? ST` / `OSC 12;colorspec ST` / `OSC 112 ST` - Query/set/reset cursor

`OSC 110`, `111` and `112` restore the color the host application configured (`set_default_fg`, `set_default_bg`, `set_cursor_color`), or the built-in color when it configured none.

### Notifications

- `OSC 9;message ST` - Simple notification (iTerm2/ConEmu style)
- `OSC 777;notify;title;message ST` - Structured notification (urxvt style)
- `OSC 99;metadata;payload ST` - Kitty desktop notification (see below)

### Kitty Desktop Notifications (OSC 99)

`OSC 99 ; <metadata> ; <payload> ST`

`<metadata>` is zero or more colon-separated `key=value` pairs:
- `i=ID` - notification id; shared ids group/update chunks
- `d=0/1` - done: `0` = more chunks follow, `1` = last chunk (default `1`)
- `p=title/body` - payload type (default `title`). Other types are ignored: `?`, `close` and `alive` do nothing, the payload of `icon`, `buttons` or an unknown type is dropped while the rest of the message applies, and a notification with no title and no body is not shown
- `e=0/1` - encoding: `0` raw (default), `1` base64
- `u=0/1/2` - urgency: `0` low, `1` normal (default), `2` critical
- `a=action,action` - comma-separated actions (e.g. `focus,report,close`)

Unknown keys are ignored for forward compatibility. Multi-chunk payloads sharing an `i=` id accumulate until a chunk with `d=1` completes them. Complements the `OSC 9`/`OSC 777` notifications above.

### Progress Bar (OSC 9;4)

ConEmu/Windows Terminal style progress indicator:

- `OSC 9;4;0 ST` - Hide progress bar
- `OSC 9;4;1;N ST` - Normal progress at N% (0-100)
- `OSC 9;4;2;N ST` - Error progress at N%
- `OSC 9;4;3 ST` - Indeterminate/busy indicator
- `OSC 9;4;4;N ST` - Warning/paused progress at N%

Implementation notes: [OSC 9;4 implementation guide](research/OSC-9-4-PROGRESS-BAR-IMPLEMENTATION.md) (dated research, 2026-02-09).

### Named Progress Bars (OSC 934)

Multiple concurrent progress bars with IDs and labels:

- `OSC 934;set;ID;percent=N;label=TEXT;state=STATE ST` - Create/update a progress bar
- `OSC 934;remove;ID ST` - Remove a specific progress bar
- `OSC 934;remove_all ST` - Remove all progress bars

Parameters for `set`:
- `percent=N` - progress percentage (0-100, clamped)
- `label=TEXT` - descriptive label
- `state=STATE` - one of: `normal`, `indeterminate`, `warning`, `error`, `hidden`

### iTerm2 Inline Images and File Transfer

- `OSC 1337;File=name=<b64>;size=<bytes>;inline=1:<base64 data> ST` - Inline image display
- `OSC 1337;File=name=<b64>;size=<bytes>;inline=0:<base64 data> ST` - File download (host to terminal)
- `OSC 1337;RequestUpload=format=<fmt> ST` - Request file upload (terminal to host)

### iTerm2 Shell Integration

- `OSC 1337;SetUserVar=<name>=<base64_value> ST` - Set user variable
- `OSC 1337;RemoteHost=<user>@<host> ST` - Report remote host identity
- `OSC 1337;SetBadgeFormat=<base64_fmt> ST` - Set badge format string
- `OSC 1337;CurrentDir=<path> ST` - ✅ Set current working directory (iTerm2 alias for OSC 7; the path is raw, not a `file://` URL, and previously recorded hostname/username are preserved. Gated by the same `accept_osc7` setting as OSC 7)

Shell integration scripts use these to report session information. Variables are decoded and stored on the terminal.

**Security:** Notifications, color changes, hyperlinks, Sixel graphics, and OSC 1337 inline images, file transfers and upload requests can be disabled via `disable_insecure_sequences`.

> See [VT_TECHNICAL_REFERENCE.md#osc-sequences](VT_TECHNICAL_REFERENCE.md#osc-sequences) for detailed format specifications and security controls.

## DCS Sequences

Device Control String sequences for graphics (format: `DCS params final data ST`).

### Sixel Graphics

`DCS Pa ; Pb ; Ph q data ST`

Full VT340 Sixel graphics support for inline images with configurable limits.

- Color definitions: `#Pc;Pu;Px;Py;Pz`
- Raster attributes: `"Pa;Pb;Ph;Pv`
- Repeat operator: `!Pn s`
- Carriage return: `$`
- New line: `-`
- Sixel data characters: `?` through `~` (ASCII 63-126)
- Up to 4096 colors, configurable size limits

**Security:** Can be disabled via `disable_insecure_sequences`. Default limits: 1024x1024 pixels (configurable via `set_sixel_limits`, hard-capped at 4096x4096; raster declarations larger than 16384x16384 are rejected).

> See [VT_TECHNICAL_REFERENCE.md#sixel-graphics-dcs-q](VT_TECHNICAL_REFERENCE.md#sixel-graphics-dcs-q) for detailed command syntax and [Sixel Graphics Specification](https://vt100.net/docs/vt3xx-gp/chapter14.html).

### XTGETTCAP (Terminal Capability Query)

`DCS + q <hex-name>[;<hex-name>...] ST`

Each requested capability name is hex-encoded. For each name, emits a separate reply:
- Known: `DCS 1 + r <hexname>=<hexvalue> ST`
- Unknown: `DCS 0 + r <hexname> ST`

Supported capabilities: `TN`/`name` -> `xterm-256color`, `Co`/`colors` -> `256`, `RGB` -> `8` (bits per channel), `Tc` -> truecolor flag (present, empty value).

### DECRQSS (Request Selection or Setting)

`DCS $ q <mnemonic> ST`

- Valid: `DCS 1 $ r <current-setting><mnemonic> ST`
- Invalid: `DCS 0 $ r ST`

Supported mnemonics:
- `m` - SGR attributes, e.g. `DCS 1 $ r 0;1;4m ST` for bold+underline. A double, curly, dotted or dashed underline is reported as `4:2` to `4:5`, overline as `53`, and an underline colour as `58:5:n` or `58:2::r:g:b` (colon forms, so a parser without SGR 58 skips the whole parameter)
- ` q` (space + `q`) - DECSCUSR cursor style, e.g. `DCS 1 $ r 2 q ST` for steady block
- `r` - DECSTBM scroll margins, e.g. `DCS 1 $ r 1;24r ST`

### Cell Borders (DCS 1 + b) — experimental

`DCS 1 + b cell-border;OP[;FIELD]* ST`

Draft version 1 of an unratified protocol that draws thin, styled lines on the edges and centrelines of cells without spending a character position. Off by default: a `Terminal` discards the sequence and never answers the query until the embedder turns it on, and only the screenshot renderer draws borders. Border pen and rectangle commands never move the cursor.

- `q` - Capability query. Reply: `DCS 1 + b cell-border;ok;1;FEATURES ST`, e.g. `DCS 1 + b cell-border;ok;1;pen,rect,half,center,palette ST` for the five mandatory features. Detect support by sending `q` immediately followed by DA1 (`CSI c`): a border reply before the DA1 reply means support.
- `pen;MASK;WIDTH;COLOR;PLACEMENT;LAYER` - Set the selected pen segments to the stroke
- `pen-clear;MASK` - Remove the selected pen segments
- `set;MASK;WIDTH;COLOR;PLACEMENT;LAYER;ROWS;COLS` - Set the selected segments on every cell of a rectangle from the cursor
- `clear;MASK;ROWS;COLS` - Remove the selected segments from a rectangle
- `pen-round;JOINTS` / `pen-square;JOINTS` - Round or square the selected pen joints
- `round;JOINTS;ROWS;COLS` / `square;JOINTS;ROWS;COLS` - Round or square the selected joints of a rectangle

Every cell the terminal writes or blanks takes a copy of the pen; SGR 0 and DECSTR clear it; DECSC/DECRC save and restore it; RIS clears it and every border. A malformed command is ignored whole, as is a payload over 256 bytes.

> See [VT_TECHNICAL_REFERENCE.md#cell-borders-dcs-1--b](VT_TECHNICAL_REFERENCE.md#cell-borders-dcs-1--b) for the grammar, segment and joint masks, the pen lifetime, shared edges and this implementation's caps and switches.

## APC Sequences

Application Program Command sequences (format: `APC params data ST`).

### Kitty Graphics Protocol

`APC G key=value,key=value;base64-data ST`

Kitty graphics protocol support for modern terminal graphics with animation, composition modes, and advanced features.

**Transmission actions:**
- `a=t` - Transmit only (store image data)
- `a=T` - Transmit and display
- `a=q` - Query: loads and decodes the image as a transmission would, answers `OK` or the error, and stores nothing. One departure from the protocol: unless the file-media mode is `all`, a query with `t=f` or `t=t` answers one fixed `EINVAL` without touching the file, although a `t=t` transmission works. A client told yes for `t=t` goes on to send `t=f`, which is refused (kitten icat then shows nothing); told no, it sends the data inline
- `a=p` - Put/display previously transmitted image
- `a=d` - Delete images
- `a=f` - Animation frame
- `a=a` - Animation control

**Formats:**
- `f=24` - RGB (24-bit)
- `f=32` - RGBA (32-bit)
- `f=100` - PNG compressed

**Transmission media:**
- `t=d` - Direct in-band data
- `t=f` - Read from file (requires the file-media mode `all`, Python `set_allow_file_media("all")`; refused by default)
- `t=t` - Read from temp file and delete (default `temp_only` mode: spec-named files under an allowed temp root only)
- `t=s` - Shared memory (not supported)

**Relative placements** (`P=`, `Q=`, `H=`, `V=`): the child is placed at a cell
offset from its parent, moves with it and is deleted with it, and placing it
never moves the cursor. Errors reply `ENOPARENT` (no such parent), `ECYCLE` or
`ETOODEEP` (more than 8 levels, counting the children the placement already has). A child of a virtual or scrolled-off parent
is placed at the cursor. A negative column is held at 0. A virtual placement
that names a parent answers `EINVAL`. A virtual placement takes a missing or 0
`c=` or `r=` from the image size in cells, and both are capped at 16384.

**Additional features:**
- Animation support with frame control and composition modes
- Virtual placements and relative positioning
- Zlib compression (`o=z`)
- Z-index layering
- Cursor movement: after a display placement (`a=T`/`a=p`), the cursor moves to
  the first line below the image (spanning the placement's row count). `C=1`
  suppresses the move; virtual placements (`U=1`) never move it.

> See [Kitty Graphics Protocol](https://sw.kovidgoyal.net/kitty/graphics-protocol/) for complete specification.

## Control Characters

ASCII control characters.

- `BEL` (0x07) - Bell
- `BS` (0x08) - Backspace
- `HT` (0x09) - Horizontal tab
- `LF` (0x0A) - Line feed
- `CR` (0x0D) - Carriage return
- `SO` (0x0E) - Shift Out: make the G1 charset active (see [Character Sets](#character-sets))
- `SI` (0x0F) - Shift In: make the G0 charset active (see [Character Sets](#character-sets))
- `ENQ` (0x05) - Enquiry; when configured, terminal replies with the answerback string via response buffer
- `ESC` (0x1B) - Escape (starts escape sequences)

## Reset Sequences

- `ESC c` - Reset to initial state (RIS). Tab stops return to every 8 columns
- `CSI ! p` - Soft terminal reset (DECSTR). The cursor does not move

## See Also

- [API Reference](API_REFERENCE.md) - Complete Python API documentation
- [VT Technical Reference](VT_TECHNICAL_REFERENCE.md) - Detailed VT compatibility and implementation details
- [Advanced Features](ADVANCED_FEATURES.md) - Feature usage guides
- [xterm Control Sequences](https://invisible-island.net/xterm/ctlseqs/ctlseqs.html) - Official xterm documentation
