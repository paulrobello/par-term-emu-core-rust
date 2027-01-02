# Architecture Documentation

Comprehensive internal architecture documentation for par-term-emu-core-rust, a high-performance terminal emulator library written in Rust with Python bindings.

> **Last verified against v0.107.0 (2027-01-01).** That pass covered the crate layout, the module lists, the dependency lists, the struct layouts, and the CI summary, starting from what changed since v0.106.0 (no dependency and no workflow did; `pty_session/` gained `image_strip.rs`, and `TerminalSnapshot` gained `sealed_zone`). The banner is refreshed in a batch at each release cut, so between cuts it can trail the tree by a release; `make release-check` fails when it trails by more than one (DOC-003). Struct layouts, module lists, and file counts drift quickly; where a section could go stale, prefer the runnable commands given over hard-coded numbers.

## Table of Contents

- [Overview](#overview)
- [Crate Layout](#crate-layout)
- [Core Components](#core-components)
  - [1. Color](#1-color)
  - [2. Cell](#2-cell)
  - [3. Cursor](#3-cursor)
  - [4. Grid](#4-grid)
  - [5. Terminal](#5-terminal)
  - [6. Supporting Modules](#6-supporting-modules)
  - [7. Cell Borders](#7-cell-borders)
- [ANSI Sequence Processing](#ansi-sequence-processing)
- [Data Flow](#data-flow)
- [Python Bindings](#python-bindings)
- [Memory Management](#memory-management)
- [Performance Considerations](#performance-considerations)
- [Extension Points](#extension-points)
- [Testing Strategy](#testing-strategy)
- [Implemented Features](#implemented-features)
- [Future Enhancements](#future-enhancements)
- [Screenshot Module](#screenshot-module)
- [Dependencies](#dependencies)
- [Build Process](#build-process)
- [Continuous Integration](#continuous-integration)
- [Debugging](#debugging)
- [Contributing](#contributing)
- [References](#references)
- [Related Documentation](#related-documentation)

## Overview

par-term-emu-core-rust is a terminal emulator library written in Rust with Python bindings. It uses the VTE (Virtual Terminal Emulator) crate for ANSI sequence parsing and PyO3 for Python interoperability.

**Library Artifacts:**
- **Python Extension**: Built with Maturin, provides `par_term_emu_core_rust._native` module
- **Rust Libraries**: the root `rlib` (`par_term_emu_core_rust`) plus the `par-term-emu-core` and `par-mux` workspace members, each usable on its own (see [Crate Layout](#crate-layout))
- **Streaming Server Binary**: `par-term-streamer` - WebSocket-based terminal streaming server (optional, requires `streaming-bin` feature)
- **Multiplexer Daemon**: `par-mux` - tmux-control-mode terminal multiplexer over a local socket, built from the `par-mux` member with its `mux-bin` feature; the `par-mux attach` client additionally needs `attach` (see [MUX.md](MUX.md))

## Crate Layout

The repository is a Cargo workspace (ARC-007 O2). Three crates carry the code, and arrows point from a crate to what it depends on:

```mermaid
graph LR
    Root["par-term-emu-core-rust (root)<br/>src/: streaming/, python_bindings/, ffi.rs,<br/>prelude.rs, bin/streaming_server/<br/>re-exports the pre-split public paths"]
    Mux["par-mux<br/>crates/par-mux/<br/>src/mux/, bin/par_mux/"]
    Core["par-term-emu-core<br/>crates/par-term-emu-core/<br/>terminal/, grid/, pty_session/, graphics/,<br/>screenshot/, tmux_control/"]
    Derive["par-term-emu-derive<br/>derive/ (proc macros)"]

    Root --> Core
    Root -->|"optional, mux feature"| Mux
    Mux --> Core
    Root -->|"optional, python/streaming"| Derive

    classDef root fill:#0d47a1,stroke:#2196f3,stroke-width:2px,color:#ffffff
    classDef mux fill:#4a148c,stroke:#9c27b0,stroke-width:2px,color:#ffffff
    classDef core fill:#e65100,stroke:#ff9800,stroke-width:3px,color:#ffffff
    classDef neutral fill:#37474f,stroke:#78909c,stroke-width:2px,color:#ffffff
    class Root root
    class Mux mux
    class Core core
    class Derive neutral
```

- **`par-term-emu-core`** holds the terminal state machine, grid, PTY session, graphics protocols, screenshot renderer, and the tmux control-mode parser (`tmux_control/`). With no features it is the headless (`sim`) profile. Design and invariants: [crates/par-term-emu-core/DESIGN.md](../crates/par-term-emu-core/DESIGN.md).
- **`par-mux`** is the multiplexer library (feature `mux`), the `par-mux` daemon binary (feature `mux-bin`), and the attach client (feature `attach`). It depends on the core only and never on the root, so the daemon builds without Python or the streaming stack. Its integration suites live in `crates/par-mux/tests/`.
- **The root** keeps the streaming server, the PyO3 bindings, the C FFI, the curated `prelude` (`src/prelude.rs`), and the `par-term-streamer` binary. Its `src/lib.rs` re-exports the core's modules (and `par_mux::mux` as `mux` behind the `mux` feature), so every pre-split `par_term_emu_core_rust::…` path still resolves.
- `par-term-emu-core` and `par-mux` share the root's version, and each dependent pins them with `=X.Y.Z`. The derive crate versions independently (bump it only when the derive code changes; `make derive-version-check` gates the spec). Publishing to crates.io runs in dependency order: derive, then `par-term-emu-core`, then `par-mux`, then the root.

The member boundaries change how commands run: a root `cargo test` or `cargo clippy` covers only the root package. Use `-p par-term-emu-core` or `-p par-mux` for a member, or `make test-rust`, which runs all three.

## Core Components

### 1. Color

**Location:** `crates/par-term-emu-core/src/color.rs`

Represents colors in various formats:

- **Named Colors**: 16 basic ANSI colors (black, red, green, etc.)
- **Indexed Colors**: 256-color palette (0-255)
- **RGB Colors**: 24-bit true color (r, g, b)

All colors can be converted to RGB for rendering.

```rust
pub enum Color {
    Named(NamedColor),
    Indexed(u8),
    Rgb(u8, u8, u8),
}
```

### 2. Cell

**Location:** `crates/par-term-emu-core/src/cell.rs`

Represents a single character cell in the terminal grid. Each cell contains:

- A base character (Unicode)
- Combining characters (variation selectors, ZWJ, skin tone modifiers, etc.) for complete grapheme clusters
- Foreground color
- Background color
- Text attributes (bold, italic, underline, etc.)
- A border set id (`u32`, 0 = no borders) into the terminal's interned border table (see [7. Cell Borders](#7-cell-borders))

```rust
pub struct Cell {
    pub c: char,                                  // #[doc(hidden)]
    pub(crate) combining: Option<Arc<Vec<char>>>, // None for the common no-marks case
    pub(crate) fg: PackedColor,                   // Color packed into a u32
    pub(crate) bg: PackedColor,
    pub(crate) underline_color: PackedOptionColor, // SGR 58/59; top bit = present
    pub flags: CellFlags,                         // #[doc(hidden)]
    pub width: u8,                                // #[doc(hidden)]; cached display width (1 or 2)
    pub(crate) border_id: u32,                    // 0 = no borders; fits the struct's existing padding
}
```

A cell is 40 bytes: colors are packed into `u32` words and combining marks spill to the heap only for cells that carry them. The border id sits in the struct's existing padding, so the struct stays exactly 40 bytes. `Cell::is_empty()` is false for a blank cell that carries borders, so a bordered blank counts as content and is never trimmed as trailing whitespace. Read colors through the accessor methods, which unpack to `Color`. With the `serde` feature the cell serializes through a `CellSerde` mirror that keeps the pre-packing wire format, so par-mux persistence files and replay snapshots stay byte-compatible; `border_id` is omitted from a cell without borders, so a file written before borders existed reads back unchanged.

### 3. Cursor

**Location:** `crates/par-term-emu-core/src/cursor.rs`

Tracks the cursor state:

- Position (col, row)
- Visibility (shown/hidden)
- Style (DECSCUSR) - BlinkingBlock, SteadyBlock, BlinkingUnderline, SteadyUnderline, BlinkingBar, SteadyBar

Provides methods for cursor movement and positioning.

```rust
pub struct Cursor {
    pub col: usize,
    pub row: usize,
    pub visible: bool,
    pub style: CursorStyle,
}
```

### 4. Grid

**Location:** `crates/par-term-emu-core/src/grid/mod.rs`

Manages the 2D terminal buffer with modular organization:

**Submodules:**
- `edit.rs` - Line editing operations (insert, delete)
- `erase.rs` - Erase operations (line, display, scrollback)
- `export.rs` - Text and content export
- `rect.rs` - Rectangle operations (copy, fill)
- `reflow.rs` + `reflow/` - The visible-screen reflow algorithm, ported from xterm.js 6.1's buffer resize; this is the implementation behind the resize behavior described below
- `scroll.rs` - Scrolling operations
- `snapshot.rs` - `GridSnapshot`, the capture/restore type for Instant Replay and par-mux persistence (re-exported by `terminal::replay_snapshot`, so the grid never depends on the terminal layer)
- `zone.rs` - Semantic zone tracking
- `tests.rs` - Grid unit tests

**Features:**
- Main screen buffer (cols × rows)
- Scrollback buffer (configurable size, one boxed row per line)
- Scrolling operations
- Cell access and manipulation
- Resize handling (visible screen only — scrollback lines keep their widths)
- Semantic zone tracking (Prompt, Command, Output)

**Resize Behavior:**
When terminal width changes, only the visible screen is reflowed; scrollback lines are never rebuilt:
- **Stored lines keep the width they scrolled off at** — a line scrolled off at 200 columns stays 200 cells wide after any resize, and each line's eviction drops one small allocation
- Renderers pad short lines to the current width when drawing history
- Wrap flags of stored lines are preserved unchanged
- Resize cost is bounded by the viewport rows, never the scrollback depth (a resize with a full 10k-line scrollback no longer copies 180+ MB)
- Height-only changes do not rewrap: a shrink keeps the cursor's line (rows below it go first, then the top rows enter scrollback; the alternate screen keeps none), and growing adds blank rows at the bottom
- **The cursor follows its text** (`Grid::resize_with_cursor`): after a width change it sits on the same column of the same logical line, the saved cursor likewise when it was saved on the primary screen, or on the first row when the reflow pushed its own row into the scrollback. In a height-only shrink the cursor and the saved cursor move up with the rows that leave.
- **The alternate screen is never reflowed** (`Grid::resize_without_reflow`): each row is truncated or padded in place, and row positions are kept unless a shorter screen would cut off the cursor's row, matching xterm. A full-screen TUI (ratatui, curses) redraws the alt screen itself on SIGWINCH, often only the cells it believes changed — reflowing those cells would leave them unrepainted and the layout scrambled.

The grid uses one boxed row per visible screen line and per scrollback line. Every field is `pub(in crate::grid)`, so only the grid's own submodules touch them:

```rust
pub struct Grid {
    cols: usize,
    rows: usize,
    screen: Vec<Box<[Cell]>>,      // Visible screen, top row first
    scrollback_rows: VecDeque<Box<[Cell]>>, // Per-line scrollback, oldest first
    scrollback_lines: usize,       // Current scrollback count
    max_scrollback: usize,
    wrapped: Vec<bool>,            // Line wrap tracking
    scrollback_wrapped: VecDeque<bool>, // Scrollback wrap tracking
    zones: Vec<Zone>,              // Semantic zones
    evicted_zones: Vec<Zone>,      // Zones evicted from scrollback
    total_lines_scrolled: usize,   // Lifetime scroll count
    row_gen: Vec<u64>,             // Per-row damage generation (ENH-025)
    row_content_gen: Vec<u64>,     // Per-row content generation (ENH-038)
    scroll_ops: VecDeque<ScrollOp>, // Recorded scroll ops since the last invalidation (ENH-038)
    scroll_epoch: u64,             // Full-redraw floor (ENH-038)
    gen: u64,                      // Monotonic damage counter
    // ...and bookkeeping fields; see grid/mod.rs
}
```

**Damage tracking (ENH-025).** The grid owns damage. Every mutator stamps the rows it changes with a fresh value from the grid's monotonic `gen` counter (`row_gen`), so a mutation cannot forget to mark damage. A consumer remembers `damage_generation()` and asks `dirty_rows_since(gen)`, and independent consumers never clear each other's damage. The built-in consumer behind `get_dirty_rows`/`mark_clean` keeps its own generation in `Terminal.default_consumer_gen`. The C equivalents are described in [FFI_GUIDE.md](FFI_GUIDE.md#per-consumer-damage).

**Scroll-aware damage (ENH-038).** `row_gen` answers "this position needs a repaint". `row_content_gen` uses the same clock but is stamped only when a row's content may have changed and rotates with the cells on scroll, so rows that merely moved keep their generation. The bounded `scroll_ops` log feeds `scroll_damage_since`, which tells a renderer to blit the region by the net delta and redraw only the content-dirty rows; a consumer generation older than `scroll_epoch` (set by resize, snapshot restore, scrollback clear, or a screen switch) must redraw in full.

### 5. Terminal

**Location:** `crates/par-term-emu-core/src/terminal/` — `mod.rs` holds the `Terminal` struct, construction, and `process()`; `state.rs` holds the state sub-structs; themed `impl Terminal` blocks live in sibling files (ARC-003)

The main terminal emulator that ties everything together, organized into submodules:

**Core Submodules:**
- `action.rs` - Trigger/macro action execution
- `apc_filter.rs` - Kitty TGP APC pre-filter (strips Kitty `ESC _ G ... ST` sequences before `vte` parsing)
- `benchmarks.rs` - `TerminalBenchmarks` service (ARC-021)
- `clipboard.rs` - Clipboard management (OSC 52)
- `colors.rs` - Color configuration and palette
- `compliance.rs` - VT conformance testing
- `event.rs` - Terminal events (Bell, Cwd, Shell)
- `event_broker.rs` - `EventBroker`: event and bell queues, observer registry, subscription filter, dispatch batches, queue cap (ARC-002)
- `event_fields.rs` - Structured field view of a `TerminalEvent` (ARC-114)
- `export_snapshot.rs` - Lock-light text export (ARC-004): `TextExportSnapshot` copies only the grids an export reads, so a shared lock is held for the clone, not the whole export
- `file_transfer.rs` - File transfer tracking (SEC-010 payload-free `transfer_summaries()` snapshots; payloads only through `get_transfer`/`take_completed_transfer`)
- `graphics.rs` - Unified graphics (Sixel, iTerm2, Kitty)
- `image.rs` - Inline image handling
- `macros.rs` - `MacroEngine` service: macro recording and playback (ARC-039)
- `metrics.rs` - Performance metrics and benchmarking
- `mouse_api.rs` - Mouse history methods (`record_mouse_event` and friends; ARC-108)
- `notification.rs` - Notification types from OSC sequences
- `observer.rs` - `TerminalObserver` trait and observer IDs (`crate::observer` re-exports it)
- `perform.rs` - VTE Perform trait implementation
- `progress.rs` - OSC 9;4 progress bar support
- `recording.rs` - Session recording
- `replay.rs` - Recording playback (Instant Replay)
- `replay_snapshot.rs` - Snapshot capture used by replay
- `respawn.rs` - What a new program on the same terminal does not inherit (unfinished sequences and synchronized updates)
- `screen.rs` - Screen buffer management
- `search.rs` - Text search functionality
- `semantic_snapshot.rs` - Semantic (prompt/command/output) snapshot capture
- `unfinished.rs` - The bytes of the escape sequence the parser is in the middle of, which a screen snapshot does not show
- `state.rs` - `Terminal` state sub-structs (`TerminalModes`, `TmuxState`, `HostConfig`, `GraphicsState`, …; ARC-003)
- `sequences/` - VTE sequence handlers, split into `csi/`, `osc/`, `dcs/` directories plus `esc.rs`
- `shell_integration.rs` - OSC 133 markers
- `snapshot_manager.rs` - Snapshot lifecycle
- `tests/` - Terminal unit tests, one file per topic
- `trigger.rs` - Regex pattern matching (`TriggerEngine` service, `TriggerState`)
- `write.rs` - Character writing logic
- Themed `impl Terminal` files (ARC-003): `border_reclaim.rs`, `cell_border_api.rs`, `damage.rs`, `events_api.rs`, `host_config.rs`, `input.rs`, `keyboard_api.rs`, `modes_api.rs`, `notify_progress.rs`, `rect_api.rs`, `sixel_api.rs`, `title_badge.rs`, `tmux_api.rs`, `unicode_api.rs`, `zone_api.rs`

**Rust-only surface:** `graphics_store()` / `graphics_store_mut()` (`terminal/graphics.rs`) hand the unified graphics store (`GraphicsStore`) to Rust embedders directly. They are not exposed to Python, which reaches graphics through the image-query and Sixel/Kitty APIs.

**Features:**
- Owns the grid and cursor
- Implements the VTE `Perform` trait for ANSI parsing
- Manages terminal state (colors, attributes)
- Handles all terminal operations

### 6. Supporting Modules

**Graphics Module** (`crates/par-term-emu-core/src/graphics/`)
- **Multi-protocol support**: Sixel, iTerm2 inline images (OSC 1337), Kitty graphics protocol
- **Unified architecture**: All protocols normalized to `TerminalGraphic` with RGBA pixel data
- **Submodules**:
  - `mod.rs` - Core graphics types and `GraphicsStore`
  - `animation.rs` - Animation control and frame management
  - `ledger.rs` - Running totals of the pixel bytes a `GraphicsStore` retains
  - `budget.rs` - Unified untrusted-output memory budget (ENH-062): one aggregate cap (`DEFAULT_OUTPUT_MEMORY_BUDGET`, 320 MiB) over the graphics store, the iTerm2 multipart buffer, and the file-transfer manager. Each store reconciles its slice after mutations; growth is admitted against the aggregate total and refusals/evictions publish the single `OutputBudgetExceeded` event. The per-manager SEC-001 caps stay independent underneath
  - `kitty/` - Kitty graphics protocol: `mod.rs` (`KittyParser`), `parse.rs` (chunk accumulation, key/value parsing, payload assembly), `dispatch.rs` (delete/placement/transmit/frame/animation commands), `decode.rs` (transmission media with filesystem safety gates, pixel formats)
  - `iterm.rs` - iTerm2 inline images implementation
  - `placeholder.rs` - Placeholder character management
  - `relative.rs` - Relative Kitty placements: a child is placed from, moved with and deleted with its parent
  - `frames.rs` - Kitty animation frames as the protocol defines them (frame 1 is the image; `a=f` with `r=N` composes on top)
  - `snapshot.rs` - Lock-light graphics capture (ARC-004 remainder): reads a terminal's graphics for a screenshot or export under one short capture instead of holding the lock for the whole render
  - `serialization.rs` - Graphics state serialization (snapshots/replay)
- **Features**: Image reuse, scrolling, animation, composition modes

**Mouse Handling** (`crates/par-term-emu-core/src/mouse.rs`, history methods in `crates/par-term-emu-core/src/terminal/mouse_api.rs`)
- Mouse event types and button tracking
- Mouse mode management (Normal, Button, Any)
- Mouse encoding formats (SGR, UTF-8, URXVT)
- Mouse history methods (`record_mouse_event` and friends) live in the terminal layer so `crates/par-term-emu-core/src/mouse.rs` stays a leaf of wire-format types (ARC-108)

**Shell Integration** (`crates/par-term-emu-core/src/shell_integration.rs`)
- OSC 133 prompt/command/output markers
- Command execution tracking
- Integration with modern shells (fish, zsh, bash)

**Sixel Graphics** (`crates/par-term-emu-core/src/sixel.rs`)
- Sixel image parser and decoder
- DEC VT340 compatible bitmap graphics
- Integrated with unified graphics system

**Triggers & Automation** (`crates/par-term-emu-core/src/terminal/trigger.rs`)
- Regex-based pattern matching on terminal output
- `TriggerRegistry` with `RegexSet` for efficient multi-pattern matching
- Trigger actions: Highlight, Notify, MarkLine, SetVariable (core-handled); RunCommand, PlaySound, SendText (frontend events)
- Capture group substitution (`$1`, `$2`, etc.) in action parameters
- Highlight overlays with optional expiry
- Character-to-grid-column mapping for accurate match positions with wide/combining characters

**Terminal Services** (`crates/par-term-emu-core/src/terminal/macros.rs`, `crates/par-term-emu-core/src/terminal/trigger.rs`, `crates/par-term-emu-core/src/terminal/benchmarks.rs`)
- `MacroEngine`, `TriggerEngine` and `TerminalBenchmarks` are stateless services over a borrowed `Terminal`; they replaced the `Terminal` forwarding methods removed in 0.55.0 and 0.56.0

**Multiplexer Daemon** (`crates/par-mux/src/mux/`, binary `crates/par-mux/src/bin/par_mux/`; the `par-mux` workspace member, re-exported by the root as `par_term_emu_core_rust::mux` behind the Rust `mux` feature)
- A tmux-control-mode multiplexer: owns PTY-backed panes in a workspace/session/window/pane tree (workspaces are the first-class level above sessions; a workspace dies with its last session) and serves the control protocol over a local socket, with an agent layer (state hook reports, scrape tier, session resume) on top
- Control plane:
  - `server/` - the socket server: `mod.rs` (accept loop, one writer thread per client), `protocol.rs` (bounded line reads, eviction-aware writes, reply classification), `client.rs` (per-client registration and the read-dispatch-reply loop), `broadcast.rs` (client fan-out, pane output wiring, layout/exit replays), `reap.rs` (dead-pane reaping), `endpoint.rs` (hook-only per-pane endpoints, ENH-039), `admission.rs` (the optional connection limit), `wake.rs` (what lets the accept loop block instead of polling, and the shutdown signal), `accept.rs` (the Windows accept thread)
  - `command/` - control-command parsing (`parse_command` → `MuxCommand`), one file per verb group: `sessions.rs`, `windows.rs`, `panes.rs`, `keys.rs`, `buffers.rs`, `agents.rs`, `streams.rs`, `worktrees.rs`, `layouts.rs` (named layouts), `uploads.rs` (client file uploads); the `mutates()` persistence rule lives in `mod.rs`
  - `dispatch/` - private per-command handlers, one file per group (`sessions.rs`, `windows.rs`, `panes.rs`, `buffers.rs`, `agents.rs`, `worktrees.rs`, `layouts.rs`, `uploads.rs`, `client.rs`) plus the shared post-dispatch tail in `mod.rs`; the groups' unit tests sit beside them (`agents_tests.rs`, `layouts/`, `worktrees/`); reached only through `server`
  - `emit.rs` (wire lines and `%`-notifications), `ids.rs` (`$N`/`@N`/`%N` ids and allocation), `ipc.rs` (Unix socket / Windows named pipe transport) plus `ipc/rows.rs` (typed reply rows for the fixed-shape listings, shared by the daemon's emitters and the clients that parse them, ARC-130), `handshake.rs` (the connect-time daemon version/feature exchange shared by every control client, including the attach client and the streamer's `MuxSessionFactory`), `client.rs` (`MuxClient`), `discovery.rs` (in `agent/`, registry of running daemons plus a stale-entry probe), `config/` (daemon/client settings, TOML parsing, reload reporting, chords; `<config dir>/par-mux/config.toml`)
- State:
  - `tree/` - the session/window/pane tree, the server's single source of truth: `mod.rs` (types and lookups), `lock.rs` (ARC-005: the scoped tree-lock handle over the daemon's one global mutex; the `mux-lock-sites-check` gate bounds new raw lock sites), `lifecycle.rs` (creation, respawn, renames, session environment, kill cascades), `layout_ops.rs` (splits, selection, zoom, moves, resizes, and the `mutate_layout` choke point, ARC-090), `worktrees.rs` (git-worktree workspace grouping, derived from each link's repo key), `kill.rs` (kills the panes the tree has removed, off the tree lock; daemon shutdown waits a bounded time for them)
  - `layout.rs` (a window's binary split tree and its geometry), `pane/` (PTY panes + env contract: `mod.rs`, `state.rs`, `lifecycle.rs`, `output.rs`, `snapshot.rs`, `error.rs`, `exit_wait.rs` (Windows process-exit wait)), `persist.rs` (save format, quarantine, restore, and the named-layout store), `uploads.rs` (bounded staging for client file uploads: `upload-commit` materializes the bytes under one staging directory and bracket-pastes the file's path into the target pane)
- Agent layer: `hooks/` (hook-report grammar: `mod.rs` dispatch, `report.rs`, `telemetry.rs`, `seen.rs` (derived `done` state), `release.rs`), `scrape/` (fallback state tier, patterns in `patterns/*.toml`: `source.rs`, `matcher.rs`, `tick.rs`), `integrations/` (the agent-state integrations: claude/codex/grok/muse session hooks merged into config-entry agents' settings files without disturbing user bytes, config-entry hooks for droid/copilot/cursor/qwen/qodercli/devin/kimi/mastracode/agy, plus the pi/omp extension files — installed by the `--install-agent-*`/`--heal-agent-hooks` one-shot flags; compiled only with `mux-bin`), `skill_installer.rs` (`--install-skill` writes the SKILL.md embedded from `crates/par-mux/skills/par-mux/`; compiled only with `mux-bin`), and the `agent/` directory (ARC-008): ten files that stay at their published module paths through `#[path]` declarations in `mux/mod.rs` — `agent_resume.rs` (session resume for hook-reported agents), `discovery.rs` (registry of running daemons plus a stale-entry probe), `doctor.rs` (the macOS responsible-process attribution check behind the `doctor` control verb), `foreground.rs` (process-table snapshot for `pane-info cmd=` and hook-claim liveness), `git_status.rs` (the sidebar git badge's daemon-side resolver: one background `git status -sb` read per displayed chain, served from cache so the reply path never spawns git), `host_probe.rs` (30 s disk and git host-telemetry sweep, hardened git), `machine_config.rs` (saved machines: SSH profiles under `[machines.<label>]` and the ssh invocation a `--machine` relay runs; credentials never enter the file), `plugins.rs` (the plugin tier: manifests under `<state-dir>/par-mux/plugins/<name>/` whose hooks run shell commands when the daemon emits matching control notifications), `win_resume.rs` (Windows resume transport), `worktree.rs` (git plumbing for the `worktree-*` control commands: argv-only git runs, no shell)
- Daemon services and client configuration:
  - `events.rs` - the durable pane lifecycle event ring (pushed notifications are lossy by design; the ring is not)
  - `process_cpu.rs` - cumulative process-group CPU for a pane's child tree, behind pane-info's `cpu_ms=` token
  - `pane_stream.rs` - raw pane streams for local clients: the client half of `observe-pane` (read-only) and `control-pane` (writable)
  - `host_stream.rs` - the filter on pane output that goes to a user's terminal as it is (passthrough attach and the raw pane stream): drops the queries the daemon answers, keeps the pane's title saves and restores off the host, and keeps regions and cursor moves clear of a status row
  - `metrics.rs` + `metrics/` - OpenTelemetry metrics behind two gates: the `otel` cargo feature (`metrics/stub.rs` compiles an identical-API no-op without it) and the runtime switch `--otel-enabled` / `PAR_MUX_OTEL_ENABLED`; thin per-binary config over the shared OTLP layer (ARC-001)
  - `update.rs` - update channel selection for the CLI; fetching, verification, and replacement live in `self_update`
  - `shutdown_inhibit.rs` - logind shutdown inhibitor (Linux, `shutdown-inhibit` feature): holds a delay lock and requests an immediate state save when logind announces `PrepareForShutdown`
  - `theme.rs` - render-mode color themes (`[client] theme` / `theme-dark` / `theme-light`): built-in presets resolved to the colors the attach chrome paints with
  - `popup.rs` - the `[[client.popup]]` config shape, its validation, and the floating box geometry (the attach renderer's overlay lives in `attach/render/popup.rs`)
  - `allocator.rs` - the daemon's glibc allocator settings
  - `background.rs` - the alarm clock the idle background workers sleep on
  - `subprocess.rs` - piped subprocess reads that end when the child exits
  - `dir_check.rs` - directory checks that give up on a mount that does not answer
  - `config/write.rs` and `toml_comments.rs` - the atomic, locked write of config.toml, and the comments kept when a table is removed
  - `json_strict.rs` - duplicate-key-rejecting JSON parsing for hook frames
  - `fd_reserve.rs` - the file-descriptor reserve that keeps the accept loop alive under a low `RLIMIT_NOFILE`
  - `host_reset.rs` - what par-mux writes to a terminal to take back the modes a pane turned on there
  - `test_wait.rs` - load-independent test waits shared by the lib's unit tests and the `tests/` integration suites (test-only, never part of the published API)

  The directory is authoritative: `ls crates/par-mux/src/mux/` for the current set.
- `attach/` - the `par-mux attach` client (feature `attach`). Shared by both phases: `mod.rs`, `conn.rs` (`AttachConn`, the connection layer), `panels.rs` (overlay and sidebar composition, help rows, prompts, pickers), `prefs.rs` (the persisted side-panel state, `client-state.json`), `picker.rs` (the target-less session picker, `[client] session-picker`; runs before either attach mode), `settings_write.rs` (the settings dialog's in-place `config.toml` writes), `sound.rs` (agent state-change sounds, `[ui.sound]`), `text_input.rs` (IME/CJK input and display-width helpers for the client's own consumers), `targets.rs` (prefix/chord parsing and `-t` target resolution). Phase A (passthrough) keeps the host terminal as the emulator: `pump.rs`, `keys.rs` (finds prefix chords in the stdin stream), `reporting.rs` (what each pane asked the host to report, across a pane switch), `actions.rs`, `navigate.rs`, `status_row.rs`. Phase B (render mode) runs a core `Terminal` per pane and paints a ratatui buffer: `input.rs` (stdin parse and re-encode), `layout.rs` (client-side layout parser), `status.rs`, `tabs.rs`, and `render/`:
  - `render/mod.rs` - the pane renderer type and its frame-cadence damage diffing
  - `render/geometry.rs` - the frame chrome layout: the one owner of how the host grid divides into tab strip, status bar, side panel, and pane content area (host/frame/content coordinate spaces)
  - `render/renderer.rs` - painting: per-pane grids, dividers, pane boxes, the modal overlay, the stdout flush sink
  - `render/modal.rs` - modal state machines: help, session/workspace pickers, prompts, context menus, resize mode, scroll viewport; the per-dialog owners sit in sibling `modal_*.rs` files (for example `modal_layouts.rs`, the save/load named-layout dialog, and `modal_theme.rs`, the theme editor inside the settings dialog)
  - `render/input_route/` - (`mod.rs` plus `keyboard.rs`, `mouse.rs`, `pointer.rs`) routes key runs through the prefix scanner and modal owners (`route_key`) and mouse reports through the overlay hit-testers
  - `render/navigate.rs` - management chords and window/session/workspace switches through the select-then-resync contract
  - `render/session.rs` - seeding a window, feeding pane bytes, host resize, status row and tab strip
  - `render/sidebar.rs` - the workspace side panel

  Both `attach/` and `attach/render/` have grown many per-concern files beyond these highlights (`chrome.rs`, `frame.rs`, `emulator.rs`, `copy_mode.rs`, `drag.rs`, `glyphs.rs`, `kitty.rs`, `overlay.rs`, `paint.rs`, `toast.rs`, `trace.rs`, and more), so the directories are authoritative: `ls crates/par-mux/src/mux/attach/ crates/par-mux/src/mux/attach/render/` for the current set.
- Full operational reference: [MUX.md](MUX.md); the D-numbered design decisions cited in its code comments are summarized in [MUX_DECISIONS.md](MUX_DECISIONS.md) (full plan: [par-mux.md](par-mux.md))

**Coprocess Management** (`crates/par-term-emu-core/src/coprocess.rs`)
- `CoprocessManager` for spawning and managing external processes alongside terminal sessions
- Terminal output piping to coprocess stdin (configurable per coprocess)
- Line-buffered stdout reading via background reader threads
- Thread-safe output buffering with `Arc<Mutex<>>` pattern
- Integrated with PTY reader thread for automatic output feeding

**Macros Module** (`crates/par-term-emu-core/src/macros.rs`)
- Macro recording and playback
- Screenshot triggers
- Event tracking

**Streaming Module** (`src/streaming/`)
- **WebSocket-based terminal streaming with Protocol Buffers**
- **Submodules**:
  - `mod.rs` - Core streaming types
  - `server/` - Axum-based WebSocket server with TLS support (ARC-003 split): `mod.rs` (`StreamingServer`), `http.rs` (WS accept config, API auth middleware, origin/CORS checks, security headers, route handlers), `listen.rs` (HTTP/HTTPS app and WebSocket-only accept loops), `ws_session.rs` (one client's handshake follow-up, session binding, and run loop), `messages.rs` (per-message client handlers, including subscription filtering), `sessions.rs` (admission counting, broadcasts, session resolution, idle reaper), `send.rs` (the `send_*` broadcast API embedders call, and `shutdown`), `page_session.rs` (the page-login session cookie for the WebSocket under HTTP Basic Auth), `busy_ids.rs` (session ids whose teardown is still pending), `stall.rs` (ends a connection whose socket makes no progress), `http2_idle.rs` (closes an HTTP/2 connection that is idle or whose response the client stops taking), `verify.rs` (password verification off the runtime workers, a bounded number at a time)
  - `config.rs` - `StreamingConfig` and TLS/auth configuration (ARC-004)
  - `session.rs` - Multi-session lifecycle management and idle-session reaping (ARC-004); `build_connect_message()` assembles `Connected`
  - `rate_limit.rs` - Per-session input rate limiting (ARC-004)
  - `mux_factory.rs` + `mux_factory/` - `MuxSessionFactory`: streaming sessions that mirror a par-mux pane (`--mux-socket`; needs `streaming` + `mux`): `lifecycle.rs` (factory construction, pane selection, session create/setup/teardown), `stream.rs` (the drain thread applying `%output` and layout changes, and the `send-keys -H` input path back to the pane), `mirror.rs` (the `MirrorLink`, viewer-status protocol, seed, and re-seed), `control.rs` (the daemon connection's ordered line reader and request/reply helper), `upload.rs` (client uploads driven over the daemon's upload verbs)
  - `roster.rs` / `roster_watcher.rs` - par-mux agent roster: the `list-agents` parser, and a long-lived watcher that mirrors the roster to clients as `AgentRoster` snapshots plus `AgentStateChanged` deltas
  - `tree_watcher.rs` / `watcher_common.rs` - the same watcher shape for the full workspace/session/window/pane tree (full-replacement snapshots), and the reconnect policy both watchers share
  - `client.rs` - Client connection management
  - `protocol/` - Streaming protocol definitions, split by direction: `server_messages.rs` (`ServerMessage`, `ConnectedBuilder`), `client_messages.rs` (`ClientMessage`), `events.rs` (`EventType` and the `TerminalEvent` mapping), `common.rs` (shared leaf types), `mux_types.rs` (roster and tree payloads), `cell_borders.rs` (border-state payloads); count the variants in the enums rather than trusting a number here
  - `proto.rs` - Protocol Buffers wire format with optional zlib compression, plus the `ToWire`/`FromWire` field rules the `ProtoConvert` derive calls (see below)
  - `proto_golden_tests.rs` - Golden wire test: pins every message variant's encoded bytes and decoded value against `testdata/proto_golden.txt`
  - `terminal.pb.rs` - Generated protobuf types (from `proto/terminal.proto` via `build.rs`; do not edit by hand)
  - `cell_borders.rs` - The cell-border side channel: a session terminal's border state serialized as the wire update a border-capable client draws from (see [7. Cell Borders](#7-cell-borders))
  - `py_convert.rs` - Python dict conversion helpers shared by the streaming bindings
  - `auth_hash.rs` - htpasswd-format hash verification (bcrypt, apr1/MD5-crypt, `{SHA}`) for HTTP Basic Auth (SEC-003)
  - `inline_image.rs` - Bridges a terminal's `GraphicsAdded` events to size-bounded `InlineImage` frames (the announce carries an id, the pixels are fetched once), and `apply_inline_image` ingests a received frame into a mirroring `Terminal`'s graphics store
  - `metrics.rs` + `metrics/` - Server metrics behind two gates: the `otel` cargo feature (without it, `metrics/stub.rs` compiles an identical-API no-op) and the runtime switch `--otel-enabled` / `PAR_TERM_STREAMER_OTEL_ENABLED`; `metrics/otel.rs` binds the instruments to the global OTLP meter provider. The shared OTLP layer (protocol grammar, header parsing, provider/exporter init) lives once in the `par-term-emu-core` member (`otel.rs` + `otel/`) behind its own `otel` feature — the streamer and par-mux copies are thin per-binary config on top of it (ARC-001)
  - `error.rs` - Streaming-specific errors
- **App-to-wire conversions (ARC-006)**: the message-level conversions between `protocol/` types and the generated protobuf types are derived with `#[derive(par_term_emu_derive::ProtoConvert)]` (macro in `derive/src/proto_convert.rs`). Every field value passes through `ToWire`/`FromWire` in `proto.rs`, keyed on the app and wire field types. Each type pair is listed explicitly, so a missing pair fails to compile instead of silently narrowing; fields with a specific rule (a clamp, a presence check) use `#[proto(with = ..)]`. The golden test fails on any byte-level change. Regenerate it only for an intended wire change: `PROTO_GOLDEN_UPDATE=1 cargo test --lib --no-default-features --features pyo3/auto-initialize,streaming proto_golden`
- **Features**: Real-time terminal sharing, multiplexing, binary protocol with compression, mouse/focus/paste forwarding, selection/clipboard sync, shell integration events (with cursor_line positioning), per-client event subscription filtering, badge change streaming, per-session client limits, input rate limiting, session metrics, terminal size validation, dead session reaping
- **Protocol Buffers**: Generated from `proto/terminal.proto` via `build.rs`
- **Standalone server binary** (`src/bin/streaming_server/`, requires `streaming-bin`): `main.rs` (entry point), `cli.rs` (arg parsing/env overrides), `frontend_download.rs` (release-asset download + extraction), `bootstrap.rs` (PTY/terminal wiring and session bootstrap), `theme.rs` (theme file loading)

**Root-crate embedding surfaces** (`src/`)
- `ffi.rs` - C-compatible embedding API (feature `ffi`): `#[repr(C)]` types and `extern "C"` functions for creating, querying, and observing terminals from Swift, Kotlin/JNI, C/C++; tests in `ffi_tests.rs`. The header is generated by cbindgen (`make ffi-header`) and drift-gated in `checkall` (see [FFI_GUIDE.md](FFI_GUIDE.md))
- `prelude.rs` - The curated, stable tier of the public Rust API (ARC-005): `use par_term_emu_core_rust::prelude::*;`

**Utility Modules** (`crates/par-term-emu-core/src/`)
- `keyboard.rs` - Shared key-event encoder (xterm legacy, kitty level 1, modifyOtherKeys, macOS Option-key modes) behind the FFI `ptec_terminal_encode_key*` functions and Python `Terminal.encode_key`
- `ansi_utils.rs` - ANSI sequence parsing and generation helpers
- `terminal/observer.rs` - Rust `TerminalObserver` trait for push-based event delivery; callbacks fire after each `process()` and `resize()` call with no internal locks held. Lives in the terminal layer (its types are Terminal dispatch state); `crate::observer` remains a re-export (ARC-108)
- `unicode_width_config.rs` - Configurable character width: Unicode version selection for width tables and East Asian Ambiguous width treatment
- `unicode_normalization_config.rs` - Configurable Unicode normalization (NFC/NFD/NFKC/NFKD) applied to PTY text before cell storage, keeping search and cursor movement consistent
- `grapheme.rs` - Grapheme cluster utilities for Unicode handling
  - Variation selector detection (U+FE0E text style, U+FE0F emoji style)
  - Zero Width Joiner (ZWJ) detection for emoji sequences
  - Skin tone modifier detection (U+1F3FB-U+1F3FF Fitzpatrick types)
  - Regional indicator detection for flag emoji (U+1F1E6-U+1F1FF)
  - Combining mark detection for diacritics and accents
  - Wide grapheme detection for proper terminal cell width calculation
- `color_utils.rs` - Advanced color manipulation and conversion utilities
  - Minimum contrast adjustment (iTerm2-compatible)
  - Perceived brightness calculation (NTSC formula)
  - Color space conversions (RGB, HSL, HSV)
  - WCAG contrast ratio calculations
  - Bold brightening support for enhanced readability
  - Parametric interpolation for brightness adjustment
  - Preserves color hue while adjusting brightness
- `text_utils.rs` - Text processing and Unicode handling
  - Word boundary detection with configurable word characters
  - Default word characters: `"/-+\\~_."` (iTerm2-compatible)
  - `DEFAULT_WORD_CHARS` constant for word selection
  - `is_word_char()`, `get_word_at()`, `select_word()`, `select_semantic_region()` functions
  - Shared helpers relocated here from their former call sites (ARC-009): `unix_millis()`, `cells_to_text()`, `html_escape()`
- `html_export.rs` - HTML export functionality for terminal content
  - Complete HTML document generation with embedded styles
  - Scrollback buffer export support
  - Inline CSS for terminal styling
  - Color preservation (foreground, background, attributes)
  - Monospace font stack: Monaco, Menlo, Ubuntu Mono, Consolas, monospace
- `debug.rs` - Debug utilities and logging helpers with formatted output macros
- `self_update.rs` - Checksum-required GitHub release updater shared by the standalone binaries (`par-term-streamer`, `par-mux`); feature `self-update`, enabled by the root's `streaming-bin` and the member's `mux-bin`
- `zone.rs` - Semantic zone types (`ZoneType`/`Zone`: Prompt, Command, Output), consumed by `grid/zone.rs` which tracks them in the buffer
- `conformance_level.rs` - VT terminal conformance level support
  - VT100/VT220/VT320/VT420/VT520 level definitions
  - Feature compatibility management
- `tmux_control/` - Tmux control protocol support (`notification.rs` notification taxonomy, `parser.rs` parse state machine, `line/` per-notification-family line parsing: `parse_line` classifies one control-mode line and dispatches to the agent/command/misc/output/session/window family modules)
  - Control mode protocol parsing (`tmux -C`)
  - Asynchronous notification handling
  - Pane output management

**PTY Support**
- `pty_session/` - PTY session management with portable-pty, split by concern (ARC-003): `mod.rs` (`PtySession`), `reader.rs` (the output reader thread), `image_strip.rs` (the filter that keeps Sixel, Kitty and OSC 1337 inline image data out of the output a session forwards), `io.rs` (output callbacks, input writes, the cloneable input handle mux uses, resize, SIGWINCH), `lifecycle.rs` (environment, spawn, process state, teardown), `preflight.rs` (on Unix, refuses a spawn whose `exec` is certain to fail), `query.rs` (terminal access, text export, screenshots, geometry), `updates.rs` (update generation counter and its waiters), `sync_timer.rs` (wakes the release of an overdue synchronized update), `coprocess.rs` (forwarding to `CoprocessManager`), `tests.rs`, `inject_tests.rs`, `image_strip_session_tests.rs` and `sync_timer_tests.rs` (PTY unit tests)
- `pty_error.rs` - PTY-specific error types
- `badge.rs` - iTerm2 OSC 1337 SetBadgeFormat parsing and badge format evaluation

`PtySession` owns:

- A `parking_lot::RwLock` (wrapped in `Arc<RwLock<Terminal>>`) for all terminal state (migrated from `Mutex` in ARC-009 to let concurrent readers — e.g. Python API queries — proceed without blocking each other). `parking_lot` is used for performance and to eliminate lock poisoning risk. Writers (the PTY reader thread calling `term.process_deferred(..)`, resize, etc.) still take the lock exclusively via `.write()`; readers use `.read()`. New Rust code should prefer the closure accessors `with_terminal` / `with_terminal_mut`, which release the guard when the closure returns. `terminal()` hands out an owned `Arc` for long-lived subscribers. Never hold a guard across a slow operation or a call into Python.
- A `portable_pty::PtyPair` and child process handle.
- A background reader thread that:
  - Reads from the PTY master.
  - Feeds bytes into the `Terminal` via `term.process_deferred(..)` while holding the terminal's write lock, then delivers the returned observer batch after releasing it.
  - Writes device-query responses (DA/DSR/DECRQM/etc.) back to the child via the shared writer.
- An `Arc<AtomicBool>` `running` flag that reflects the session’s view of whether the child is still alive.

Separately, `PtySession` also holds a `parking_lot::Mutex` around the PTY writer, the output callback, and the coprocess manager — those remain plain mutexes since they don't benefit from read/write splitting.

**PTY input queue (0.91.0).** `PtySession::write` and `PtyInputHandle::write` enqueue onto a bounded per-session queue (16 chunks × 64 KiB ≈ 1 MiB) drained by a dedicated thread, so a write never takes the exclusive Terminal lock per chunk or blocks on the tty round trip under the writer mutex. The drain thread writes into the PTY under the same writer mutex, so all tty input stays mutually serialized. Input recording runs at enqueue time, gated on a shared atomic flag, preserving the pre-queue recording semantics; a tty write failure latches sticky and is reported by a later `write` call (the enqueue-time call returns `Ok`). `get_writer()` consumers keep synchronous direct writes.

`running` is deliberately a **best-effort** indicator:

- It is set to `true` when a child is successfully spawned.
- It is set to `false` when:
  - EOF is observed on the PTY reader (reader thread).
  - `try_wait()` observes an exited child.
  - `wait()` completes.
  - `kill()` is called.
- There may be a short window where the OS still considers the process live even though `running == false`, or vice versa (between a process exit and the reader thread seeing EOF). Callers that need precise exit status should use `try_wait()`/`wait()` instead of relying solely on `is_running()`.

**As of ARC-001, `Terminal` is no longer one flat ~150-field struct.** It is decomposed into cohesive sub-structs, each grouping the fields for one feature area. Most are `pub(crate) struct` definitions in `crates/par-term-emu-core/src/terminal/state.rs` (moved out of `mod.rs` by ARC-003); four live elsewhere or are declared differently: `EventBroker` (`terminal/event_broker.rs`), `TriggerState` (`terminal/trigger.rs`), `MacroState` (`terminal/macros.rs`), and `GraphicsState` (a `pub struct` in `state.rs`, re-exported from `terminal`). `Terminal` itself holds a handful of "hot path" fields directly (grid, cursor, the VTE parser) plus one field per sub-struct. Abridged, in feature groups rather than declaration order:

```rust
pub struct Terminal {
    // Hot-path fields kept directly on Terminal (accessed on every write)
    grid: Grid,
    alt_grid: Grid,
    alt_screen_active: bool,
    cursor: Cursor,
    alt_cursor: Cursor,
    attrs: TextAttributes,              // Current SGR pen: fg/bg/underline color + CellFlags + border pen id (ARC-002)
    borders: BorderState,               // Interned border table, wide-character variants, the two cell border switches, sweep budget
    tab_stops: Vec<bool>,
    response_buffer: Vec<u8>,
    parser: vte::Parser,
    pending_wrap: bool,
    pixels: PixelSizeState,             // Text-area pixel width and height (XTWINOPS 14)
    host: HostConfig,                   // Embedder configuration carried whole across RIS (ARC-100)
    conformance_level: ConformanceLevel,
    bell_volumes: BellVolumeState,      // VT520 warning and margin bell volumes (DECSWBV/DECSMBV)
    default_consumer_gen: u64,          // Damage generation seen by the built-in get_dirty_rows/mark_clean consumer
    selection: Option<Selection>,

    // One field per feature sub-struct (ARC-001)
    saved_state: [SavedCursorState; 2],  // Per screen: DECSC/DECRC saved cursor + SGR colors/flags + saved border pen id
    title_state: TitleState,             // Title, title stack, answerback string
    pointer_state: PointerShapeState,    // OSC 22 pointer-shape request
    sync_state: SyncState,               // Synchronized updates (DEC 2026)
    shell_state: ShellState,             // Shell integration, host/user, depth
    margins: MarginState,                // DECSTBM/DECSLRM scroll + margins
    modes: TerminalModes,                // DECSET/DECRST-style mode flags
    keyboard_state: KeyboardState,       // Kitty keyboard protocol flags/stacks
    hyperlink_state: HyperlinkState,     // OSC 8 hyperlinks map + IDs
    graphics: GraphicsState,             // Unified graphics store + Sixel/iTerm2/Kitty state
    dcs_state: DcsState,                 // Sixel parser + DCS buffer
    clipboard_state: ClipboardState,     // OSC 52 clipboard content + history
    theme: ColorThemeState,              // OSC-queryable colors + rendering prefs
    notifications_state: NotificationState, // OSC 9/777 notifications + config
    progress_state: ProgressBellState,   // OSC 9;4 progress bar + bell counter
    security_state: SecurityFlagsState,  // OSC 7 acceptance + insecure-sequence disable
    tmux: TmuxState,                     // Tmux control-protocol parser
    events: EventBroker,                 // Event/bell queues, observers, subscription filter (event_broker.rs)
    bookmarks_state: BookmarksState,     // Bookmarks + next ID
    profiling: ProfilingState,           // Performance metrics + profiling
    mouse_history: MouseHistoryState,    // Mouse event/position history
    rendering: RenderingState,           // Rendering hints + damage regions
    search: SearchState,                 // Regex search matches
    inline_image_state: InlineImageState, // Inline image storage
    clipboard_sync: ClipboardSyncState,  // OSC 52 clipboard-sync events/history
    command_history_state: CommandHistoryState, // Command/CWD execution history
    recording_state: RecordingState,     // Session recording
    macros: MacroState,                  // Macro library + playback
    unicode_state: UnicodeConfigState,   // Width config + normalization form
    badge_state: BadgeState,             // OSC 1337 badge format + session vars
    triggers: TriggerState,              // Trigger registry + highlights
    charset_state: CharsetState,         // G0/G1 charset designations
    output_budget: OutputBudgetState,    // Aggregate memory budget shared by the graphics, iTerm2 multipart and file-transfer stores (ENH-062)
    parse_buffers: ParseBuffers,         // OSC scratch buffer and the pending print run, reused between parse passes

    // Kitty APC pre-filter (vte 0.15 doesn't expose APC payloads to `Perform`)
    apc: ApcPrefilterState,              // Filter state, the in-flight Kitty APC payload, and the scratch buffer for the other bytes
    kitty_parser: KittyParser,
}
```

Each sub-struct carries a doc comment explaining what it groups and why; the `Terminal` struct definition in `mod.rs` is the authoritative field list. This decomposition is a pure reorganization — field access from within `crates/par-term-emu-core/src/terminal/` goes through the sub-struct (e.g. `self.margins.scroll_region_top`), but it does not change the Python-facing API.

Three pieces go further than state grouping (ARC-002):

- **`EventBroker`** (`crates/par-term-emu-core/src/terminal/event_broker.rs`) owns the terminal event queue, the bell queue, the observer registry, the `poll_subscribed_events` subscription filter, the zone and observer ID counters, dispatch-batch extraction, and queue capping. `Terminal` owns one broker and delegates to it, and production code publishes through `EventBroker::push` rather than touching the queue. The queue is capped at `MAX_TERMINAL_EVENTS` (10,000) unpolled events, evicting already-dispatched events first.
- **`TextAttributes`** is the current SGR pen (foreground, background, underline color, and `CellFlags`) as one `Copy` sub-struct, so the SGR and DECRQSS handlers take the pen instead of the whole terminal.
- **Capability-scoped handlers.** Most `sequences/` handler families are free functions that take only the sub-structs, grid, or broker they touch instead of `&mut Terminal`. Examples: XTPUSHCOLORS/XTPOPCOLORS/XTREPORTCOLORS take `&mut ColorThemeState`, ICH/DCH and DECSERA take the `Grid`, ANSI SM/RM take `TerminalModes` + `EventBroker`, SGR (`handle_csi_style`) takes `TextAttributes`, `KeyboardState`, and `ColorThemeState`, OSC 9;4 takes `ProgressBellState`, OSC 1337 SetUserVar takes `BadgeState` + `EventBroker`, and the DCS Sixel command takes `DcsState`. Device-query replies go to `response_buffer`, passed as `&mut Vec<u8>`. List the current free functions with `grep -rn '^pub(crate) fn ' crates/par-term-emu-core/src/terminal/sequences/ --exclude=tests.rs`; a handler that still needs `&mut Terminal` is an indented `impl Terminal` method in the same files.

**Deferred observer delivery.** `process()` and `resize()` end by delivering queued events to observers before they return. A caller that holds an exclusive lock around the terminal must not run observer callbacks under it, so `process_deferred()` and `resize_deferred()` do the same work and instead return an `ObserverDispatchBatch`, which the caller delivers with `batch.deliver()` after releasing the lock. `PtySession` uses this in its reader thread (`pty_session/reader.rs`) and its resize path (`pty_session/io.rs`), as does the streaming server's `MuxSessionFactory`. A resize that reflows zones off the scrollback floor delivers their `ZoneScrolledOut` events the same way.

### 7. Cell Borders

**Location:** `crates/par-term-emu-core/src/cell_borders/` (re-exported as `par_term_emu_core_rust::cell_borders`), wired into the terminal through `terminal/cell_border_api.rs` and `terminal/border_reclaim.rs`.

Cell borders are an experimental draft protocol (`DCS 1 + b`; see [VT_TECHNICAL_REFERENCE.md](VT_TECHNICAL_REFERENCE.md#cell-borders-dcs-1--b)). The design keeps the wire grammar, the data model and the drawing rules in one pure module, so a change to the draft touches one place.

- `mod.rs` - The types (`BorderSet`, `BorderStroke`, `BorderSegments`, `BorderJoints`, `BorderChange`, `CellBorderCommand`), the caps (`MAX_CELL_BORDER_PAYLOAD_BYTES`, `MAX_BORDER_SETS`), `CellBorderFeatures` and its canonical reply order, and `resolve_shared_edges`, the one geometry rule that belongs with the data because it decides which strokes a cell draws from the sets alone.
- `parse.rs` - `parse_cell_border`, a pure function from the DCS body to a `CellBorderCommand` with the spec's strict grammar: anything malformed is `None`, so the terminal never applies part of a command. Only the `key=value` extension fields are lenient.
- `store.rs` - `BorderStore`, the interned table.
- `geometry.rs` - `border_geometry` and the rectangle types every rasteriser consumes; `geometry_tests.rs` and `fixtures/geometry_golden.json` pin it.

The module depends on no `Terminal` or grid type and compiles under `--no-default-features`.

**Interned store.** A `Cell` holds a `u32` border id, 0 meaning no borders, and the terminal owns one `BorderStore` that maps ids to `BorderSet` values (twelve strokes, eight joint flags, an outside color, a radius). This is the same shape as `hyperlink_id` and `HyperlinkState`. Interning makes "the cell takes a copy of the pen" a `u32` copy, so `Cell` stays 40 bytes (the id sits in its existing padding) and `TextAttributes` stays `Copy`. Ids start at 1 and are stable between compactions: `intern` returns the existing id for a set seen before, `apply`/`derive` change a set through a `BorderChange`, `intern_all` interns a batch whole or not at all (a pen and its two wide-character variants never leave an orphan), and `compact` rewrites the table keeping only the live sets under ids `1..=n` and returns the old-to-new map. A compaction is always followed by a full repaint, so no consumer ever observes an id change. The id is 32 bits where the reference implementation uses 16, so a larger table never changes a persisted format.

**The pen.** The pen is a border id in `TextAttributes::border_id`, saved and restored through `SavedCursorState::saved_border_id`. Every path that builds or blanks a cell reads it where it works: printing and wide-character handling in `terminal/write.rs`, and the erase and edit functions in `grid/erase.rs` and `grid/edit.rs`, whose `*_with_pen` forms take the pen beside the background color (BCE) so that an empty pen behaves exactly as before. The masked pair a wide character stores on its two halves is interned with the pen and cached in `BorderState`, so it is derived once per pen, not per printed character. `Cell::is_empty()` is false for a bordered blank, so trimming and `row_used` bookkeeping treat one as content.

**The two switches.** `BorderState` in `terminal/state.rs` also holds `enabled` and `features`, the two host-configuration switches behind `Terminal::set_cell_borders` and `Terminal::set_cell_border_features`. They are not state learned from the stream: they survive RIS and a snapshot restore and are never serialized. Off by default, the DCS dispatcher in `sequences/dcs/` classifies `1 + b` by parameter, intermediate and final together, caps its payload at 256 bytes, and discards the command; on, the handler answers `cell-border;q` from the feature list into `response_buffer` (so the reply precedes the DA1 reply) and hands pen and rectangle commands to `Terminal::apply_cell_border`. Storing and advertising are separate questions on purpose: a `Terminal` that only mirrors bytes stores borders and never answers.

**Reclamation.** The table is capped at 65,535 sets. When a command needs a new set and the table is full, `border_reclaim.rs` marks every id a cell of either grid, the pen, the saved pen or a cached wide pair still references, compacts the table, remaps every holder and marks both grids for a full repaint, and the command retries once. A sweep is linear in the number of cells and an application can trigger it on purpose, so it is limited to one per parse pass and one per second; between allowed sweeps a full table refuses new sets and existing sets keep working.

**Geometry engine.** `border_geometry(sink, set, neighbors, cell_width, cell_height)` is a pure function of a cell's set, its four neighbours' sets (`BorderNeighbors`) and the cell size in device pixels. It resolves shared edges, plans joins and arcs, and emits `BorderRect` values, not in drawing order, each with a `BorderPaint` and a coverage alpha; the renderer sorts them by `BorderRect::layer()` into `OutsideFill`, `BelowText` and `AboveText`. Coordinates are relative to the cell's top-left and a centred stroke straddles the edge, so rectangles may be negative or overflow the cell and the caller clips to the viewport. Cell dimensions are clamped to `MAX_CELL_PIXELS` (256). This engine is the single source of drawing rules for every rasteriser; a port (such as a TypeScript one) is pinned to `fixtures/geometry_golden.json`, generated from it.

**Screenshot layering.** `screenshot::render_grid_with_borders` collects every rectangle the grid's bordered cells draw, bucketed by layer. When any border is drawn the draw runs in fixed layers, because a strictly per-cell order cannot satisfy the protocol: every cell background, then outside fills, below-text strokes, glyphs and their decorations, the block cursor, above-text strokes, graphics, and any non-block cursor. Neighbours come from the displayed rows only, so a view taken at a scroll offset joins nothing to the lines just outside it. When no border is drawn the layers are empty and the renderer keeps its per-cell order, which makes a border-free screen render pixel for pixel as before.

**Snapshot format.** `TerminalSnapshot` carries `border_sets` (the table in id order, omitted when empty), `border_id` (the pen, omitted when 0) and `saved_border_id` (omitted when 0), and `CellSerde` carries `border_id` omitted when 0, so a file written before borders existed is byte-identical. `sealed_zone` (omitted when none) names the primary zone `ED 2` cut and whether it had finished: a file written before it was recorded decodes without it, restore drops it when the zone it names is not in the snapshot, and new zones take ids above the restored ones. Restore installs the table first through `BorderStore::from_sets`, which rejects a table that holds the empty set or more than the cap and remaps duplicate sets, then clamps every out-of-range id to 0. The file is not trusted and restore never panics. The two switches are not part of the snapshot.

**Carried by the styled ANSI export.** `grid/export.rs` has border-aware twins of its styled exporters (`export_styled_buffer_with_borders`, `export_visible_screen_styled_with_borders`, `export_visible_screen_styled_lines_with_borders`, `export_scrollback_styled_with_borders`), and the terminal-level exports in `terminal/semantic_snapshot.rs` use them, so the replay sequence, the styled screen and the ANSI scrollback emit `cell-border` pen commands. `cell_borders/encode.rs` writes the protocol: `encode_pen_transition` (with `pen_transition_is_lossy` flagging the one transition pen commands cannot express, which the exporter handles with SGR 0 and a re-sent style), `encode_pen_reset`, `encode_paint` and `wide_pen`. Python and C expose border masks. par-mux attach redraws borders on capable hosts, and the streaming server sends border state to viewers that declare support. The bundled web client does not declare support, and SVG screenshots do not draw borders.

## ANSI Sequence Processing

The terminal uses the VTE crate for parsing ANSI escape sequences:

```mermaid
graph LR
    A[Input bytes]
    B[VTE Parser]
    C[Perform callbacks]
    D[Terminal state updates]

    A --> B
    B --> C
    C --> D

    classDef external fill:#4a148c,stroke:#9c27b0,stroke-width:2px,color:#ffffff
    classDef primary fill:#e65100,stroke:#ff9800,stroke-width:3px,color:#ffffff
    classDef info fill:#0d47a1,stroke:#2196f3,stroke-width:2px,color:#ffffff
    classDef active fill:#1b5e20,stroke:#4caf50,stroke-width:2px,color:#ffffff
    class A external
    class B primary
    class C info
    class D active
```

The `Terminal` struct implements the `Perform` trait with these methods:

- `print(char)`: Handle printable characters
- `execute(byte)`: Handle C0 control codes (newline, tab, etc.)
- `csi_dispatch()`: Handle CSI sequences (cursor movement, colors, etc.)
- `osc_dispatch()`: Handle OSC sequences (terminal title, etc.)
- `esc_dispatch()`: Handle ESC sequences (charset selection, etc.)
- `dcs_hook()`, `dcs_put()`, `dcs_unhook()`: Handle DCS sequences (Sixel graphics, XTGETTCAP, DECRQSS, cell borders)

## Data Flow

```mermaid
graph TD
    A[Python Code / Rust embedder / C FFI caller]
    B[PyO3 Bindings<br/>src/python_bindings/]
    C[Terminal::process<br/>crates/par-term-emu-core/src/terminal/mod.rs]
    K[Kitty APC Pre-filter<br/>crates/par-term-emu-core/src/terminal/apc_filter.rs]
    D[VTE Parser]
    E[Perform Trait Methods<br/>crates/par-term-emu-core/src/terminal/sequences/]
    CB[Cell border store and pen<br/>crates/par-term-emu-core/src/cell_borders/, terminal/border_reclaim.rs]
    F[Grid/Cursor Updates<br/>crates/par-term-emu-core/src/grid/mod.rs, crates/par-term-emu-core/src/cursor.rs]
    G[State Changes]
    H[Python API queries<br/>src/python_bindings/]
    O[Observer callbacks<br/>crates/par-term-emu-core/src/terminal/observer.rs]
    S[Streaming server<br/>src/streaming/]
    X[C FFI consumers<br/>src/ffi.rs]

    A --> B
    B --> C
    C --> K
    K --> D
    D --> E
    E --> CB
    E --> F
    CB --> F
    F --> G
    G --> H
    H --> A
    G --> O
    G --> S
    G --> X

    classDef external fill:#4a148c,stroke:#9c27b0,stroke-width:2px,color:#ffffff
    classDef info fill:#0d47a1,stroke:#2196f3,stroke-width:2px,color:#ffffff
    classDef primary fill:#e65100,stroke:#ff9800,stroke-width:3px,color:#ffffff
    classDef database fill:#1a237e,stroke:#3f51b5,stroke-width:2px,color:#ffffff
    classDef neutral fill:#37474f,stroke:#78909c,stroke-width:2px,color:#ffffff
    classDef active fill:#1b5e20,stroke:#4caf50,stroke-width:2px,color:#ffffff
    classDef success fill:#2e7d32,stroke:#66bb6a,stroke-width:2px,color:#ffffff
    classDef filter fill:#880e4f,stroke:#c2185b,stroke-width:2px,color:#ffffff
    class A,S external
    class B,H info
    class C primary
    class D database
    class E,O,X neutral
    class CB database
    class F active
    class G success
    class K filter
```

The Kitty APC pre-filter runs before the `vte` parser because `vte` does not expose APC payloads to `Perform` (see ANSI Sequence Processing). Observer callbacks (`crates/par-term-emu-core/src/terminal/observer.rs`), the streaming server (`src/streaming/`), and the C FFI surface (`src/ffi.rs`) all consume terminal state changes in addition to the Python API queries. Observers are fed from the `EventBroker` queue at the end of `process()`/`resize()`, or by the caller after it releases its lock when it used the `_deferred` variants. The grid and terminal live in the `par-term-emu-core` member; the PyO3 bindings, streaming server, and FFI live in the root crate.

## Python Bindings

The Python bindings live in the root crate under `src/python_bindings/`. `src/python_bindings/terminal/` is a directory containing `mod.rs` (the `PyTerminal` struct, constructor, and any methods not yet split out) plus themed `*_api.rs` files, each a separate `#[pymethods] impl PyTerminal` block covering one feature area (`ls src/python_bindings/terminal/` for the current set):

- `badge_api.rs` - OSC 1337 badge format + semantic snapshots
- `bookmark_api.rs` - Bookmarks
- `clipboard_api.rs` - OSC 52 clipboard + clipboard history/slots
- `color_api.rs` - Color/appearance getters-setters, rendering hints
- `file_transfer_api.rs` - Kitty/iTerm2 file transfer tracking
- `image_api.rs` - Inline image queries
- `input_api.rs` - Key-input encoding (`encode_key`) through the shared `keyboard.rs` encoder (ENH-028)
- `metrics_api.rs` - Performance metrics, frame timings
- `mouse_api.rs` - Mouse event recording and history
- `notification_api.rs` - OSC 9/777 notifications
- `recording_api.rs` - Session recording export (asciicast/JSON)
- `scrollback_api.rs` - Scrollback export and stats
- `search_api.rs` - Text/regex search, content detection
- `selection_api.rs` - Selection management
- `shell_integration_api.rs` - OSC 133 shell integration extended features
- `text_api.rs` - Text extraction utilities
- `trigger_api.rs` - Trigger registration and matching

The split is a relocation out of a single monolithic `#[pymethods]` block; all methods resolve on the same `Terminal` Python class because Rust allows multiple `impl` blocks for one type (pyo3's `multiple-pymethods` feature).

**Surface freeze (ARC-001).** `Terminal` (389 methods) and `PtyTerminal` (206) do not grow. New API areas ship as separate pyclasses with their own cohesive surface, following `ScreenshotConfig`, `StreamingConfig`, `WidthConfig`, `Macro`, and the `types/` data classes, and are reached from `Terminal` through at most one accessor. `make api-surface-check` (`scripts/check_api_surface.py`, part of `checkall`) counts the unique non-dunder methods of both classes in `_native.pyi` and fails when a count exceeds its baseline, or drops without the baseline being lowered to match. The Rust `Terminal` struct carries the same ratchet on its field count: `make terminal-fields-check` (`scripts/check_terminal_fields.py`) fails when a new top-level field lands instead of a `terminal/state.rs` sub-struct. Splitting the existing flat surface into per-area classes is a long-term roadmap item, not done yet.

Other submodules:
- `pty.rs` - `PyPtyTerminal` (`inner: PtySession`), the PTY-backed class. It reaches the `Terminal` through `PtySession`'s `Arc<RwLock<Terminal>>` rather than owning it directly.
- `cell_borders.rs` - The module-level cell-border switches: because the classes are frozen (ARC-001), the two host-configuration switches (`Terminal::set_cell_borders`, `Terminal::set_cell_border_features`) ship as free functions, the way the width and color helpers do.
- `common.rs` - Shared Terminal-access macros (ARC-003/QA-001): a family of `impl_terminal_*!` macros (getters, setters, color setters, Sixel/Kitty graphics, recording, search/selection, exports, screenshots, and more) generate identical methods for both `PyTerminal` and `PyPtyTerminal` from one body, via the `TerminalAccess` trait that abstracts over "owns a `Terminal` directly" vs. "reaches it through an `Arc<RwLock<Terminal>>`". This is why most methods appear on both classes without duplicated code. List the families with `grep -n 'macro_rules! impl_terminal_' src/python_bindings/common.rs`.
- `screenshot_config.rs` - `PyScreenshotConfig` (`ScreenshotConfig`), a reusable options object for `screenshot_config()`/`screenshot_to_file_config()` so callers don't repeat 16+ keyword args per call (QA-005, added 0.43.0)
- `types/` - Data types directory (formerly a single ~4,000-line `types.rs`, now split by domain: `clipboard.rs`, `color.rs`, `graphics.rs`, `metrics.rs`, `mouse.rs`, `notification.rs`, `recording.rs`, `screen.rs`, `selection.rs`, `shell.rs`, `trigger.rs`, with `mod.rs` re-exporting every `Py*` type so `python_bindings::types::PyX` and the crate-level re-exports are unchanged). Holds PyAttributes, PyScreenSnapshot, PyShellIntegration, PyGraphic, PyTmuxNotification, PySearchMatch, PyDetectedItem, PySelection, PyScrollbackStats, PyBookmark, PyPerformanceMetrics, and many more.
- `enums.rs` - Enum types (PyCursorStyle, PyUnderlineStyle, PySelectionMode, PyWidthConfig, and more)
- `observer.rs` - `PyCallbackObserver`/`PyQueueObserver`, bridging the Rust `TerminalObserver` trait to Python callables/`asyncio.Queue`
- `streaming.rs` - `StreamingServer`/`StreamingConfig` Python bindings (requires the `streaming` feature)
- `conversions.rs` - Type conversions and parsing utilities
- `color_utils.rs` - Python bindings for color manipulation utilities:
  - Perceived brightness and luminance calculations
  - Contrast adjustment (iTerm2-compatible)
  - Color space conversions (RGB ↔ HSL)
  - WCAG compliance testing (AA/AAA)
  - Color mixing, lightening, darkening
  - Saturation and hue adjustment
  - Complementary color generation
  - Hex color conversion
  - ANSI 256-color conversion

The main Python module is defined in `src/lib.rs`, which exports the `_native` module. Class/function counts drift with every feature addition — get the current numbers with:

```bash
grep -c 'm.add_class::<' src/lib.rs      # registered classes
grep -c 'm.add_function' src/lib.rs      # registered free functions
```

```rust
#[pyclass(name = "Terminal")]
pub struct PyTerminal {
    pub(crate) inner: crate::terminal::Terminal,
    observer_callbacks: Vec<(u64, CallbackSlot)>, // For the garbage collector
}
```

All public methods are wrapped with `#[pymethods]` and provide:

- Type conversion (Rust ↔ Python)
- Error handling (Result → PyResult)
- Pythonic API design

## Memory Management

- **Rust Side**: Owned data structures with automatic memory management
- **Python Side**: Python objects wrapping Rust data
- **Zero-copy**: Where possible, data is referenced rather than copied
- **Scrollback**: Limited by `max_scrollback` to prevent unbounded growth

## Performance Considerations

### Efficient Grid Storage

- Flat Vec for cache-friendly access
- Row-major order for sequential line access
- Minimal allocations during normal operation

### ANSI Parsing

- VTE crate provides fast, zero-allocation parsing
- State machine approach for streaming input

### Python Boundary

- Minimize Python/Rust crossings
- Batch operations where possible
- Return references instead of copying when safe

## Extension Points

### Adding New ANSI Sequences

1. Add handler in the appropriate sequence module:
   - CSI sequences: `crates/par-term-emu-core/src/terminal/sequences/csi/` (directory: `mod.rs` plus per-topic files `color_stack.rs`, `cursor.rs`, `edit.rs`, `erase.rs`, `keyboard.rs`, `mode.rs`, `report.rs`, `scroll.rs`, `style.rs`, `window.rs`)
   - OSC sequences: `crates/par-term-emu-core/src/terminal/sequences/osc/` (directory: `mod.rs` plus per-topic files `clipboard.rs`, `color.rs`, `image.rs`, `iterm.rs`, `notify.rs`, `pointer.rs`, `shell.rs`, `title.rs`)
   - ESC sequences: `crates/par-term-emu-core/src/terminal/sequences/esc.rs`
   - DCS sequences: `crates/par-term-emu-core/src/terminal/sequences/dcs/` (directory: `mod.rs` plus `query.rs`, `sixel.rs`, `cell_border.rs`)
2. Prefer a capability-scoped free function that takes only the sub-structs it touches (see [Terminal](#5-terminal)); update grid/cursor state as needed
3. Add tests (each sequence directory has a sibling `tests.rs`)

### New Color Formats

1. Add variant to `Color` enum in `crates/par-term-emu-core/src/color.rs`
2. Implement `to_rgb()` conversion
3. Update color handling in `crates/par-term-emu-core/src/terminal/sequences/csi/style.rs`

### Additional Cell Attributes

1. Add flag to `CellFlags` in `crates/par-term-emu-core/src/cell.rs`
2. Update SGR handling in `crates/par-term-emu-core/src/terminal/sequences/csi/style.rs`
3. Expose in Python API if needed (in `src/python_bindings/`)

## Testing Strategy

### Test Coverage

**Running the test suites:**
- **Rust tests:** run `make test-rust`. It runs every package and feature set: the root (with `ffi`, `python-test`, `serde`, the mux re-export, and the mux-backed streaming tests), the full `par-mux` member suite, and the `par-term-emu-core` member suites. A root `cargo test` alone runs only the root package, so it no longer covers the core's unit tests.
- **Python tests:** run `uv run pytest tests/` (or `make test-python`) to see the current count.
  - PTY tests excluded in CI (hang in automated environments)
  - All tests run locally for comprehensive validation
- Test counts grow with every PR; run the commands above rather than relying on a number printed here.

### Rust Tests

- **Unit tests** in each module, increasingly in sibling `tests.rs` files or `tests/` directories (for example `crates/par-term-emu-core/src/terminal/tests/`)
- **Integration tests**:
  - Root `tests/`: emoji and grapheme handling (`test_skin_tone_modifiers.rs`, `test_zwj_sequences.rs`, `test_flag_emoji.rs`), streaming (`test_streaming.rs`, `test_ws_smoke.rs`), triggers, coprocesses, FFI allocation, and `mux_feature_isolation.rs`
  - `crates/par-mux/tests/`: the par-mux daemon, CLI, attach client, hooks, reattach, and restart suites (PTY-spawning, run serialized)
- **Golden wire test**: `src/streaming/proto_golden_tests.rs` (see [Streaming Module](#6-supporting-modules))
- **Property-based tests** for invariants (using `proptest` crate)
- **PyO3 configuration:** root tests run with `--no-default-features --features pyo3/auto-initialize`
  - The `extension-module` feature prevents linking during tests
  - Must use `auto-initialize` feature for test environment
  - Single member test: `cargo test -p par-term-emu-core --lib test_name`

### Python Tests

- **API contract tests** validating Python bindings behavior
- **Example-based tests** covering common use cases
- **Edge case handling** for error conditions and boundary cases
- **Timeout protection:** 90-second hang guard per test (configured in pyproject.toml)
- **PTY tests** excluded in CI (hang in automated environments), run locally by `make test` and `make test-pty`:
  - `test_pty.py`, `test_ioctl_size.py`, `test_pty_screenshot.py`
  - `test_pty_resize_sigwinch.py`, `test_nested_shell_resize.py`

## Implemented Features

The terminal emulator includes comprehensive VT100/VT220/VT320/VT420 compatibility with modern protocol support:

### Core Features

1. **Alt Screen Buffer** - Fully implemented with modes 47, 1047, 1049
2. **Tab Stops** - Complete tab stop management (HTS, TBC, CHT, CBT)
3. **Line Wrapping** - Auto-wrap mode (DECAWM) with delayed wrap
4. **Hyperlinks** - Full OSC 8 hyperlink support with deduplication
5. **Sixel Graphics** - Complete Sixel implementation with half-block rendering
6. **Wide Character Support** - Unicode, emoji, and CJK characters

### Modern Protocols

1. **Mouse Tracking** - All modes (Normal, Button, Any) and encodings (SGR, UTF-8, URXVT)
2. **Bracketed Paste** - Mode 2004 for safe paste handling
3. **Synchronized Updates** - Mode 2026 for flicker-free rendering
4. **Kitty Keyboard Protocol** - Enhanced keyboard reporting with flag management
5. **Shell Integration** - OSC 133 for prompt/command/output markers
6. **Clipboard** - OSC 52 read/write with security controls
7. **Pointer Shape** - OSC 22 pointer-shape request and reset (capped name length)

### VT Compatibility

- VT100/VT220/VT320 - Complete compatibility
- VT420 - Rectangle operations (DECFRA, DECCRA, DECSERA)
- Left/Right Margins - DECLRMM/DECSLRM support
- Cursor Styles - DECSCUSR with all styles
- Device Queries - DA, DSR, CPR, DECRQM

## Future Enhancements

### Potential Improvements

1. **Performance**: SIMD optimizations for bulk cell operations
2. **Character Sets**: G2/G3 designation and single shifts (G0/G1 with SO/SI and the DEC line-drawing set are implemented in `CharsetState`; low priority, since UTF-8 handles most cases)

### API Enhancements

1. **Cell Iterators**: Efficient row/region iteration without copying
2. **Async Support**: Fully async Python API for non-blocking operation

Already delivered from earlier versions of this list: Unicode normalization (`unicode_normalization_config.rs`), a change-detection API for incremental rendering (per-consumer damage via `dirty_rows_since` and scroll-aware `scroll_damage_since`, see [Grid](#4-grid)), and push-based event callbacks (the Rust `TerminalObserver` trait, with `PyCallbackObserver`/`PyQueueObserver` for Python and an `asyncio.Queue` bridge).

## Screenshot Module

### Architecture (`crates/par-term-emu-core/src/screenshot/`)

The screenshot module provides high-quality rendering of terminal content to various image formats. It lives in the `par-term-emu-core` member behind the `screenshot` feature, which the `python` and `python-test` features enable. Since 0.54.0 it is opt-in for the headless `sim` profile: render-capable `sim` embedders add `features = ["sim", "screenshot"]`.

#### Entry Points

The API is a set of free functions in `screenshot/mod.rs`; the `Terminal::screenshot*` forwarding methods were removed in 0.55.0.

- `render_terminal(&Terminal, ScreenshotConfig, scrollback_offset)` / `save_terminal(..)` - render a terminal's grid, cursor, cell borders, and inline graphics to bytes or a file, applying the terminal's theme colors to the config
- `render_grid(..)` / `save_grid(..)` - the lower-level form over a bare `Grid`, optional cursor, and graphics slice; draws no cell borders
- `render_grid_with_borders(grid, cursor, graphics, borders, default_fg, config)` - the border-aware lower-level form: `borders` is the `BorderStore` the cells' border ids index and `default_fg` is the color a stroke's `fg` color resolves to. A screen with no bordered cell renders exactly what `render_grid` renders

`PtySession` forwards to `render_terminal` under a read lock (`pty_session/query.rs`). The Python `screenshot`, `screenshot_to_file`, `screenshot_config`, and `screenshot_to_file_config` methods come from the `impl_terminal_screenshot_methods!` macro in `src/python_bindings/common.rs`, so both `Terminal` and `PtyTerminal` share them. SVG output carries the cell backgrounds and text, without the cursor, borders or graphics.

#### Components

1. **Configuration** (`config.rs`)
   - **Purpose**: Screenshot configuration and format options
   - **Features**:
     - Image format selection (PNG, JPEG, BMP, SVG)
     - Font size and padding configuration
     - Sixel rendering mode options (Disabled, Pixels, HalfBlocks)
     - Quality settings for lossy formats (1-100 for JPEG)
     - Font multipliers (line height, character width)
     - Scrollback buffer inclusion
     - Cursor rendering options
     - Theme colors (link, bold, cursor guide, badge, match, selection)
     - Bold brightening and custom bold color support
     - Minimum contrast adjustment (0.0-1.0, iTerm2-compatible)
     - Faint text alpha control (dim strength, 0.0-1.0)

2. **Font Cache** (`font_cache.rs`)
   - **Library**: Swash (pure Rust font library)
   - **Purpose**: Loads and caches font glyphs for efficient rendering
   - **Features**:
     - Embedded JetBrains Mono font (no external dependencies)
     - Embedded Noto Emoji font for emoji support
     - Automatic emoji font fallback (Apple Color Emoji, Segoe UI Emoji), with a search of the later fonts for a glyph the selected one lacks
     - Color emoji rendering with RGBA output
     - Glyph caching for performance (by character, size, bold, italic; shaped glyphs by glyph ID, font and bold)
     - Synthetic bold and italic; combining marks drawn over their base
     - Glyph-by-ID rendering for shaped text
   - **Embedded Fonts**: `JetBrainsMono-Regular.ttf`, `NotoEmoji-Regular.ttf`

3. **Text Shaper** (`shaper.rs`)
   - **Library**: Swash (pure Rust text shaping and font rendering)
   - **Purpose**: Shapes runs of emoji cells, so that multi-codepoint sequences such as flags become one glyph. Other text is rasterized character by character, and ligatures are not drawn
   - **Features**:
     - Flags from pairs of Regional Indicators (🇺🇸 🇨🇳 🇯🇵), skin-tone emoji and ZWJ sequences
     - Shapes with the emoji font only, at the font size, so offsets and advances are in pixels
     - Glyph output with cluster, offset, advance and attachment information
     - Pure Rust implementation (no C dependencies, no HarfBuzz)

4. **Renderer** (`renderer.rs`)
   - **Purpose**: Converts terminal grid to image pixels
   - **Features**:
     - Hybrid rendering: character-based (fast) + line-based shaping (complex emoji)
     - Shapes rows with flags, skin-tone or joined emoji (`row_needs_shaping`)
     - Full text attribute support (bold, italic, underline styles, colors)
     - Cursor rendering (block, underline, bar styles)
     - Sixel graphics rendering (pixels and half-block modes)
     - Alpha blending for smooth text and graphics
     - Pure Rust rendering pipeline (no C dependencies)

5. **Utilities** (`utils.rs`)
   - **Purpose**: Helper functions for screenshot rendering
   - **Features**:
     - Color conversion and blending utilities
     - Text measurement and positioning helpers
     - Regional Indicator detection for emoji flags

6. **Error Handling** (`error.rs`)
   - **Purpose**: Screenshot-specific error types
   - **Features**:
     - Comprehensive error variants for font, rendering, and encoding failures
     - Integration with standard error handling

7. **Format Support** (`formats/`)
   - **Modules**: `mod.rs`, `png.rs`, `jpeg.rs`, `bmp.rs`, `svg.rs`
   - **Raster formats**: PNG, JPEG, BMP (via `image` crate)
   - **Vector format**: SVG (custom implementation for scalable text)

8. **Lock-light rendering** (`snapshot.rs`)
   - **Purpose**: the capture path under `render_terminal` — reads the grid view, cursor, theme values, and graphics in one short pass so callers hold the terminal's lock for the capture, not for the encode

### Font Rendering Pipeline

```mermaid
graph TD
    A[Character Input]
    B[FontCache::get_glyph]
    C{Check cache?}
    D[Return cached glyph]
    E[Emoji detection<br/>Unicode range]
    F[Try main font<br/>JetBrains Mono]
    G{Empty or emoji?}
    H[Try emoji font]
    I[Swash rendering<br/>- Set pixel size<br/>- Render glyph<br/>- Handle color emoji]
    J[Cache result]
    K[Return CachedGlyph]

    A --> B
    B --> C
    C -->|Hit| D
    C -->|Miss| E
    E --> F
    F --> G
    G -->|Yes| H
    G -->|No| I
    H --> I
    I --> J
    J --> K

    classDef external fill:#4a148c,stroke:#9c27b0,stroke-width:2px,color:#ffffff
    classDef primary fill:#e65100,stroke:#ff9800,stroke-width:3px,color:#ffffff
    classDef warning fill:#ff6f00,stroke:#ffa726,stroke-width:2px,color:#ffffff
    classDef active fill:#1b5e20,stroke:#4caf50,stroke-width:2px,color:#ffffff
    classDef neutral fill:#37474f,stroke:#78909c,stroke-width:2px,color:#ffffff
    classDef info fill:#0d47a1,stroke:#2196f3,stroke-width:2px,color:#ffffff
    classDef database fill:#1a237e,stroke:#3f51b5,stroke-width:2px,color:#ffffff
    classDef filter fill:#880e4f,stroke:#c2185b,stroke-width:2px,color:#ffffff
    class A external
    class B primary
    class C,G warning
    class D,K active
    class E,J neutral
    class F info
    class H database
    class I filter
```

### Bitmap Font Handling

Color emoji fonts (like NotoColorEmoji) are bitmap-only fonts that:
- Cannot be scaled to arbitrary sizes
- Have fixed sizes (typically 32, 64, 72, 96, 109, 128, 136 pixels)
- Require special handling during size selection

The implementation automatically:
1. Attempts requested size
2. Falls back to closest available fixed size
3. Renders with swash's color emoji support
4. Outputs RGBA for consistent image processing

### Rendering Pipeline

```mermaid
graph TD
    A["screenshot::render_terminal"]
    B[Create Renderer<br/>FontCache + TextShaper + Config]
    C[For each grid row]
    D{Flag, skin tone or<br/>joined emoji?}
    E[Swash text shaping<br/>- Extract line text<br/>- Shape with TextShaper<br/>- Render positioned glyphs]
    F[Fast character rendering<br/>For each cell:<br/>- Resolve colors<br/>- Render background<br/>- Render character<br/>- Render decorations]
    G[Render Sixel graphics]
    H[Render cursor<br/>if visible]
    I[Encode to format<br/>PNG/JPEG/BMP/SVG]
    J[Return bytes]

    A --> B
    B --> C
    C --> D
    D -->|Yes| E
    D -->|No| F
    E --> G
    F --> G
    G --> H
    H --> I
    I --> J

    classDef primary fill:#e65100,stroke:#ff9800,stroke-width:3px,color:#ffffff
    classDef info fill:#0d47a1,stroke:#2196f3,stroke-width:2px,color:#ffffff
    classDef neutral fill:#37474f,stroke:#78909c,stroke-width:2px,color:#ffffff
    classDef warning fill:#ff6f00,stroke:#ffa726,stroke-width:2px,color:#ffffff
    classDef filter fill:#880e4f,stroke:#c2185b,stroke-width:2px,color:#ffffff
    classDef database fill:#1a237e,stroke:#3f51b5,stroke-width:2px,color:#ffffff
    classDef external fill:#4a148c,stroke:#9c27b0,stroke-width:2px,color:#ffffff
    classDef success fill:#2e7d32,stroke:#66bb6a,stroke-width:2px,color:#ffffff
    classDef active fill:#1b5e20,stroke:#4caf50,stroke-width:2px,color:#ffffff
    class A primary
    class B,I info
    class C neutral
    class D warning
    class E filter
    class F database
    class G external
    class H success
    class J active
```

### Text Shaping Pipeline (Flags, Skin Tones, ZWJ Emoji)

```mermaid
graph TD
    A[Line with a flag, skin tone<br/>or joined emoji detected]
    B[Take each run of<br/>adjacent emoji cells]
    C[Collect the run's text]
    D[TextShaper::shape_line]
    E[For each run:<br/>- Shape with swash and the emoji font<br/>- Extract glyph IDs + positions]
    F[For each cell's first and attached glyphs:<br/>- FontCache::get_glyph_by_id<br/>- Apply x_offset, y_offset<br/>- Render with alpha blending]
    G[Line rendered with<br/>its sequences joined]

    A --> B
    B --> C
    C --> D
    D --> E
    E --> F
    F --> G

    classDef warning fill:#ff6f00,stroke:#ffa726,stroke-width:2px,color:#ffffff
    classDef info fill:#0d47a1,stroke:#2196f3,stroke-width:2px,color:#ffffff
    classDef primary fill:#e65100,stroke:#ff9800,stroke-width:3px,color:#ffffff
    classDef database fill:#1a237e,stroke:#3f51b5,stroke-width:2px,color:#ffffff
    classDef filter fill:#880e4f,stroke:#c2185b,stroke-width:2px,color:#ffffff
    classDef external fill:#4a148c,stroke:#9c27b0,stroke-width:2px,color:#ffffff
    classDef active fill:#1b5e20,stroke:#4caf50,stroke-width:2px,color:#ffffff
    class A warning
    class B info
    class C primary
    class D database
    class E filter
    class F external
    class G active
```

## Dependencies

### Rust

The lists below cover the workspace as a whole. The terminal-side crates (`vte`, `unicode-width`, `portable-pty`, `regex`, `image`, `swash`) are dependencies of the `par-term-emu-core` member; the streaming and Python crates belong to the root; the multiplexer crates belong to `par-mux` (see [Crate Layout](#crate-layout)). Each crate's own `Cargo.toml` is authoritative.

**Core dependencies:**
- `pyo3` - Python bindings (optional, feature-gated; uses `multiple-pymethods` to allow the split `*_api.rs` impl blocks)
- `par-term-emu-derive` (path `derive/`) - Local proc-macro crate: `#[pyo3_get_all]` for the Python data classes (ARC-014) and `ProtoConvert` for the streaming conversions (ARC-006); built on `syn`, `quote` and `proc-macro2`
- `vte` - ANSI parser
- `unicode-width` - Character width calculation
- `portable-pty` - PTY support
- `base64` - Base64 encoding/decoding
- `bitflags` - Bit flag management
- `regex` - Regular expression support
- `serde` + `serde_json` + `serde_yaml_ng` - Serialization support
- `parking_lot` - Locks without poisoning (the PTY session's `RwLock<Terminal>`, the mux tree)
- `log` - Logging facade
- `lru`, `memchr`, `percent-encoding`, `smallvec`, `unicode-normalization`, `url` - General-purpose helpers: LRU caches, fast substring search, URL parsing and percent-encoding, small-vector spill, and the Unicode normalization behind the normalization config module

**Screenshot/rendering support:**
- `image` - Image encoding/decoding (BMP, GIF, ICO, JPEG, PNG, PNM, QOI, TGA with the version 2.0 footer, TIFF, WebP)
- `swash` - Pure Rust font rendering and text shaping with color emoji support

**Streaming server dependencies (optional, feature-gated):**
- `tokio` - Async runtime with full features
- `tokio-tungstenite` - WebSocket support
- `axum` - Web framework with WebSocket support
- `tower` + `tower-http` - HTTP middleware (fs, trace, cors)
- `tikv-jemallocator` - Allocator for the server (feature `jemalloc`, not on MSVC)
- `futures-util` - Future utilities
- `uuid` - UUID generation with v4 and serde support
- `clap` - CLI parsing with derive feature (binary-only, via `streaming-bin`)
- `anyhow` - Error handling (binary-only, via `streaming-bin`)
- `shell-words` - Splits a `--preset` command into its arguments (binary-only, via `streaming-bin`)
- `tracing` + `tracing-subscriber` - Logging (binary-only, via `streaming-bin`)
- `reqwest` - HTTP client with rustls-tls, for frontend downloads (binary-only, via `streaming-bin`)
- `flate2` + `tar` - zlib/gzip decompression for archive extraction (`tar` is binary-only, via `streaming-bin`) and Kitty graphics `o=z` payload decompression (core member)
- `prost` + `prost-build` - Protocol Buffers (`prost-build` only via `regenerate-proto`)
- `rustls` + `tokio-rustls` - TLS support
- `axum-server` - TLS server support
- `bcrypt` + `md-5` + `sha1` - HTTP Basic Auth hash verification (SEC-003; replaced the unmaintained `rustls-pemfile` per RUSTSEC-2025-0134)
- `sysinfo` - System resource statistics for `SystemStats` events (streamer) and pane child-process CPU samples (`par-mux`)
- `getrandom` - Random bytes for the page-login session cookie
- `subtle` + `zeroize` - Constant-time credential comparison and secret wiping
- `sha2` - Release-asset checksum verification (binary-only, via `streaming-bin`)
- `opentelemetry` + `opentelemetry_sdk` + `opentelemetry-otlp` - OTLP metrics export (feature `otel`, default off; the three release in lockstep, versions declared once in the workspace dependency table and compiled by the par-term-emu-core member's shared otel module)

**Self-update dependencies (`par-term-emu-core` member, feature `self-update`):**
- `sha2` + `semver` + `tempfile` + `minisign-verify` - Checksum-required release download, version comparison, atomic binary replacement, and detached-minisign release-signature verification for `self_update.rs`

**Multiplexer dependencies (`par-mux` member, optional, feature-gated):**
- `interprocess` - Unix socket / Windows named pipe transport (`mux`; the root also uses it for the streaming `MuxSessionFactory`)
- `toml` + `dirs` - Config file and per-user directories (`mux`)
- `toml_edit` - Comment-preserving in-place `config.toml` edits (`mux-bin`, `attach`)
- `crossbeam-channel` - The daemon tick's click wake instead of riding out the poll remainder (`mux`)
- `unicode-segmentation` - Grapheme boundaries in the attach client and popup titles
- `jsonc-parser` - Lenient JSONC parsing for the agent-settings files the `integrations/` installers merge into (`mux-bin`)
- `clap` + `clap_complete` - Daemon CLI and shell-completion generation (`mux-bin`)
- `nix` (Unix) and `widestring` + `windows-sys` (Windows) - Platform process and terminal calls (`mux`)
- `crossterm` + `ratatui` - The attach client's input and render-mode painting (`attach`)
- `zbus` + `futures-lite` - The logind shutdown inhibitor (Linux, `shutdown-inhibit`)
- `image` - Workspace dependency the pane unit tests reuse for a Kitty-retention PNG round-trip

**Development dependencies:**
- `pyo3` (features: auto-initialize) - Python test support
- `criterion` - Benchmarks (`make bench`)
- `proptest` - Property-based testing framework
- `tempfile` - Temporary file management for tests
- `minisign` - Signs throwaway release artifacts in the self-update tests

**Platform-specific:**
- `libc` - Unix system calls (Unix only)

> **Note:** See each crate's `Cargo.toml` for current version requirements

### Python

**Build and development tools:**
- `maturin` - Build system for PyO3 bindings
- `uv` - Fast Python package installer and resolver (recommended)

**Runtime dependencies:**
- None — screenshot rendering lives in Rust; `pillow` is optional via the `image` extra (screenshot tests, sixel examples)

**Testing:**
- `pytest` - Testing framework
- `pytest-timeout` - Test timeout protection (90-second default)
- `pytest-asyncio` - Async test support
- `pytest-cov` - Coverage reporting
- `websockets` - Client for the streaming tests
- `rich` - Terminal output in the development environment

**Code quality:**
- `ruff` - Linting and formatting
- `pyright` - Static type checking
- `pre-commit` - Git hook management

**Python version requirements:** 3.12, 3.13, 3.14

> **Note:** See `pyproject.toml` for current version requirements

> **Note**: This is a core library. For a full-featured TUI application built on this library, see the sister project [par-term-emu-tui-rust](https://github.com/paulrobello/par-term-emu-tui-rust) ([PyPI](https://pypi.org/project/par-term-emu-tui-rust/)), which uses the Textual framework.

## Build Process

### PyO3 Feature Configuration

The project uses conditional PyO3 feature compilation to support both production builds and testing:

**Features:** the authoritative list is `[features]` in [`Cargo.toml`](../Cargo.toml), and [RUST_USAGE.md](RUST_USAGE.md#feature-flags) describes each feature. The PyO3 split this section is about:

- `python` (default) enables `pyo3` with `pyo3/extension-module`, which wheels need: the extension must not link libpython.
- `python-test` enables the same bindings with `pyo3/auto-initialize` instead, so `cargo test` can link a real interpreter.
- The `pyo3` dev-dependency also enables `auto-initialize` for Rust tests.
- Binary targets are gated by `required-features`: `par-term-streamer` (root) needs `streaming-bin`, and `par-mux` (in `crates/par-mux`) needs the member's `mux-bin`.

**Build commands:**
- **Development build:** `make dev` (runs `maturin develop --release` with the `extension-module` feature; `pyproject.toml` adds the streaming features)
- **Running Rust tests:** `make test-rust` (all packages; see [Testing Strategy](#testing-strategy))
- **Production wheels:** `maturin build --release --locked` (uses default features with `extension-module`)
- **Streaming server binary:** `cargo build --release --bin par-term-streamer --no-default-features --features streaming-bin`
- **Multiplexer daemon:** `cargo build -p par-mux --bin par-mux --features mux-bin` (add `attach` for the attach client; install recipes in [MUX.md](MUX.md))

> **Warning:** Never run `cargo build` directly for PyO3 modules. Always use `maturin develop` or the `make dev` target to ensure proper Python integration.

**Why these features:**
- **`extension-module`:** Tells linker NOT to link against libpython (correct for Python extensions)
- **`auto-initialize`:** Initializes Python interpreter for Rust tests (required for `cargo test`)
- **Default feature:** Enables `extension-module` automatically for production builds
- **Test override:** Uses `--no-default-features` to disable `extension-module` during testing

### Build Flow

```mermaid
graph TD
    A[Source Code .rs]
    B[Rust Compiler]
    C[Shared Library<br/>.so / .dll / .dylib]
    D[Maturin Packaging]
    E[Python Wheel .whl]
    F[Installation]

    A --> B
    B --> C
    C --> D
    D --> E
    E --> F

    classDef external fill:#4a148c,stroke:#9c27b0,stroke-width:2px,color:#ffffff
    classDef primary fill:#e65100,stroke:#ff9800,stroke-width:3px,color:#ffffff
    classDef info fill:#0d47a1,stroke:#2196f3,stroke-width:2px,color:#ffffff
    classDef database fill:#1a237e,stroke:#3f51b5,stroke-width:2px,color:#ffffff
    classDef success fill:#2e7d32,stroke:#66bb6a,stroke-width:2px,color:#ffffff
    classDef active fill:#1b5e20,stroke:#4caf50,stroke-width:2px,color:#ffffff
    class A external
    class B primary
    class C info
    class D database
    class E success
    class F active
```

## Continuous Integration

### CI/CD Pipeline

The project uses GitHub Actions. `.github/workflows/ci.yml` is authoritative; this is a summary. It triggers on `pull_request`, `workflow_dispatch` and pushes to `main`. A push to `main` runs only Version Check and the Linux mux job. The self-hosted runner takes the Linux mux job only for pushes to and dispatches on the protected `main`; pull requests and other branches use GitHub-hosted runners. Pull requests run a reduced matrix (Ubuntu, Python 3.14), and a manual dispatch runs the full matrix (Ubuntu, macOS, Windows, Python 3.12 to 3.14) unless its `os-scope` input names one platform. Every job depends on Version Check, which runs first.

#### Version Check Job
- **Platform:** Ubuntu only
- **Purpose:** Verifies the version string is consistent across `Cargo.toml`, `pyproject.toml`, and `python/par_term_emu_core_rust/__init__.py`, that the root's derive dependency spec matches `derive/Cargo.toml` (ARC-008), and that the `par-term-emu-core` and `par-mux` members stay in lockstep with the root version, with exact `=X.Y.Z` pins on every in-workspace dependency edge (ARC-007, `scripts/check_core_version.py`).

#### Test Job
- **Steps:**
  1. Build the extension (`maturin develop --release --locked`), check the `_native.pyi` stub ships and type-checks, then regenerate it and fail on drift (ARC-001)
  2. Root Rust tests with `ffi`, root streaming tests, and the `python-test` binding tests
  3. `par-term-emu-core` member tests (`cargo test -p par-term-emu-core ...`)
  4. Python tests: `pytest tests/ -v`, with the PTY family excluded (`test_pty.py`, `test_ioctl_size.py`, `test_pty_resize_sigwinch.py`, `test_nested_shell_resize.py`, `test_pty_screenshot.py`) because hosted runners hang on PTY I/O

#### Mux Test Job
- **Purpose:** The multiplexer suites, run with `cargo nextest --profile ci` at a bounded concurrency (8 tests at once from `.config/nextest.toml`; the `par-mux` suite uses 4)
- **Steps:** build the headless `sim` profile and assert it pulls no runtime, auth, or protobuf dependencies; run the full `par-mux` member suite with `attach`; run the root with the mux re-export on; run the `par-term-emu-core` member under the mux feature set; run the mux-backed streaming tests (the `src/streaming` modules in the Makefile's `MUX_STREAMING_TESTS`)

#### Lint Job
- **Platform:** Ubuntu only, Python 3.14
- **Checks:**
  - Rust formatting: `cargo fmt --all -- --check`
  - Rust clippy, with `-D warnings`, on the root (all features including `attach`) and separately on each member (`-p par-term-emu-core`, `-p par-mux`) because a root run lints only the root package
  - Python: `ruff format --check`, `ruff check`, `pyright`
  - Doc links and anchors: `lychee --offline --include-fragments` over `docs/*.md` and the top-level guides (same scope as `make doc-links-check`)

#### Build Job and web_term Drift Gate
- **Build wheels:** `maturin build --release --locked` on Ubuntu, macOS, and Windows with Python 3.14; wheels are uploaded as artifacts
- **web_term/ drift gate:** rebuilds `web-terminal-frontend/` and fails when the committed `web_term/` static export differs; runs on every pull request (and on `'all'`/default dispatches) so a frontend edit without `make web-build-static` cannot land silently (ARC-007)

#### Other Jobs
- **Feature matrix (`features`)**: `make check-features` through cargo-hack builds the library across feature combinations (dispatch only)
- **Agent-state wire-test harness (`integrations-test`)**: runs the vitest suite for the agent-state extensions under `crates/par-mux/integrations/` (`bun install --frozen-lockfile`, `bun run test`; local equivalent `make test-integrations`, part of `checkall`) on every pull request and on `'all'`/default dispatches
- **FFI header + surface drift (`ffi-drift`)**: regenerates `include/terminal_core.h` with a pinned cbindgen and fails when the committed header, the exported surface, or its FFI_GUIDE.md coverage drifts (runs on every trigger except a push)
- **iOS xcframework (`xcframework`)**: builds the C FFI staticlib for iOS with a header smoke-compile and link probe (dispatch only; the shipping artifact is produced by `deployment.yml`)

### Running Checks Locally

```bash
# The fast local gate: non-mutating (fmt --check, clippy, ruff, pyright via lint-check),
# plus the doc gates (links, path citations, mux docs, caps table, env docs), the FFI
# header/surface, version/lockstep, surface-ratchet (api-surface, terminal-fields,
# handler-surface, mux-lock-sites), mux-schema/completions, and stub gates, and the
# full test suites
make checkall

# Auto-fixers
make lint          # Rust clippy --fix + cargo fmt
make lint-python   # ruff format + ruff check --fix + pyright

# Individual suites
make test-rust     # All Rust packages and feature sets
make test-python   # Python tests (rebuilds first)
```

### Pre-commit Hooks

The project uses `pre-commit` hooks to enforce quality standards (`.pre-commit-config.yaml` is authoritative). Install with:

```bash
make pre-commit-install  # or: uv run pre-commit install
```

**Hooks enabled:**
- Secret scanning (`gitleaks`)
- Trailing whitespace removal, end-of-file fixing, mixed line endings
- YAML/TOML syntax checking, large file and merge conflict detection
- Rust formatting (`cargo fmt --all`)
- Rust linting (`cargo clippy`) on the root, the `par-term-emu-core` member, the `par-mux` member, and the `attach` feature set
- Rust tests on the root (`cargo test --lib --no-default-features --features pyo3/auto-initialize,ffi`), the core member (`cargo test -p par-term-emu-core --lib --features ffi`), and the streaming+mux feature combo (`cargo-test-streaming-mux`)
- Python formatting (`ruff format`)
- Python linting (`ruff check --fix`)
- Python type checking (`pyright`)

## Debugging

### Rust Side

Core diagnostics go through the `log` facade (target `LOG_TARGET` in `crates/par-term-emu-core/src/debug.rs`), so an embedder's own logger receives them. The optional file sink is controlled by `DEBUG_LEVEL` (0 or unset: off, 1: errors, 2: info, 3: debug, 4: trace) and writes `par_term_emu_core_rust_debug_rust_{pid}.log` to the system temp directory.

```bash
# Write core debug output to the temp-dir log file
DEBUG_LEVEL=3 cargo test -p par-term-emu-core --lib test_name

# Use rust-lldb/gdb
rust-lldb target/debug/test_binary
```

### Python Side

```python
# Inspect terminal state
print(repr(term))
print(term.content())
print(term.cursor_position())

# Check individual cells
for row in range(term.size()[1]):
    for col in range(term.size()[0]):
        char = term.get_char(col, row)
        print(f"({col},{row}): {char}")
```

## Contributing

When contributing, please:

1. Add tests for new features
2. Update documentation
3. Follow Rust style guidelines (`cargo fmt --all`)
4. Pass the lint gate (`make lint-check`, which runs clippy on the root and on each workspace member; a bare `cargo clippy` covers only the root package)
5. Ensure Python API remains intuitive

## References

- [VTE Crate Documentation](https://docs.rs/vte/) - ANSI parser library
- [PyO3 Guide](https://pyo3.rs/) - Rust-Python bindings
- [xterm Control Sequences](https://invisible-island.net/xterm/ctlseqs/ctlseqs.html) - Comprehensive reference
- [ANSI Escape Sequences](https://en.wikipedia.org/wiki/ANSI_escape_code) - Wikipedia overview
- [VT100 Reference](https://vt100.net/) - Historical VT100 documentation

## Related Documentation

- [VT_TECHNICAL_REFERENCE.md](VT_TECHNICAL_REFERENCE.md) - Complete VT feature support matrix and implementation details
- [ADVANCED_FEATURES.md](ADVANCED_FEATURES.md) - Advanced features guide
- [CONFIG_REFERENCE.md](CONFIG_REFERENCE.md) - Terminal configuration reference
- [BUILDING.md](BUILDING.md) - Build and installation instructions
- [SECURITY.md](SECURITY.md) - Security considerations for PTY usage
- [MUX.md](MUX.md) - par-mux multiplexer daemon operational reference
- [README.md](../README.md) - Project overview and API reference
