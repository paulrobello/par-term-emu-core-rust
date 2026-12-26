# par-term-emu-core — workspace member design (ARC-007, option O2)

> Status: phases 1–3 complete (phase 1 `402a7ae`, phase 2 `f6d7433`, phase 3
> through `31d7849`). This document records the design as executed; paths
> below are the post-split locations unless a passage says otherwise.

Decision (2026-10-07, card `01a1144d7bd576f5878df431e735a833`): split the
single `par-term-emu-core-rust` crate into a layered Cargo workspace with
**zero public-path breaks**. Every path an embedder or the Python package
reaches today (`par_term_emu_core_rust::terminal::Terminal`,
`par_term_emu_core_rust::debug_log!`, `par_term_emu_core_rust._native`, …)
resolves byte-identically after every phase.

## Target end state (all phases)

| Crate | Path | Owns |
|-------|------|------|
| `par-term-emu-core` | `crates/par-term-emu-core` | Terminal state machine, grid, VTE sequences, PTY session, graphics, screenshot renderer, tmux control-mode parser, and the text/ansi/keyboard/mouse/zone/unicode utilities |
| `par-mux` | `crates/par-mux` (Phase 2, done) | `mux` (daemon library) + `mux::attach` client + the `par-mux` binary |
| `par-term-emu-core-rust` | repo root (shell) | `streaming`, `python_bindings` + `_native` module, `ffi` (C ABI), `prelude`, the streamer binary; re-exports both members at their historical paths |

Dependency DAG (arrows point at the dependency):

```text
par-term-emu-derive (proc-macro, independent version)
        ^
        |
par-term-emu-core-rust (root shell) ---> par-mux ---> par-term-emu-core
        |                                                  ^
        +--------------------------------------------------+
```

`par-term-emu-core` depends on nothing in the workspace. `par-mux` depends on
core only. The root depends on both and on the derive crate.

### Why the root stays the shell (ARC-007)

The root deliberately concentrates five artifact roles in one package:
workspace root, PyO3 extension (`cdylib` wheel via maturin), Rust-library
facade (the historical `par_term_emu_core_rust::…` paths plus `prelude`),
the `par-term-streamer` binary, and the C-FFI crate (`ffi` feature,
`make xcframework`). This is the accepted direction (ARC-007 / ARC-106), not
an accident of history:

- Every historical path an embedder or Python consumer reaches resolves from
  one package; no release can publish a facade without its facade.
- The five roles share one build tree, so a release is one maturin/cargo
  invocation per target instead of five cross-referenced publishes, and a
  feature (e.g. `streaming`) turns on for the wheel, the binary, and the
  library facade in one place.
- The cost is the workspace's largest feature matrix and the
  `check-feature-combos` + Windows cross-target gates that keep it honest;
  that gate cost is the accepted trade.

**Next seam if that cost grows**: extract `streaming` into its own workspace
member (recorded direction from the 2026-11 audit, ARC-007). Until then,
feature additions to the root should prefer forwarding to member features
over new root-local code.

### Deviation from the original O2 sketch: `tmux_control` lives in core

The O2 sketch put `tmux_control` with par-mux. It cannot go there: `Terminal`
owns a `TmuxControlParser` field (`TmuxState` in `terminal/state.rs`), runs it in
`Terminal::process`, and returns `TmuxNotification` from public methods
(`tmux_notifications`, `drain_tmux_notifications`). With the DAG above, core
cannot reach into par-mux, so the parser moves with the Terminal. **par-mux is
`mux` + `mux::attach` only.** par-mux and the root consume
`par_term_emu_core::tmux_control` like any other core module.

## Phase 1 boundary — what moves into `par-term-emu-core`

Rule: a module moves iff every consumer is inside the core set or is a root
re-export surface (`lib.rs`, `prelude.rs`). Evidence: `crate::` reference
census of `src/` at f96a2e8.

| Module | Moves | Evidence |
|--------|-------|----------|
| `terminal/**` (incl. `trigger`, `replay_snapshot`, `snapshot_manager`, `search`, `observer`, `event_broker`, `event_fields`, `recording`) | yes | the core itself |
| `grid/**` (incl. `snapshot`) | yes | owned by `Terminal` |
| `pty_session/**` | yes | wraps `Terminal`; its only root-side hook (`PtyInputHandle`) is mux-gated |
| `graphics/**` | yes | `Terminal` owns the graphics store and kitty parser |
| `screenshot/**` (+ embedded fonts) | yes | renders `Grid`/`Terminal`; no root dependency |
| `cell`, `color`, `cursor`, `mouse`, `zone`, `conformance_level`, `shell_integration`, `sixel`, `grapheme` | yes | leaf types of `Terminal`/`Grid` |
| `text_utils`, `ansi_utils`, `color_utils`, `unicode_width_config`, `unicode_normalization_config` | yes | used by terminal/grid/screenshot; depend only on core types |
| `keyboard` | yes | depends on `terminal`; `macros` depends on it. Its `repr(C)` structs stay the FFI types (cbindgen reads them through `parse_deps`) |
| `macros` | yes | `Terminal` stores `Macro`/`MacroPlayback` |
| `badge` | yes | `Terminal` stores `SessionVariables`; OSC 1337 decodes badges |
| `coprocess`, `pty_error` | yes | consumed by `pty_session` |
| `debug` (+ `debug_*!` macros) | yes | used throughout core; macros use `$crate` |
| `html_export` | yes | holds an inherent `impl Color` block, which must live in `Color`'s crate |
| `tmux_control` | yes | see deviation above |
| `prelude` | no | root API-tier surface that re-exports core, mux, python and streaming items |
| `ffi` | no | C ABI; root feature `ffi`, cbindgen crate |
| `python_bindings`, `streaming`, `mux`, `bin/*` | no | root shell (mux moved to par-mux in Phase 2) |

`src/ffi_tests.rs` (formerly the terminal tests' `ffi_tests` module) is the
one test file that left the subtree: it exercises `crate::ffi::SharedState`,
so it stays in the root, wired from root `lib.rs`.

Root `src/lib.rs` keeps every historical path as a re-export:
`pub use par_term_emu_core::{terminal, grid, cell, …};` module by module, the
four `#[macro_export]` debug macros, and the existing convenience re-exports
(`NormalizationForm`, width helpers, recording and badge types, `observer`).

## Feature mapping

The member supports a python-free, PTY-free build: **the member with no
features is the headless (`sim`) profile.**

| Root feature | Member feature it forwards | Notes |
|--------------|---------------------------|-------|
| `screenshot` | `par-term-emu-core/screenshot` | gates `dep:swash` + embedded fonts in the member |
| `pty_session` | `par-term-emu-core/pty_session` | member gates `portable-pty`; `nix` moved to par-mux with the multiplexer, so the root forwards only |
| `serde` | `par-term-emu-core/serde` | `smallvec/serde`, `bitflags/serde` move to the member |
| `macro-yaml` | `par-term-emu-core/macro-yaml` | `dep:serde_yaml_ng` moves to the member |
| `mux` | `par-term-emu-core/mux` | member `mux` only exposes the two mux hooks (see promotions) |
| `ffi` | `par-term-emu-core/ffi` | member `ffi` gates `for_each_dirty_range*` and `event_fields` |
| `self-update` | `par-term-emu-core/self-update` | SHA-256/semver/tempfile deps live in the member's `self_update`; the feature is enabled by root `streaming-bin` and by the member's `mux-bin` |
| `otel` | `streaming`, `par-term-emu-core/otel`, `dep:opentelemetry` | thin per-binary OTLP config over the member's shared otel layer (ARC-001); par-mux's own `otel` feature (`par-term-emu-core/otel` + `dep:opentelemetry`) forwards the same way |
| `python`, `python-test` | `par-term-emu-core/python` | member `python` = optional `pyo3` dep hosting the `From<PtyError/GraphicsError/ScreenshotError> for PyErr` conversions (orphan rule: both types are foreign to the root) and `event_fields` |
| `sim` | (none) | stays a root marker feature; root keeps the `sim`+`python` `compile_error!` guard. Root `sim` resolves the member with no features |
| `rust-only`, `full`, `streaming`, `streaming-bin`, `mux-bin`, `attach`, `jemalloc`, `regenerate-proto` | (none directly) | root-only; they reach member features only through the forwards above |

Member feature `python` never builds bindings; it exists so the conversions
the root's `?` sites rely on can live next to the error types. The member
with no features compiles neither pyo3 nor swash nor portable-pty
(`scripts/check_features.sh` asserts it).

## Version train

- All members share the root's version (lockstep). This is behavior, not
  tidiness: the XTVERSION/DA reply in
  `terminal/sequences/csi/report.rs` embeds `env!("CARGO_PKG_VERSION")`,
  which after the move is the member's version.
- The root depends on the member with `path` + an exact `version = "=X.Y.Z"`
  pin, so a published root can only resolve the core it was built with.
- `make core-version-check` (wired into `checkall` and `release-check`) fails
  when `crates/par-term-emu-core/Cargo.toml`, the root version, or the root's
  dependency pin disagree. CLAUDE.md's version-sync list names the member
  manifest.
- `make set-version VERSION=X.Y.Z` (`scripts/set_version_train.py`, ARC-009)
  is the writer: it rewrites the five versions, the three exact pins, and
  the workspace `Cargo.lock` entries in one step, writes nothing when any
  site has drifted, and re-runs the core-version gate on the result.
  `make version-train-check` (in `checkall`) self-tests it on a temp copy.
- `par-term-emu-derive` keeps its independent version (unchanged).
- **Publish order:** derive (if bumped) → `par-term-emu-core` → `par-mux`
  → root. crates.io strips `path`, so each dependency must exist on the
  registry before its dependent publishes. `deployment.yml`
  (`publish-crates`) and `publish-crates.yml` publish each member with
  `cargo publish -p <member>` (skipped when the version already exists),
  then poll the sparse index (`index.crates.io`) for the version for up to
  10 minutes before the next step; a member that never appears fails the
  job. The root's dry run and publish come last. Publishing a brand-new
  crate name needs a `CARGO_REGISTRY_TOKEN` with the `publish-new` scope.

## Invariants

1. **Public-path identity.** Every `par_term_emu_core_rust::…` path that
   resolved before the move still resolves (re-exports in root `lib.rs`).
   Integration tests, benches, examples and the fuzz crate compile unchanged.
2. **Stub identity.** `make dev && make stubs` regenerates
   `python/par_term_emu_core_rust/_native.pyi` identical to the pre-move
   stub (version line exempt). `make stub-drift` is the proof; all pyclasses
   stay in the root crate.
3. **Token-identical moves.** Moved files are `git mv`s. The only edits
   inside the moved subtree are cross-boundary ones, listed below; `crate::`
   paths inside the subtree are unchanged because they stay intra-crate.
4. **FFI header identity.** `include/terminal_core.h` is byte-identical;
   cbindgen parses the member via `[parse] parse_deps = true`,
   `include = ["par-term-emu-core"]`.
5. **Test-count preservation.** Each pre-move `make test-rust` invocation's
   test total equals the sum of its root + member counterparts after the move.

## Terminal surface freeze — standing rationale (ARC-001)

`Terminal` is the workspace hub: graph in-degree 174 and about 1,120 direct
upstream references at depth 2 (audit 2026-11-22). The Python bindings
(`src/python_bindings/`), par-mux (`crates/par-mux/src/mux/pane/`),
streaming (`src/streaming/`), the C FFI (`src/ffi.rs`) and the screenshot
renderer all bind to the one flat struct, so any new field or method on it
has a blast radius across every consumer and every binding surface.

Owner decision 2026-11-23: the pyclass-migration watch (audit cycle
2026-11-06, watch card 01a1b40864df) is retired — the flat Python surface is
permanent, additive-only via new dedicated pyclasses per API area (parsight
decision 133). No structured migration will be planned.

That is the standing reason the freeze must never be relaxed:
`make api-surface-check` (method-count baselines for the flat `Terminal` and
`PtyTerminal` Python classes), `make terminal-fields-check` (field-count
ratchet on the Rust struct) and the pyclass-migration watch card. New
capability ships as its own pyclass or as a `pub(crate)` sub-struct in
`terminal/state.rs`. Baselines only ever go down, in the same commit as the
extraction that lowers them.

### Sequence handlers take capabilities, not `Terminal`

The field ratchet bounds the struct; reachability bounds what one handler
can touch. Every sub-struct field is `pub(crate)`, so a sequence handler
that takes `&mut Terminal` holds all of them at once, and a cross-cutting
change fans out to every handler that does. A handler under
`terminal/sequences/` therefore takes the sub-structs it uses:

1. Up to about four: plain parameters, as a free function or an inherent
   method on the sub-struct the handler mainly serves —
   `handle_decsace(modes: &mut TerminalModes, params: &Params)`,
   `dcs_put(dcs_state: &mut DcsState, byte: u8)`.
2. More than about four, or several handlers over the same state: one
   context struct named for the seam, its fields named for the capability
   (`grid`, `attrs`, `modes`, `margins`, …) and never a field of type
   `&mut Terminal`, plus one builder beside it that is the only function in
   the seam naming `Terminal` (`window_ctx` in `csi/window.rs`, `report_ctx`
   in `csi/report.rs`, `shell_ctx` in `osc/shell.rs`).
3. A handler stays on `&mut self` when a capability signature cannot express
   it, and its doc comment names the reason: it calls a `Terminal` method
   whose body needs the whole struct — RIS and DECSTR (`reset`,
   `soft_reset`), the print path (`write_char`, `Perform::print`),
   the alt-screen swap and synchronized-update flush behind the DEC
   private-mode table, and graphics placement (`add_placement`,
   `handle_iterm_image`) — or it is the root of a fan-out (the CSI and OSC
   dispatchers).

The rule is gated, not review-enforced (ARC-007): `make
handler-surface-check` (`scripts/check_handler_surface.py`) ratchets the
counts under `terminal/sequences/` — `handle_*(&mut self)` methods at 6,
and functions whose signature names `&mut Terminal` at zero outside the
three sanctioned builders, which the script's allowlist carries by path
and name (`csi/window.rs` `window_ctx`, `csi/report.rs` `report_ctx`,
`osc/shell.rs` `shell_ctx`). Test code is excluded; a baseline only ever
goes down, in the same commit as the extraction that lowers it.

Example: the router for XTWINOPS, DECSTBM/DECSLRM and the `$` rectangle
operations in `csi/window.rs` reaches twelve `Terminal` fields. It is

```rust
pub(super) fn handle_csi_window(ctx: WindowCtx<'_>, action: char, params: &Params, intermediates: &[u8])
```

over `WindowCtx { grid, attrs, modes, margins, cursor, size, window_ops }`,
built by `window_ctx(term: &mut Terminal)`; its three leaf handlers
(`handle_rect_ops`, `handle_xtwinops`, `handle_margins`) are free functions
over sub-structs.

## Locking design note — the single `Arc<RwLock<Terminal>>` (ARC-007 finding)

The PTY reader thread's `process()` takes the write lock and every query
takes read locks (`pty_session/`), so a full-scrollback export under heavy
output delays PTY ingestion, and vice versa. Accepted, not an impairment:

- Consumers are interactive; queries are short and the reader applies
  output in bounded chunks.
- `UpdateWaiter` plus the generation counter (`updates.rs`) bound how long
  a waiter can be starved and give pollers a cheap change signal instead
  of a held lock.
- The snapshot machinery (`GridSnapshot`, `grid/snapshot.rs`) already
  exists for replay.

Full-buffer text exports take this route (ARC-004):
`PtySession::{export_text, export_styled, scrollback}` (and the Python
`PtyTerminal` methods of the same names) hold the read lock only to take a
`TextExportSnapshot` (`terminal/export_snapshot.rs`, a clone of the primary
grid plus the alternate grid when it is active) and build the text after
the lock drops. `Terminal`'s own exports run the same grid functions, so
the two paths cannot drift. Screenshots and the other bounded queries still
read the live grid under the lock. Extend the snapshot to them when one of
them shows up as a measured stall.

## Cross-boundary edits (Phase 1)

Visibility promotions (`pub(crate)` → `#[doc(hidden)] pub`, feature gates
kept) are listed in the section below, filled from the compiler's E0603 /
E0616 / E0624 errors when the root is built with its widest feature set — no
speculative promotions.

Other edits inside the moved subtree:

- `terminal/mod.rs`: `event_fields` gate `any(python, python-test, ffi)` →
  `any(python, ffi)` (the member has no `python-test`; root `python-test`
  forwards member `python`).
- `terminal/tests/mod.rs`: drops the `ffi_tests` module (moved to root).
- `terminal/event_broker.rs`: the observer-panic `log::error!` pins
  `target: "par_term_emu_core_rust::terminal::event_broker"`, the module path
  it logged under before the move, so `RUST_LOG` filters keep matching.
- Doctests naming `par_term_emu_core_rust::` inside the member now name
  `par_term_emu_core::` (they compile against the member).
- Member `lib.rs` hosts the three `From<…> for PyErr` impls (moved verbatim
  from root `lib.rs`, gated on member `python`).

### Promoted items

Every item below was `pub(crate)` before the split and is now
`#[doc(hidden)] pub` (feature gates unchanged), because the compiler named it
when the root built with `--all-targets --features
python,streaming,mux,mux-bin,serde,streaming-bin,ffi,attach`. None is part of
the documented API; they are the root's private reach into the core.

| Item | Root consumer(s) |
|------|------------------|
| `terminal::GraphicsState` (struct only; its fields are `pub(crate)`) | mux pane/tests (through `Terminal::graphics`) |
| `Terminal::resize_deferred` | streaming `mux_factory` |
| `Terminal::set_retain_kitty_temp_files` (`mux`) | mux pane |
| `Terminal::for_each_dirty_range{,_since}` (`ffi`) | ffi |
| `terminal::event_fields` module + `EventField` + `event_fields()` (`python`/`ffi`) | ffi, python_bindings observer |
| `pty_session::PtyInputHandle` + `::write` + `PtySession::input_handle` (`mux`) | mux pane, mux dispatch |
| `pty_session::PtyInputHandle::write_parts_within` | python_bindings pty (`write`, `paste`) |
| `pty_session::HistorySearch` | python_bindings pty (`wait_for_text`) |
| `pty_session::TerminalWriter` + `PtySession::terminal_writer` | python_bindings pty |
| `pty_session::pixel_extent` | mux pane |
| `pty_session::dropped_by_name` | mux plugin hook environment (PM-024: the one list a pane child and a plugin hook both strip) |
| `PtySession::{resize_deferred, resize_with_pixels_deferred}` (`mux`) | mux pane |
| `graphics::{pixel_at_in, sample_half_block_in, cell_size_for, PlacedPixels}` (built through `PlacedPixels::new`) | python_bindings graphics |
| `terminal::fuzz_apc_filter` (`cfg(fuzzing)`) | the `apc_filter` cargo-fuzz target |
| `terminal::Terminal::fuzz_file_transfer_caps` (`cfg(fuzzing)`) | the `iterm_transfer` cargo-fuzz target |

**Gate (ARC-005).** `make doc-hidden-check` (`scripts/check_doc_hidden.py`,
part of `checkall`) extracts the member's `#[doc(hidden)] pub` set from
`src/**/*.rs` and fails when it differs from the baseline below. Adding a
promotion fails, and so does leaving an entry here after it went back to
`pub(crate)`. Update the baseline and the table together. It is also a
shrink-only ratchet (ARC-002): `MAX_FIELDS` (0) and `MAX_ITEMS` live in the
script, not here, so a promotion cannot be landed by editing this block
alongside the source. Removing items means lowering `MAX_ITEMS` in the same
commit; the gate prints the number. Entries are
`<module>::<owner>::<name> (<kind>)`, keyed by module rather than file, so
moving an item between files of one module keeps the baseline valid.

**Policy: promote methods, never fields.** A promoted field lets any
embedder of the published crate write core state directly and bypass every
invariant. A promoted method keeps the invariant inside the core. The 13
`field` entries that predated the gate (ARC-002) were migrated: the fields
are `pub(crate)` and consumers read through `Terminal::{grid, graphics_store,
graphics_store_mut, cell_dimensions, set_cell_dimensions, pixel_size,
set_pixel_size}`, `Cell::{c, flags, width}`, and `PlacedPixels::new`. No
field may be promoted again.

<!-- doc-hidden-baseline:begin -->
- `graphics::PlacedPixels (struct)`
- `graphics::cell_size_for (fn)`
- `graphics::pixel_at_in (fn)`
- `graphics::sample_half_block_in (fn)`
- `pty_session::HistorySearch (re-export)`
- `pty_session::HistorySearch (struct)`
- `pty_session::PtyInputHandle (re-export)`
- `pty_session::PtyInputHandle (struct)`
- `pty_session::PtyInputHandle::write (fn)`
- `pty_session::PtyInputHandle::write_parts_within (fn)`
- `pty_session::PtySession::input_handle (fn)`
- `pty_session::PtySession::resize_deferred (fn)`
- `pty_session::PtySession::resize_with_pixels_deferred (fn)`
- `pty_session::PtySession::terminal_writer (fn)`
- `pty_session::TerminalWriter (struct)`
- `pty_session::dropped_by_name (fn)`
- `pty_session::dropped_by_name (re-export)`
- `pty_session::pixel_extent (fn)`
- `pty_session::pixel_extent (re-export)`
- `terminal::EventField (enum)`
- `terminal::GraphicsState (struct)`
- `terminal::Terminal::for_each_dirty_range (fn)`
- `terminal::Terminal::for_each_dirty_range_since (fn)`
- `terminal::Terminal::resize_deferred (fn)`
- `terminal::Terminal::set_retain_kitty_temp_files (fn)`
- `terminal::event_fields (fn)`
- `terminal::event_fields (mod)`
- `terminal::fuzz_apc_filter (fn)`
- `terminal::Terminal::fuzz_file_transfer_caps (fn)`
<!-- doc-hidden-baseline:end -->

Not promoted: `Cell::{combining, fg, bg, underline_color}`. One root test
helper (`crates/par-mux/src/mux/persist.rs` `marker_cell`, in the root at
the time) built a `Cell` with a
functional-update literal, which needs every field visible; promoting those
four would leak the crate-private `PackedColor` types. The helper now builds
the cell with `Cell::new(c)` (same value), since `Cell::c` is no longer a
public field.

Root-side edits outside the move: `src/lib.rs` (re-exports, `ffi_tests`
wiring, the PyErr impls moved out), `crates/par-mux/src/mux/persist.rs`
(the helper above),
`Cargo.toml` (member dep, forwarded features, core-only deps and the
`proptest` dev-dep removed), `cbindgen.toml` (`parse_deps`).

## Phase 2 — the `par-mux` member (done)

`src/mux` → `crates/par-mux/src/mux`, `src/bin/par_mux` → <!-- doc-path: example -->
`crates/par-mux/src/bin/par_mux`, and the eleven `tests/mux_*.rs` suites plus
`tests/common` and `tests/assets` → `crates/par-mux/tests/`, all by `git mv`. <!-- doc-path: example -->
`tests/mux_feature_isolation.rs` stays in the root: it guards the root's
`mux` feature gate.

- **Crate shape.** par-mux's `lib.rs` declares `#[cfg(feature = "mux")] pub
  mod mux;` and nothing else. At the move it also re-exported, crate-private,
  the core modules the moved tree named through `crate::` so those paths
  resolved with no edits; ARC-133 rewrote every such path to
  `par_term_emu_core::…` and deleted the shims. Root `lib.rs` replaces `pub mod mux;`
  with `#[cfg(feature = "mux")] pub use par_mux::mux;`: every
  `par_term_emu_core_rust::mux::…` path is unchanged (par-term's imports were
  checked against it).
- **Features.** As of the phase-2 split — several sets have widened since (for
  example the member's `mux-bin` now also carries the agent-integration
  installers, `skill_installer`/`jsonc-parser`, and `self-update`); the
  members' `Cargo.toml` files are authoritative. Member: `mux` (interprocess, toml, dirs, nix, and on Windows
  widestring/windows-sys, plus `serde`), `serde` (forwards core `serde`),
  `mux-bin` = `mux` + clap (the `[[bin]] par-mux` target), `attach` =
  `mux-bin` + crossterm/ratatui. Root: `mux = ["dep:par-mux", "par-mux/mux",
  "par-term-emu-core/mux", "pty_session", "interprocess", "serde"]`,
  `mux-bin = ["mux", "par-mux/mux-bin"]`, `attach = ["mux-bin",
  "par-mux/attach"]`, `serde` adds `par-mux?/serde`. The root keeps
  `interprocess` (the streaming `MuxSessionFactory` dials the daemon socket)
  and `clap`/`libc` (the streamer); `toml`, `dirs`, `crossterm`, `ratatui`,
  `widestring`, `windows-sys` and the `par-mux` `[[bin]]` left the root.
- **Binary.** `cargo build -p par-mux --bin par-mux --features mux-bin`.
  **Breaking for installers:** `cargo install par-term-emu-core-rust --bin
  par-mux` no longer works; install from the `par-mux` crate.
- **Versioning.** par-mux is lockstep with the root; root pins `par-mux =
  "=X.Y.Z"` and par-mux pins `par-term-emu-core = "=X.Y.Z"`. `make
  core-version-check` gates all three edges.
- **Build stamp.** `mux::build_stamp()` reads `PAR_TERM_CORE_BUILD_SHA` from
  the member's own `build.rs` (the root's stamp code moved with it).
- **Edits inside the moved subtree:** `client.rs` `MuxClient::connect_bounded`
  `pub(crate)` → `#[doc(hidden)] pub` (its only caller is the root's
  `streaming::roster_watcher`; the `expect(dead_code)` keyed on root-only
  features went with it); `command/tests.rs` resolves the fuzz corpus at
  `../../fuzz/corpus/…`. Moved tests and the binary rename
  `par_term_emu_core_rust::mux` → `par_mux::mux`, and
  `par_term_emu_core_rust::{tmux_control, terminal}` →
  `par_term_emu_core::…` (the member cannot depend on the root without a
  cycle).
- **Log targets.** The 31 direct `log::` macro sites in the mux tree log
  under their module path, so their default target moves from
  `par_term_emu_core_rust::mux::…` to `par_mux::mux::…`. Unlike the Phase 1
  `event_broker` pin, these are not pinned: par-term does not filter on that
  target. The `debug_*!` sites use the core's fixed target and are unchanged.
- **`mux::attach` public surface (ARC-134).** The supported API is
  `attach::{run, run_with_mode, AttachOptions, AttachMode, AttachError}`.
  The implementation modules (`conn`, `input`, `layout`, `render`,
  `status`, `tabs`) are `pub(crate)`; none existed at the published
  `v0.58.0` tag, so narrowing them was not a semver break. The
  `#[doc(hidden)] attach::test_support` module re-exports the few items the
  `crates/par-mux/tests/mux_attach.rs` integration suite drives directly (`AttachConn`,
  `parse_layout_triple`, `PaneRenderer`, `Glyphs`) and is not part of the
  supported API. par-term imports none of these paths.
- **Test-count preservation** (`rust-only,mux-bin,serde,attach`, all
  targets): 1019 before; after, root 64 (lib 1, `mux_feature_isolation` 1,
  the non-mux suites 62) + par-mux 955 (lib 798, bin 8, integration 149).

## Follow-on phases (O2)

- **Phase 3 — root shell cleanup (done).** Root keeps only `streaming`,
  `python_bindings`, `ffi`, `prelude`, binaries, and re-exports; the publish
  workflow gained the par-mux step; docs (ARCHITECTURE.md crate diagram)
  were updated.
