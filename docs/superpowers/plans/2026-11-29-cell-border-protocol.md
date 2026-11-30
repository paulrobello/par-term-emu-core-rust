# Cell border protocol — implementation plan (par-term-emu-core-rust + par-term)

Status: in execution since 2026-11-29, on the recommended answers to the open decisions in section 10. Work proceeds in dependency order, in parallel where cards are independent. Two things still wait for Paul: turning any default on (Q1, card 12) and the 0.93.0 publish (Q5).

**Goal:** implement draft version 1 of the cell border protocol across the core library and par-term, so applications can draw thin, styled lines on the edges and centrelines of terminal cells without spending a character position. Do it faithfully, behind switches that are off until a surface can actually draw what it would advertise.

**Scope:** `par-term-emu-core-rust` (terminal core, par-mux, streaming server) and `par-term`. The sister project `par-term-emu-tui-rust` is listed as a follow-up and is not carded.

**How work is executed:** every card named in section 8 gets its own task-level plan (superpowers:writing-plans) when it is picked up. This document is the design and the roadmap those plans share.

## 1. What the protocol is

Sources, all read in full for this plan:

- Article: https://www.joshka.net/cell-borders/ (2026-11-13).
- Spec: https://github.com/joshka/ghostty/blob/joshka/cell-borders/specs/cell-border-protocol.md
- Rationale: https://github.com/joshka/ghostty/blob/joshka/cell-borders/specs/cell-border-rationale.md
- Reference implementation: `src/terminal/borders.zig` and the renderer change in the same branch.
- Reference emitter: `ratatui-crossterm/src/lib.rs` in https://github.com/joshka/ratatui/tree/joshka/cell-borders (commit `c8257fdb8922`).
- Reference gallery and demos: `scripts/cell-borders.py` in the Ghostty fork, `tiling-panes` and `cell-border-top` in the Ratatui fork.
- Discussion: https://github.com/ghostty-org/ghostty/discussions/14324

**Pinned for conformance:** `joshka/ghostty` branch `joshka/cell-borders` at commit `62f25299908b` (four commits on top of upstream; spec commit `f74655627ed6`). When that branch moves, the watch card (section 8) triggers a delta review.

This section is a digest for orientation. The spec is normative.

### 1.1 Framing

```text
DCS 1 + b cell-border ; OP [ ; FIELD ]* ST
```

- `DCS` is `ESC P`, `ST` is `ESC \`. The 8-bit `ST` is accepted where the terminal accepts it elsewhere. Applications send the 7-bit forms.
- Exactly one numeric parameter (`1`, the protocol version), intermediate `+`, final `b`.
- Ignore the sequence when the parameter, intermediate, final or namespace differ.
- Fields are separated by `;`, no whitespace. A payload over 256 bytes is ignored.
- A malformed command is ignored entirely. A terminal never applies part of one.

### 1.2 Operations

| `OP` | Fields | Effect |
| --- | --- | --- |
| `q` | none | Capability query. Reply: `DCS 1 + b cell-border;ok;VERSION;FEATURES ST` |
| `pen` | `MASK;STROKE` | Set the selected pen segments to `STROKE` |
| `pen-clear` | `MASK` | Remove the selected pen segments |
| `set` | `MASK;STROKE;ROWS;COLS` | Set the selected segments on every cell of a rectangle |
| `clear` | `MASK;ROWS;COLS` | Remove the selected segments from a rectangle |
| `pen-round` / `pen-square` | `JOINTS` | Round or square the selected pen joints |
| `round` / `square` | `JOINTS;ROWS;COLS` | Round or square the selected joints of a rectangle |

`STROKE` is `WIDTH;COLOR;PLACEMENT;LAYER`. `MASK` is 1..4095, `JOINTS` 1..255, `WIDTH` 1..64 in 1/256 of the cell width, `COLOR` is `RRGGBB`, `pN` (0..255) or `fg`, `PLACEMENT` 0 (inside) or 1 (centred on the edge), `LAYER` 0 (below text) or 1 (above text). `ROWS` and `COLS` are 1..65535, measured from the cursor.

Stroke commands and joint operations accept optional `key=value` extension fields after their positional fields: `style` (`solid`, `double`, `dashed`, `dotted`), `priority` (0..15), `outside` (a colour or `default`, joint operations only), `radius` (1..256, joint operations only). A terminal ignores unknown keys and unknown values of known keys without rejecting the command. A repeated key: the last one wins. Key charset `[a-z-]`, value charset `[a-z0-9-]`.

### 1.3 Capability query and detection

Version 1 terminals report at least `pen,rect,half,center,palette` and may add `style,round,priority,outside,radius`. The reference terminal answers:

```text
ESC P 1 + b cell-border;ok;1;pen,rect,half,center,palette,priority,style,round,outside,radius ESC \
```

An application detects support without a timeout by sending the query immediately followed by DA1 (`CSI c`). Terminals answer in order, so a border reply before the DA1 reply means support and a DA1 reply with no border reply before it means no support. Terminals and multiplexers that do not know the protocol drop the DCS and still answer DA1. Applications must not infer support from `TERM` or `TERM_PROGRAM`.

### 1.4 Segments and joints

Twelve segments per cell: two halves of each outer edge plus four centre arms.

| Segment | Bit | Mask | | Segment | Bit | Mask |
| --- | --- | --- | --- | --- | --- | --- |
| `TOP_LEFT` | 0 | 1 | | `BOTTOM_RIGHT` | 5 | 32 |
| `TOP_RIGHT` | 1 | 2 | | `LEFT_TOP` | 6 | 64 |
| `RIGHT_TOP` | 2 | 4 | | `LEFT_BOTTOM` | 7 | 128 |
| `RIGHT_BOTTOM` | 3 | 8 | | `H_LEFT`, `H_RIGHT` | 8, 9 | 256, 512 |
| `BOTTOM_LEFT` | 4 | 16 | | `V_TOP`, `V_BOTTOM` | 10, 11 | 1024, 2048 |

Groups: `TOP` 3, `RIGHT` 12, `BOTTOM` 48, `LEFT` 192, `OUTLINE` 255, `HORIZONTAL` 768, `VERTICAL` 3072, `ALL` 4095. A full edge is two halves, not a separate slot.

Eight joint flags decide whether two meeting segments form a square or a rounded corner: four at the cell's corners (`CORNER_*`, bits 0..3, group `CORNERS` 15) and four at the centre (`CENTER_*`, bits 4..7, group `CENTER` 240). Each flag names the quadrant that lies inside its own cell, so a widget can round all four of its corners without writing to neighbours.

### 1.5 Strokes, shared edges, joints

- Width is measured against the cell width for both orientations and always rounds to at least one device pixel. A double stroke is at least three pixels.
- Inside strokes lie flush inside the cell and align with block and quadrant glyphs. Centred strokes straddle the cell edge.
- Dashes and dots repeat per half segment, so they line up across cells with no phase state.
- Where segments meet, lines join as the matching Unicode box-drawing characters do.
- A cell's right edge and its right neighbour's left edge are one line. When both have a **centred** stroke there, one is drawn: the higher `priority`, then the wider, then the right-hand or lower cell. Inside strokes never merge. Merging happens only when drawing; each cell keeps its own set.
- A rounded quadrant counts only when both arms are present after merging and this cell's strokes won. Arcs take the horizontal arm's stroke. The terminal chooses the radius when `radius` is not given; the spec recommends 128 (half the cell width) and that is what we use. The radius is clamped to the cell and to the arms present, and may continue into the next collinear half segment when it has the identical stroke.
- The `outside` colour fills the corner an arc cuts off. It draws above cell backgrounds and below text and both border layers.
- Layers: `LAYER 0` above backgrounds and below text, `LAYER 1` above text. The text cursor draws above borders, except that a block cursor draws below above-text borders.

### 1.6 The pen

The pen is a border set held in the cursor's rendition state. It starts empty. Every cell the terminal writes or blanks takes a copy of it, replacing what was there.

| Operation | Effect on borders |
| --- | --- |
| Printing, including both cells of a wide character | The cell takes the pen. For a wide character the base cell drops right-edge segments and right corner joints, the spacer drops the left ones |
| Overwriting half of a wide character | The other half is blanked and takes the pen |
| ECH, EL, ED 0/1/2, DECSED, DECSEL | Erased cells take the pen. Protected cells keep theirs |
| ED 3 | Borders in scrollback go with the lines |
| ICH, DCH, IL, DL, SU, SD, scrolling, RI | Moved cells and lines keep theirs. New blank cells and lines take the pen |
| Any other write or blank | The written or blanked cell takes the pen |
| Rectangle `set`, `clear`, `round`, `square` | Only the cells in the rectangle change. The pen is unchanged |
| SGR 0 (including `CSI m`) | Clears the pen. Other SGR parameters leave it |
| DECSC, DECRC, modes 1048 and 1049 | Save and restore it. DECRC with nothing saved clears it |
| DECSTR | Clears the pen. Borders on cells are unchanged |
| RIS, DECCOLM | Clears the pen and borders |

The pen never affects a cell the terminal does not write or blank.

### 1.7 Cells, screens, multiplexers

- Borders belong to cells. Primary and alternate screens have separate borders. Scrollback keeps the borders lines had when they scrolled off.
- On resize with reflow, borders move with their cells. A blank cell with borders counts as content and is not trimmed as trailing whitespace.
- Borders are never copied as characters and keep their own colour under inverse, faint, conceal, blink and selection.
- A multiplexer that implements the protocol stores borders as cell attributes, answers the query itself only if the outer terminal supports the protocol, and redraws borders to the outer terminal with pen and rectangle commands. It must not forward the commands through a redraw-based passthrough.

## 2. Goals, non-goals, anti-goals

**Goals**

1. Implement version 1 faithfully, including the optional features (styles, priority, rounded joints, outside fill, radius), with conformance tests ported from the reference implementation.
2. One geometry engine, in the core crate, used by every rasteriser.
3. A surface advertises only the features its active renderer can draw. A surface that cannot draw borders does not answer the query, so applications fall back to box-drawing characters.
4. Zero behaviour change, zero output change and zero snapshot change for anyone who does not turn it on.

**Non-goals**

- Influencing, extending or re-framing the protocol. We implement the draft as written.
- Sextant and octant subdivision, transparency, region objects, background extension around bordered regions. All deferred by the spec itself.
- Drawing borders for DECDWL and DECDHL double-width lines. The spec leaves them undefined and this core does not implement those modes.
- ConPTY translation of the protocol. That belongs to the Windows Terminal side.
- Replacing par-mux's glyph-based pane rings with cell borders.

**Anti-goals**

- Advertising support anywhere it is not drawn. That is silent layout loss for the application.
- A second or third geometry implementation that can drift from the first.
- Growing `Cell` past 40 bytes, or changing the bytes of an existing persistence file or export when no borders are present.
- Raising a frozen baseline (`Terminal` field count, Python method counts, `TerminalEvent` variant count) to make room for this feature.

## 3. Where the protocol stands

The protocol is 16 days old at the time of writing and is explicitly a draft. The author's words: "It doesn't mean done or stable, it means it's the first one I was willing to write down."

Working implementations exist only in forks and spikes: the Ghostty fork (reference), the closed Rio proof of concept, a kitty spike, a personal WezTerm plus tmux fork, and one terminal that implemented it with protocol changes of its own. Windows Terminal closed the equivalent request as not planned on 2026-11-16: "The spec is not ready for terminals to onboard yet. We'll sit it out until it is," with one maintainer's verdict being "DCS is the wrong choice." Several maintainers would prefer an SGR-based design. Kitty's maintainer had already declined a similar request.

Two consequences drive the design:

- The wire format may change. The framing must be isolated in one module, and the feature list must be data rather than code.
- Nothing mainstream advertises the protocol yet, so a surface that defaults to off loses nothing today, and a surface that defaults to on costs only the risk of tracking a moving spec.

## 4. Current state, verified against the code

Paths are relative to `crates/par-term-emu-core/src/` unless stated. Line numbers are from `main` at `849930d9` (core 0.92.0) and par-term at `6c0741ff` (0.58.0).

### 4.1 Core terminal and grid

- **Parser.** `vte` 0.15.0. `Terminal::process` feeds it; `vte::Perform` lives in `terminal/perform.rs:99-113` and delegates to `dcs_hook`, `dcs_put`, `dcs_unhook` in `terminal/sequences/dcs/mod.rs:52-58`. vte delivers `hook(params=[1], intermediates=[b'+'], action='b')` for our sequence.
- **The sequence is dropped today.** `classify_dcs` (`dcs/mod.rs:30-40`) returns `DcsKind::Other` for any action other than `'q'` and never reads the parameters. An unknown DCS is swallowed silently. Nothing forwards unknown sequences to an embedder.
- **Payload buffer.** `DcsState.dcs_buffer` (`terminal/state.rs:464`), capped by `MAX_DCS_BUFFER` at 64 KiB with whole-sequence drop on overflow (`dcs/mod.rs:42-48, 167-178`). 8-bit `ST` is accepted by vte. The 8-bit DCS opener is not, as for every other DCS.
- **Cell.** 40 bytes, pinned by `cell_fits_in_40_bytes` (`cell.rs:645-651`, which asserts at most 40): `c`, `combining`, `fg`, `bg`, `underline_color`, `flags`, `width`. The fields total 33 bytes (4 + 8 + 4 + 4 + 4 + 8 + 1) and 8-byte alignment pads to 40, so a `u32` id fits in the existing padding without growing the struct. `CellFlags` uses bits 0..11 of its `u16`; bits 12..15 are free.
- **No shared blank-cell path.** Printing builds the pen as a `Cell` literal at each site (`write.rs:195-203, 471-479, 512-520`, `grid/mod.rs:384-402`). Blanks come from `Cell::reset()` (18 sites: `grid/rect.rs` 5, `grid/edit.rs` 7, `grid/erase.rs` 3, `csi/erase.rs` 3), `fill(Cell::default())` (`scroll.rs:49, 95`) and one `Cell { bg, ..Cell::default() }` (`grid/mod.rs:464`). Resize and reflow also build padding cells from `Cell::default()` (`grid/mod.rs:666-745`, `grid/reflow.rs`, `grid/scroll.rs:206-413`). That is correct for borders: the pen never applies on resize, the same as for background colour. Cells that move in a reflow are cloned and keep theirs.
- **The grid layer is pen-unaware.** Erases take a bare `bg: Color` (`grid/erase.rs:47` and the `clear_*` family). ICH, DCH and every scroll-created line apply no background colour at all today.
- **Rendition state.** `TextAttributes { fg, bg, underline_color, flags }` (`terminal/state.rs:680-701`) is `Copy`. Its DECSC twin is `SavedCursorState` (`state.rs:704-750`). SGR 0 is `reset_sgr` (`csi/style.rs:82-87`), DECSTR is `soft_reset` (`terminal/mod.rs:1548-1583`), RIS builds a fresh `Terminal` (`terminal/mod.rs:1349`). DECCOLM is not implemented.
- **Trimming.** `Cell::is_empty` (`cell.rs:494-496`) looks only at the character and flags. It is the trailing-whitespace predicate in both reflow paths (`scroll.rs:338, 382`) and in `reflow.rs:260`. `row_used` bookkeeping (`erase.rs:23, 57-65`) assumes cells past the marker equal `Cell::default()`.
- **Damage.** Row-granular generation stamps. Grid mutators stamp conservatively, so a border-only change made through them is noticed. Nothing marks neighbouring rows.
- **Replies.** Everything goes through `Terminal::response_buffer` (`push_response`, `terminal/mod.rs:1587`), drained by `drain_responses()`. vte dispatches in stream order, so reply ordering is free.
- **Snapshots.** `Cell` serialises through the hand-written `CellSerde` (`cell.rs:276-324`), documented as byte-compatible with existing persistence. `TerminalSnapshot` (`terminal/replay_snapshot.rs:17-60`) carries cells but no table of any kind.
- **Gates that bite.** `scripts/check_terminal_fields.py` holds `Terminal` at exactly 53 fields and fails both above and below. `scripts/check_api_surface.py` holds the Python `Terminal` at 389 methods and `PtyTerminal` at 206. `scripts/check_terminal_event.py` ratchets `TerminalEvent` variants.

### 4.2 Consumers of cell attributes in this repo

| Consumer | How it gets cells | What it would do with borders today |
| --- | --- | --- |
| par-mux attach, render mode | Each pane mirrored in its own core `Terminal` (`attach/render/emulator.rs:7-28`), painted by `paint_pane` (`attach/render/paint.rs:137-183`) into a ratatui buffer, encoded by `encode_frame` (`attach/render/sink.rs:96-122`) | Drop them. ratatui cells have no slot, `write_styled` starts with SGR 0 |
| par-mux attach, passthrough mode | Pane bytes reach the host unfiltered (`attach/mod.rs:93-95`), so a supporting host draws the DCS itself | The application's detection is answered by the daemon's pane `Terminal`, so nothing works unless that `Terminal` advertises. The host's own border and DA1 replies would be typed into the pane |
| Styled ANSI export | `Grid::export_row_styled` and `push_styled_cells` (`grid/export.rs:301-326`) serve the attach replay seed, the streaming `initial_screen` and `Refresh`, tmux `capture-pane -e`, and Python `export_styled` | Drop them. It already drops underline colour and style |
| Streaming server | Raw bytes in `Output.data`. The web client parses with xterm.js 6.0 | xterm.js ignores the DCS |
| Persistence | `TerminalSnapshot` as JSON per pane (`crates/par-mux/src/mux/persist/grid_store.rs:109-125`) | Drop them unless `CellSerde` and the snapshot learn the field and the table |
| Screenshot renderer | `image` crate, per-pixel loops, strictly per-cell draw order (`screenshot/renderer.rs:95-152`) | Drop them |
| Python | `get_attributes` returns the `PyAttributes` pyclass (`src/python_bindings/types/screen.rs:14-58`) | Drop them |
| C FFI | `SharedCell`, pinned at 16 bytes, one free attribute bit | Drop them |
| Host capability | `probe_host_terminal` (`attach/conn.rs:347-420`) sends OSC 11, `CSI 16 t` and the kitty query followed by DA1 in one 150 ms window | No cell-border fact exists |

par-mux's daemon has no device-attribute code of its own. The pane's core `Terminal` answers DA1, XTVERSION and DECREQTPARM. There is no client-to-daemon capability report today; the nearest channels are the handshake's `set-client-colors` and the `refresh-client` size report that declares client chrome.

### 4.3 par-term

- **Dependency.** The core is consumed from crates.io with a caret: `par-term-emu-core-rust = "0.92.0"` (`Cargo.toml:20`), which means below 0.93.0. par-term may not commit a pin that is not published (`CLAUDE.md:204-216`). Unpublished core work is developed through `scripts/with-local-core.sh`.
- **Cell pipeline.** The whole viewport is re-extracted whenever `Terminal::update_generation()` moves: `try_get_cells_with_scrollback` (`par-term-terminal/src/terminal/rendering.rs:97-109`) to `convert_term_cell_with_theme` (`rendering.rs:333-425`). Palette colours are resolved to RGB on the CPU. The frontend `Cell` (`par-term-config/src/cell.rs:6-28`) is a plain struct with hand-written `clone`, `clone_from` and `Default`.
- **Renderer.** wgpu 30. Every decoration is a CPU-built axis-aligned NDC quad in one of two instanced pipelines: `BackgroundInstance` (32 bytes, `cell_renderer/types.rs:9-24`) and `TextInstance` (52 bytes). Cell shaders receive no uniforms and no per-cell attribute bits. The closest analogue to a border segment is the box-drawing path (`pane_render/block_char_render.rs`).
- **Draw order.** `ThreePhaseRanges::draw_sequence` (`cell_renderer/render.rs:115-122`): Background, ExtraBackground, Text, CursorOverlays. Each pane owns a fixed-capacity instance slot (`pane_render/mod.rs:131-151`) with pinned budget tests (`pane_render/mod.rs:492-593`).
- **Capability reporting.** All in the core. par-term has no layer that inspects escape sequences.
- **Multiplexer.** par-term does not embed the daemon. `par-term-mux` is a control-mode client: each daemon pane becomes an ordinary par-term pane with its own core `Terminal`. Cell borders inside a pane compose exactly like any pane content.
- **Verification.** No golden-image tests of cell rendering. CPU-side tests cover the instance builders. `--screenshot`, `--ui-test` and `--exit-after` exist for agent-driven evidence. CI runs Ubuntu, macOS and Windows but no GPU tests. Files over 800 lines fail `make check-line-counts`.

## 5. Design decisions

Each decision states the call, the reason, and the alternative that was not taken. Calls that are Paul's to make are listed again in section 10.

### D1. Isolate the framing; treat the feature list as data

The payload parser is a pure function from bytes to a command enum (`parse_cell_border`). The DCS framing (parameter, intermediate, final, 256-byte cap) lives only in the DCS routing layer. The advertised feature list is a value an embedder sets, not a constant. If the upstream draft changes its framing or fields, one module changes.

Not taken: scattering the grammar across the DCS handler, or hard-coding the reply string.

### D2. Interned border sets, a `u32` id per cell

A cell holds `border_id: u32`, 0 meaning none. A `BorderStore` on the terminal interns `BorderSet` values (12 strokes, 8 joint flags, outside colour, radius) and hands out stable ids, with no reclamation in the first implementation. This is the reference implementation's design and the same shape this core already uses for hyperlinks (`HyperlinkState`, `hyperlink_id` on the cell). The id fits in `Cell`'s existing padding, so `Cell` stays 40 bytes.

The id is 32 bits where the reference uses 16, so that a later reclamation scheme or a larger table never changes a persisted format. The table itself stays capped.

The pen is an id into the same store, so "the cell takes a copy of the pen" is a `u32` copy and `TextAttributes` stays `Copy`.

Caps: `MAX_CELL_BORDER_PAYLOAD_BYTES = 256` and `MAX_BORDER_SETS = 65_535`, each with a `/// cap:` marker and a row in the `docs/SECURITY.md` table. The first implementation uses about 204 bytes per `BorderSet`, and the store keeps a second copy of each set as the key of its deduplication index. Measured, a full table is about 41 MB live and 55 MB at its peak growth, per `Terminal`, against the 7 MB this plan first estimated. Packing the colour enums and replacing the reverse map with a sorted index would roughly halve it. Both collections start empty and real TUI toolkits use dozens of sets, so the cap bounds a pathological case rather than normal use.

**Exhaustion.** The reference implementation never reclaims, and neither does the first cut: once the table is full, a command that needs a new distinct set is ignored whole, and existing sets keep working. That is fine for real TUI toolkits, which use dozens of sets, and not fine for an application that computes a new colour per cell per frame in a pane that lives for weeks. It is the one known way this design can advertise borders it then stops drawing, so card 18 adds reclamation (sweep the live ids on exhaustion, then compact) and no default is turned on until that card is done.

Not taken: storing the full set inline in every cell (about 100 bytes per cell, for every cell on every terminal), or no cap.

### D3. Two independent switches, both off by default

- `set_cell_borders(enabled)`: parse and store. Off means the sequence is discarded as it is today.
- `set_cell_border_features(Option<Features>)`: answer the capability query with exactly these features. `Some` implies storing. `None` never answers, so applications fall back.

Two switches because storing and advertising are different questions. A `Terminal` that only mirrors bytes (an attach client's pane emulator, a par-term pane fed by a multiplexer, the streaming mirror) must store borders and must never answer, because it does not own the PTY. The `Terminal` that owns the PTY must answer only when its viewers can draw what it says.

Default off in the library because the library cannot know what its embedder renders. Each embedder turns on what it can honour.

Not taken: a single on/off flag (mirrors would answer queries into a buffer nobody drains, or would fail to store), or a Cargo feature (state must exist whenever the code is compiled, and it would multiply the feature matrix across `sim`, `python` and `mux`).

### D4. Where the state lives, given the frozen `Terminal`

The pen goes into `TextAttributes` and `SavedCursorState`. The store goes into a new `BorderState` sub-struct in `terminal/state.rs`. `Terminal` is held at exactly 53 fields and the check fails in both directions, so the slot must be freed in the same commit that adds the field: fold `pixel_width` and `pixel_height` into one sub-struct (14 use sites). No baseline moves.

Not taken: parking the store inside an unrelated sub-struct such as `RenderingState` or `HyperlinkState` to avoid the refactor.

### D5. Thread the pen as an erase pen

Replace the bare `bg: Color` parameter on the erase and clear functions with an erase pen (`bg` plus `border_id`), and give ICH, DCH and the scroll-created-line path the same parameter. When the pen is empty the behaviour must be what it is today, including the places that apply no background colour today. This card does not change BCE behaviour.

A blank cell that carries borders is content: `is_empty()` returns false, `row_used` treats a non-empty pen as non-default, and the reflow trimmers stop there.

Not taken: one global blank-cell constructor. There are 17 `reset()` sites plus literal constructions, so a shared helper is a larger refactor than the feature needs and would be reviewable only as part of it.

### D6. One geometry engine, in the core crate

A pure function of (raw set, resolved strokes, four neighbour sets, cell size in device pixels) that emits rectangles with a layer and a coverage alpha. It is ported from the reference implementation's `geometry()` and its helpers, including shared-edge resolution, join rules for double lines, arc planning and 4x4-supersampled arc rasterisation merged into row runs. No `Terminal` or `Grid` dependency. It compiles under `--no-default-features`.

Every rasteriser consumes it: the screenshot renderer (CPU), par-term (GPU quads), and the web terminal through a TypeScript port that is pinned to a committed golden fixture generated from the Rust engine.

Not taken: a per-pixel procedural fragment shader for par-term. It would give smoother arcs and less CPU work, at the cost of a new pipeline, a new bind group layout, a storage buffer of border sets, and a second implementation of the join and arc rules in WGSL where they cannot share tests with the core. Deferred until a measurement shows the CPU path matters.

### D7. Neighbour-aware damage in the core

Rectangle commands mark the touched rows and the rows directly above and below. par-term rebuilds whole panes per generation, so it needs nothing more. The attach renderer and the streaming server work per row, so the same neighbour expansion is applied where they compute their diffs. The expansion is free when the store is empty.

### D8. Snapshots carry the table, and never panic on restore

`CellSerde` gains `border_id` with `serde(default)` and `skip_serializing_if`, so a file without borders is byte-identical to today's. `TerminalSnapshot` gains the border table, the pen and the saved pen, all defaulted. Restore clamps an out-of-range id to 0.

Not taken: inlining the full set into every serialised cell. The reference implementation's portable codec drops borders from snapshots altogether, which its own notes list as a gap.

### D9. One encoder in the core

`encode_pen`, `encode_joints` and `encode_rect` are pure functions modelled on the reference emitter: clear the segments that go away, set those that appear, square the joints that stop being rounded, reset the pen at the end. The styled exporter and the par-mux attach renderer both call them, and they are the oracle for byte-level tests.

### D10. The styled exporter carries borders

One exporter (`grid/export.rs`) is the ANSI chokepoint for the attach replay seed, the streaming initial screen and refresh, `capture-pane -e`, and the Python exports. It gains a border key in its run state and emits the encoder's pen before a cell whose border set differs from the current pen. Because it re-emits SGR 0 on every style change and SGR 0 clears the pen, the pen is treated as invalid after each style run. A border-only cell counts as significant. A border-free screen exports byte-identically to today.

### D11. par-term draws quads

The frontend `Cell` gains `border_id`. A new emitter module calls the core engine per bordered cell and turns each rectangle into an existing quad type: outside fills and layer-0 strokes as background instances, layer-1 strokes as solid-pixel text instances so they contribute alpha and survive custom background shaders. Three ranges join the draw sequence: Background, ExtraBackground, BorderFill, BorderBelow, Text, BorderAbove, CursorOverlays. The outside fill is its own range because it must draw after every background and before every stroke, including a neighbour's centred stroke that overflows into the cell.

Border quads live in grow-on-demand buffers per pane, outside the fixed per-cell slot and its pinned budget tests, under a documented per-cell quad cap.

Not taken: see D6.

### D12. par-mux as a native multiplexer

- **Probe.** The border query joins the existing host probe, before its single DA1 sentinel. A border reply before DA1 means support and yields the feature list.
- **Report.** The attach client reports its host's feature list to the daemon through the existing client report channel.
- **Gate.** A pane's `Terminal` advertises the intersection of what the daemon supports and what the reporting clients' hosts support, and advertises nothing when none does.
- **Render mode.** Mirror `Terminal`s always store. A side buffer of border sets sits beside the frame buffers and is diffed separately, because ratatui's cell diff cannot see a border-only change. `encode_frame` emits the pen before a bordered cell and treats the pen as invalid after each style run. Every frame, repaint and terminal reset ends with a pen-clear.
- **Passthrough mode.** The gate and the report apply unchanged. The application's query is answered by the daemon's pane `Terminal`, so without that advertisement nothing works even on a supporting host. The pane's border commands then reach the host unfiltered and the host draws them itself. The host's own border reply and its DA1 reply arrive on the client's stdin and must be consumed, not typed into the pane.

### D13. Streaming: negotiate, then send state, not bytes

The web client cannot track the pen itself: xterm.js exposes no per-cell attribute store and its DCS handler cannot see the leading parameter. So the server, which already holds exact per-cell state, sends it. A client declares its border features in its hello. The server sends a border snapshot with `Connected` and per-row border updates for damaged rows. Nothing is sent for sessions without borders. The client keeps a border grid keyed by server row and draws with an overlay canvas through the TypeScript geometry port.

**One gating rule everywhere.** A session advertises borders when at least one attached viewer can draw them, whether the viewers are attach clients, web clients, or both. For sessions the streaming server serves from par-mux panes through mirror `Terminal`s it does not own, the streamer reports its viewers' best feature list to the daemon over the control socket, on the client report channel built in the par-mux card, and the daemon's gate decides. For a session the server owns, the server applies the rule itself.

A viewer that cannot draw borders, including one that joins after an application has already detected support, shows that application without its borders. The layout is intact because borders take no space. That is a documented degradation and not something the server can prevent: the application decided at query time.

An earlier draft used a weakest-viewer rule for server-owned sessions. It was dropped because it only changed the reply at query time and so did not protect a late joiner in the first place.

### D14. Version train

New public API ships as a minor: core 0.93.0, then `par-mux`, then the root crate, per the existing publish order. par-term's caret pin means its rendering cards cannot start until 0.93.0 is on crates.io. Until then they use `scripts/with-local-core.sh`.

## 6. Phases

Each phase is one or more cards. The cards inside phases 2 to 4 touch disjoint files and can run in parallel worktrees, except where noted. `make checkall` after each task and `make checkall-ci` before any card is marked done.

### Phase 1 — data model (card 1)

Pure types, the strict parser, the interned store, the caps, the fuzz target. No terminal wiring, so it carries no regression risk and unblocks everything else.

### Phase 2 — pen and geometry, in parallel (cards 2 and 3)

Card 2 threads the pen through every write, erase, insert, delete and scroll path, and teaches snapshots and trimming about borders. Card 3 ports the geometry engine. They meet only in `cell_borders/mod.rs`: sequence that edit.

### Phase 3 — wire protocol and export (cards 4 and 5, in parallel)

Card 4 routes the DCS, answers the query in order with DA1, applies rectangles and adds the two switches. Card 5 adds the encoder and extends the styled exporter. Both depend on card 2 only.

### Phase 4 — surfaces (cards 6 and 7, in parallel)

The screenshot renderer and the Python and FFI readback.

### Phase 5 — par-mux (card 8)

Host probe, daemon gating, attach emission, passthrough reply handling, config and settings dialog.

### Phase 6 — streaming and web (card 9)

Lowest value per unit of work, and last. Whether it belongs in the first cycle is open decision Q2.

### Phase 7 — docs, version, publish, then par-term (cards 10 to 13)

Card 10 sweeps the docs and moves the train to 0.93.0. Publishing is a release-cut action and needs push approval. Only after 0.93.0 is on crates.io can card 11 (par-term rendering) start against a committed pin. Card 12 (setting, enablement, docs) follows, and card 13 is the evidence and performance pass.

### Alongside

- Card 17 holds the decisions that are still Paul's. It gates card 12, the card that may turn a default on.
- Card 14 fixes DECSED and DECSEL ignoring DECSCA protection, and card 16 fixes reflow-created wide-character spacers losing their attributes. Both are independent bugs and can run any time. Once card 14 is fixed, the spec's selective-erase row holds without further work.
- Card 15 is a watch item that re-reads the upstream spec every 30 days.
- Card 18 adds reclamation to the border store. It depends only on card 1 and gates turning any default on.

## 7. Verification strategy

**Ported conformance tests.** These are the acceptance core, taken from the reference implementation so that our behaviour is pinned to the same vectors.

- Parser and store, 6 tests from `borders.zig`: the full malformed list, styles and joint operations, outside colour, radius, pen and colours with ignored extensions, and shared-edge resolution.
- Geometry, 10 raster tests from `borders.zig` on a 16x32 canvas: solid joins, double lines with open junctions, dashes and dots, rounded corners and forks, outside fill, joins with neighbouring cells, arcs into the next half segment, radius sizing, anti-aliasing, and widths up to a quarter cell.
- Terminal behaviour, 5 tests from `stream_terminal.zig`: halves on blank cells and clearing on overwrite, scrolling and reflow survival, query reply and oversized payload recovery, pen on printed and erased cells, joints-only rectangle changes.
- Emitter, 2 tests from the reference ratatui backend: pen set and cleared across a draw, style and joints sent once.

**Wire tests.** Every protocol behaviour is asserted at the byte boundary: bytes into `Terminal::process`, bytes out of `drain_responses()`. The reply ordering test (query then DA1) is the one that decides whether real applications detect support.

**Regression proofs.** Each card that can affect border-free output carries an identity test: same instance buffers (par-term), same pixels (screenshot), same export bytes (exporter), same snapshot bytes (persistence), same behaviour (pen off).

**End to end.** The reference gallery script and the two Ratatui demos run against par-term and against a par-mux attach session. The demos detect support themselves, which proves the whole negotiation path through a real PTY.

**Fuzzing.** A dedicated target over the parser and store, plus the query and pen byte strings seeded into the `terminal_process` corpus.

**Performance.** Measured, not estimated, on the par-term card 13: frame build time at production scale in three states (setting off, on with no borders, borders on screen), with host load recorded. No performance claim is made before those numbers exist.

**Platform checks.** The par-mux card touches attach suites that carry the load-sensitive label, so its done gate is `make checkall-ci`. Any mux-range cut runs `make cross-target-check` before deploy. A ConPTY check records whether the DCS survives a Windows pane.

## 8. Cards

Project `par-term-emu-core-rust`, tag `cell-borders`:

| # | Card | Id | Depends on |
| --- | --- | --- | --- |
| 1 | Cell borders: data model, parser and interned store | `01a227ff3e8a751080e5987fab45ab5c` | none |
| 2 | Cell borders: pen state and write/erase/scroll paths | `01a227ff9c83743b99a8c3ef88c14ecb` | 1 |
| 3 | Cell borders: shared geometry engine | `01a227ffa07e7357a80619935e0c97ec` | 1 |
| 4 | Cell borders: DCS routing, capability reply, rectangles, enablement | `01a227fffb5076a095717bd1188933ee` | 2 |
| 5 | Cell borders: encoder and styled ANSI export | `01a227fffe7871c0b2a1ce3b0de20029` | 1, 2 |
| 6 | Cell borders: render in the screenshot renderer | `01a2280040fd7726992365724c4dddcd` | 2, 3 |
| 7 | Cell borders: Python and FFI surfaces | `01a2280043b170e5aa87095e9ef11135` | 2 |
| 8 | par-mux: native cell borders (probe, gating, attach render, passthrough) | `01a22800f2287398abd2e59558389801` | 2, 4, 5 |
| 9 | Streaming and web terminal: negotiate and render cell borders | `01a228012d9874ed88832a30e8cb330c` | 3, 4, 8 |
| 10 | Cell borders: docs sweep and version train 0.93.0 | `01a2280196cc75f7a2ac9ccb2d2632c5` | 1 to 9 |
| 14 | DECSED and DECSEL erase DECSCA-protected cells (bug) | `01a22801998b7096a56a0b19062078a2` | none |
| 15 | Watch: cell border protocol spec drift and adoption | `01a228019c8a762f8a3fdd4ea41f8903` | none |
| 16 | Reflow-created wide-character spacers lose their attributes (bug) | `01a22805f36671fe90506066142ce0b7` | none |
| 17 | Approval: cell border protocol design and decisions Q1-Q5 (blocked on Paul) | `01a2280c422c711eae37261932290ca6` | none |
| 18 | Cell borders: reclaim dead border sets on exhaustion | `01a2280c3f0d741684b9037305081842` | 1 |

Project `par-term`, tag `cell-borders`:

| # | Card | Id | Depends on |
| --- | --- | --- | --- |
| 11 | Render cell borders with GPU quads from the core geometry engine | `01a2280206ce71a79be14e5c135a7a10` | core 2, 3 (geometry), 4, and a published 0.93.0 |
| 12 | Cell borders: setting, protocol enablement and docs | `01a228024fb077a2a14430172e58b0ba` | 11, 17, 18 |
| 13 | Cell borders: acceptance evidence and performance measurement | `01a22802527573a8821e4cc767d7b038` | 11, 12 |

The critical path is cards 1, 2, 4, 5, 10, the publish, then 11, 12, 13.

Card 17 records the decisions that are still Paul's. It gates only card 12, because that card is where a default may be turned on. Publishing is gated separately by the standing push-approval rule. Every other card proceeds on the recommendations in section 10.

## 9. Risks

| Id | Risk | Mitigation |
| --- | --- | --- |
| R1 | The spec changes under us. It is an unratified draft that other terminal maintainers dispute, down to the framing | D1 and D3 keep the change local to one module and one value. Card 15 re-reads the upstream branch every 30 days. Conformance tests are ported from a pinned commit, so a delta is visible |
| R2 | Little real-world use. No mainstream terminal ships it, so few applications will exercise it | Stage the investment: core, par-term and par-mux first; the web terminal last (Q2) |
| R3 | A consumer we did not update silently drops borders while the application believes they are drawn | The consumer table in 4.2 is the checklist. Every consumer card carries a round-trip or identity test. A review step greps each diff for new `Cell` constructions |
| R4 | Rendering cost. Geometry depends on four neighbours and arcs rasterise on the CPU. Measured on the engine alone (release build, single run, not load-guarded): a 16x32 cell with every segment a double stroke and every joint rounded takes about 24 µs and emits 384 rectangles (35 µs with the outside fill), the same cell with square joints about 3 µs and 24 rectangles, and a screen in which every cell is rounded would cost about 45 ms per frame at 80x24 | Border work is zero when no border exists, and real layouts round a handful of cells. Card 13 measures par-term end to end before any claim. The shader approach stays available behind those numbers, and two cheap engine fixes are on the table: no heap allocation per line, and no `atan2` for the styles that need none |
| R5 | Memory and file growth | `Cell` stays 40 bytes. The store is capped and empty until first use. The per-cell persistence key is skipped when zero |
| R6 | Reflow and trimming. A bordered blank cell must count as content everywhere a trailing blank is dropped | `is_empty()` first, then the reflow trimmers and `row_used`. Reflow survival is a ported terminal test |
| R7 | Windows. ConPTY may not pass the DCS through | Detection then fails and applications fall back, which is safe. Card 13 records the behaviour |
| R8 | Nested multiplexers. tmux inside par-mux, or the reverse, drops unknown DCS and answers DA1 itself | Applications fall back at the first link that lacks support. Documented, not fixed |
| R9 | Wide characters need two interned variants of every pen | Intern the masked variants once per pen id, not per printed character |
| R10 | par-term cannot start until 0.93.0 is on crates.io, and publishing is a release cut | Decide the cut timing up front (Q5). Development can proceed locally through `scripts/with-local-core.sh` |
| R11 | Store exhaustion. The first cut never reclaims, so an application that computes a new colour per cell per frame can fill the table and then silently stop updating borders while the terminal still advertises them | Card 18 adds sweep-and-compact reclamation. No default is turned on until it is done |

## 10. Decisions

These change what gets built. Each one records how it was settled.

- **Q1. par-term default: on, with a toggle on the settings page.** Decided by Paul on 2026-11-29 ("par-term should default on but have a settings page toggle for it"). Only applications that detect support use the protocol and they fall back otherwise. Affects card 12, which lands the setting with default true and the toggle.
- **Q2. First-cycle scope: everything, including the web terminal.** Work started on the recommendation (core, par-mux and par-term first, card 9 deferred); on 2026-11-29 Paul asked for every outstanding backlog item to be fixed before the release cut, which brings card 9 into this cycle.
- **Q3. par-term rendering approach: quads from the core geometry engine.** Decided on the recommendation. The alternative is a dedicated SDF shader pipeline: smoother arcs, less CPU, but a new bind group layout and a second implementation of the join rules. Affects card 11.
- **Q4. Gating rule: any attached viewer.** One rule for par-mux and the streaming server: a session advertises borders when any attached viewer can draw them, and a viewer that cannot shows those applications without borders. Decided on the recommendation. The alternative is to require every viewer, so one limited viewer disables it for all, and it still does not protect a late joiner. Affects cards 8 and 9.
- **Q5. Timing of the 0.93.0 publish: the release cut that follows the backlog fixes.** Decided by Paul on 2026-11-29 ("fix all outstanding bugs / backlog items you can then run /cut-release"). The par-term cards stay blocked until the core is on crates.io.

## 11. Follow-ups that are not carded

- `par-term-emu-tui-rust`: the Python TUI could show borders through the `PyAttributes` fields from card 7, but Textual has no native way to draw lines on cell edges. It needs its own investigation.
- SVG screenshot export of borders (`screenshot/formats/svg.rs`).
- An SDF border shader in par-term, if card 13's numbers justify it.
- Replacing par-mux's glyph-based pane rings with centred cell borders.
- A richer Python `pyclass` for full stroke details. It needs an accessor on the frozen `Terminal`, which is a reviewed baseline decision.

## 12. Implementer hazards

Found while mapping the core. Each one makes the feature harder than it looks from the spec.

1. **Struct literals fail loudly, resets fail silently.** Adding `border_id` to `Cell` breaks every `Cell { .. }` literal at compile time, which is helpful. The 18 `cell.reset()` sites and the one `Cell { bg, ..Cell::default() }` spread compile unchanged and quietly drop borders. The padding cells that resize and reflow build from `Cell::default()` compile unchanged too, and are correct as they are.
2. **The grid layer is pen-unaware.** Erases take a bare background colour. ICH, DCH and scroll-created lines take nothing. The pen must be threaded into each, and the empty-pen case must stay byte-identical to today, including where no background colour is applied today.
3. **The `row_used` promise.** Code assumes cells past `row_used` equal `Cell::default()`. `erase_span` lowers the marker when the background is default and `clear_with_bg` sets it to zero. A non-empty pen with a default background must count as non-default there, or later erases and compact scrollback skip bordered cells.
4. **`is_empty()` looks only at the character and flags.** It ignores background and underline colour today. A bordered blank must be non-empty, and it must be fixed before any reflow test is trusted.
5. **Wide characters need two interned variants per pen, and the reflow cannot derive them.** The base cell drops right-edge segments and right corner joints, the spacer drops the left ones. Intern them once per pen id. The spacer a rewrap synthesises (`Cell::spacer_after`, `grid/scroll.rs:413`) cannot be derived from the base cell's set, because the base no longer holds the right edges the spacer needs. Either the logical line keeps the original spacer's id or the rewrap gets a way to intern the spacer variant; a test must pin that both halves keep their own set after a resize.
6. **Interned ids dangle without the table.** `CellSerde`, `GridSnapshot`, `TerminalSnapshot` and par-mux persistence all serialise cells with no table. Add the table to the terminal snapshot and clamp on restore.
7. **The `Terminal` field count is exactly at its baseline** and the check fails in both directions (D4).
8. **Selective erase is not selective.** `CSI ? J` and `CSI ? K` are dispatched as plain ED and EL (`csi/mod.rs:81`). Card 14 fixes it.
9. **DCS routing ignores parameters today.** `classify_dcs` keys on the action byte only, so `1 + b` needs a new kind that checks the parameter, the intermediate and the final together.
10. **Border-only changes reach damage tracking only through grid mutators.** Rectangle commands must go through `get_mut` or `set` and then mark the neighbouring rows.
11. **A reflow-created wide spacer already loses its attributes.** `rewrap_logical_line` (`grid/scroll.rs:412-416`) builds the spacer from `Cell::default()`. Pre-existing and filed separately; the border work would inherit it.
12. **par-term's per-cell instance budget is pinned by tests.** Border quads must not be folded into that fixed budget (D11).
13. **par-term's pane build cache keys on a digest of renderer state.** Anything the border emitter reads must join `EmitterDigest`, or stale frames are served.
14. **The attach renderer re-emits SGR 0 on every style run**, and SGR 0 clears the pen. The pen must be treated as invalid after each style run, in the attach encoder and in the styled exporter alike.
