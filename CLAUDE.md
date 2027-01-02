# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project Overview

Rust terminal emulator library with Python 3.12+ bindings (PyO3). Provides VT100/VT220/VT320/VT420/VT520 compatibility with PTY support, streaming server, screenshot rendering, and graphics protocols (Sixel, iTerm2, Kitty).

**Sister Projects** (keep config files, CLI options, and features in sync):
- `../par-term-emu-tui-rust` - Python TUI application ([GitHub](https://github.com/paulrobello/par-term-emu-tui-rust), [PyPI](https://pypi.org/project/par-term-emu-tui-rust/))
- `../par-term` - Rust terminal frontend ([GitHub](https://github.com/paulrobello/par-term))

## Build Commands

```bash
make setup-venv          # Initial setup: creates .venv, installs deps
make dev                 # Build library (release mode via maturin, streaming included) - USE THIS, not cargo build
make dev-streaming       # Alias of make dev (streaming is in pyproject's [tool.maturin] features)
make checkall            # All quality checks (run before every commit)
make checkall-ci         # CI-parity gate: checkall + Windows MSVC cross-target checks (cross-target-check, -D warnings) + the CI mux-test job's suites (nextest, serial) + the streaming Python-binding tests (test-python-streaming-ci) + stub drift (stub-drift; run before pushing)
make ffi-header          # Regenerate include/terminal_core.h with cbindgen (after FFI surface changes)
make stubs               # Regenerate python/par_term_emu_core_rust/_native.pyi (after Rust-side binding changes; run after make dev)
make completions         # Regenerate crates/par-mux/completions/ shell scripts (after any clap flag/subcommand/doc change in crates/par-mux/src/bin/par_mux/main.rs; completions-check in checkall fails otherwise)
make release-check       # Pre-release gates: version-lockstep checks + release-notes presence
make check-published     # Live: every workspace member's packaged form vs crates.io (STALE = bump first; needs network; fails by design after a source change until the next bump)
make check-publish-graph # Live: the packaged root as a registry-only consumer (add --patch-missing before the members are published)
make bench               # Criterion VTE throughput benchmarks
make fuzz-all            # All eleven cargo-fuzz targets (fuzz-terminal_process, fuzz-sixel, fuzz-kitty, fuzz-apc_filter, fuzz-tmux_control, fuzz-mux_parse_command, fuzz-mux_hook_report, fuzz-attach_input, fuzz-ipc_rows, fuzz-iterm_transfer, fuzz-cell_border)
```

**Never use `cargo build` directly** for PyO3 modules - it will fail at link stage. Always use `make dev` (maturin).

Make targets call bare `python3` and need ≥3.11 (`tomllib`); a shell that resolves `python3` to the macOS system 3.9 fails `derive-version-check` instantly. Prefix gate runs with `PATH="$PWD/.venv/bin:$PATH"`.

### Running Tests

```bash
make test                # Run all tests (Rust + Python)
make test-rust           # Rust tests only
make test-python         # Python tests only (rebuilds first)
make test-pty            # PTY test family

# Single Rust test in the terminal core (terminal/grid/pty_session/graphics/screenshot/…
# live in the par-term-emu-core member; a root `cargo test` filter matches 0 of them)
cargo test -p par-term-emu-core test_name
cargo test -p par-term-emu-core --features pty_session,screenshot,serde test_name   # feature-gated core tests

# Single Rust test in the par-mux member (the mux tree + its integration suites)
cargo test -p par-mux --features attach test_name

# Single Rust test in the root crate (streaming, python_bindings, ffi)
cargo test --lib --no-default-features --features pyo3/auto-initialize test_name

# Single Python test file
uv run pytest tests/test_terminal.py -v

# Single Python test function
uv run pytest tests/test_terminal.py::test_function_name -v

# Rust streaming tests
cargo test --lib --no-default-features --features pyo3/auto-initialize,streaming test_name

# mux_factory streaming tests (the module is gated behind `mux`; the flag set
# above matches 0 of them silently)
cargo test --lib --no-default-features --features pyo3/auto-initialize,streaming,mux mux_factory

# C FFI tests (src/ffi.rs compiles only with the `ffi` feature — without it the filter matches 0 tests)
cargo test --lib --no-default-features --features pyo3/auto-initialize,ffi ffi
```

The `--no-default-features --features pyo3/auto-initialize` flags are required because:
- Default feature enables `extension-module` which prevents linking during tests
- `auto-initialize` bootstraps the Python interpreter for Rust test environment

### Code Quality

```bash
make lint                # Rust clippy + fmt (auto-fix)
make lint-check          # Non-mutating gate checkall runs: fmt --check, clippy, ruff, pyright
make lint-python         # Python ruff format + check + pyright
make fmt                 # Rust format only
make fmt-python          # Python format only
```

### Local Windows VM (compile checks)

A local Parallels **Windows 11** VM validates Windows-only compile issues locally instead of waiting on a GitHub Actions round trip. Use it before claiming a Windows fix lands (mux, PTY, `cfg(windows)` code) — CI remains the final gate. One command per `prlctl exec`; chained commands with redirects are unreliable through it (verified 2026-09-24).

```bash
# 1. Boot/resume (skip if `prlctl list -a` shows running)
prlctl start "Windows 11"

# 2. Tarball the source on the Mac (~6.6 MB) and serve it
git archive HEAD --format=tar.gz -o /tmp/ptecr-src.tgz
python3 -m http.server 8931 --bind 0.0.0.0 --directory /tmp &   # host IP from the VM is 10.211.55.2.
#    --directory /tmp keeps the served root correct regardless of cwd; if port 8931 is
#    held by a stale server from a dead session (lsof -iTCP:8931 -sTCP:LISTEN, age in
#    `ps -o etime`), kill it or serve on another port — a stale root serves 404 HTML.

# 3. Fetch + extract in the VM (separate exec calls)
prlctl exec "Windows 11" cmd /c "curl -s -o C:\ptecr-test\src.tgz http://10.211.55.2:8931/ptecr-src.tgz"
prlctl exec "Windows 11" cmd /c "cd C:\ptecr-test && tar -xf src.tgz"

# 4. Compile gate (test code needs --all-targets on Windows; --locked works — Cargo.lock is tracked and git archive ships it).
#    NOTE: --all-targets alone runs DEFAULT features, which do NOT include mux —
#    cfg(windows) mux code compiles only under the explicit feature set (SEC-112,
#    2026-09-27: --all-targets passed while the mux test build failed on it). For
#    mux/pty changes, run step 4b's feature set as a check too:
prlctl exec "Windows 11" cmd /c "cd C:\ptecr-test && cargo check --locked --all-targets"
prlctl exec "Windows 11" cmd /c "cd C:\ptecr-test && cargo check --locked -p par-mux --lib --tests --features mux-bin"

# 4b. Optional: run a lib test suite on the VM (no python needed with rust-only).
#     As of 2026-09-26 the mux:: filter is expected to PASS on Windows.
#     kitty_temp_file_graphic_survives_for_client_mirrors is #[cfg(unix)] by
#     design (card 01a0defb073c77d397cd7e61ffe22360): conhost's VT parser
#     consumes APC (ESC _ … ST), so a kitty escape never crosses a ConPTY
#     pane — the test asserts the daemon-retain/mirror-delete contract
#     where the medium exists.
#     A FULL run (no mux:: filter) also executes the integration targets
#     (mux_daemon/mux_cli/…), whose panes pipe through `tr` etc. from Git's
#     usr\bin — hosted runners carry that dir on PATH, the VM does NOT, so
#     prepend it for the session or those tests fail with "'tr' is not
#     recognized" (measured 2026-09-29, Windows 26200; everything passes
#     with it). Serve a one-line vmtest.ps1 over the same HTTP port rather
#     than quoting $env: through prlctl+cmd+powershell.
#     PATH matters for REPRODUCTION too, not just passing: worktree-remove
#     dispatch tests hold their checkout with a live `sleep 60` pane, which
#     resolves only with Git's usr\bin on PATH (measured 2026-11-18 — with
#     it, the ungated worktree_remove tests fail exactly like windows-latest
#     CI; without it the pane dies instantly and the tests false-green).
#     Replicate a CI environment dimension at a time: live panes (PATH),
#     test cwd inside a repo, 8.3 TEMP names, user-vs-SYSTEM.
#     Also measured 2026-09-29 (Windows 26200): cmd.exe under ConPTY ECHOES
#     a `\n`-terminated line but never SUBMITS it — a typed Enter must be
#     `\r` (26100 submitted `\n`; CI intermittents during the image rollout
#     were mixed runner builds, card 01a0ee2fcfa67d62bb9b9906a353deea).
#     Measured 2026-10-05 (Windows 26200): the first PTY update after a
#     cmd.exe spawn arrives ~30-80 ms in with an EMPTY screen (ConPTY setup
#     output, not the prompt). A Ctrl+C written then kills cmd.exe with
#     0xC000013A (STATUS_CONTROL_C_EXIT) and later writes fail with
#     NotStartedError. Tests that send ^C must wait for the prompt text
#     (`>`), not for "any update".
#     The prompt is not enough on a loaded guest: cmd.exe draws it before it
#     starts to read, and a ^C in that gap redraws nothing (measured
#     2026-12-24, 5 of 6 lost with 8 spinners on 4 cores, 0 of 6 after a
#     1.5 s settle). Resend the ^C until the screen updates.
#     The guest has a C:\tmp, which windows-latest does not: a Windows test
#     that uses /tmp passes here and fails in CI.
prlctl exec "Windows 11" cmd /c "cd C:\ptecr-test && cargo test --locked -p par-mux --lib --features mux-bin mux:: -- --test-threads=1"

# 5. Cleanup: pkill -f "http.server 8931"; prlctl stop "Windows 11"
```

Caveats: the VM is **aarch64** (Windows-on-ARM), not x86_64 like CI — it catches Windows-only source issues (paths, `cfg(windows)`, named pipes, shell differences) but not x86_64-specific codegen. Toolchain lives in the VM (rustup stable; refresh with `prlctl exec "Windows 11" cmd /c "rustup update"`). The extract in step 3 overwrites source but keeps `target/`, so re-checks after the first (1m38s cold, measured 2026-09-24) finish in seconds — but `tar -xf` never DELETES: after a refactor that moved files (e.g. the ARC-007 bin move into the member), a stale root `src/bin/par_mux/` from an older extract auto-discovered as a phantom bin and failed 48 errors (measured 2026-10-28). Wipe everything except `target/` before re-extracting: `powershell -Command "Get-ChildItem -Force -Exclude target | Remove-Item -Recurse -Force"`. Run the whole playbook from the **main checkout** — a worktree-isolated session's safety layer refuses `prlctl exec` and shell commands whose arguments are computed at runtime (`$(…)` substitutions), so the playbook is unrunnable from worktrees (validated from main twice on 2026-09-25). A harness agent worktree ran `prlctl exec` directly on 2026-12-12; where the layer does refuse, it refuses arguments computed at runtime, so keep the commands in a script. <!-- doc-path: example -->

**Running tests in the guest (measured 2026-12-12).** `prlctl exec` runs as `SYSTEM` with `TEMP=C:\WINDOWS\TEMP`. The guest's toolchain can lag the workspace's `rust-version`, and a lagging guest fails at once with `rustc 1.100.0 is not supported by the following packages`: run `rustup update stable` first. Put any cargo line that carries `--` in a batch file and run that file; the bare `--` in the exec string returns prlctl-level 255. The exec transport fails about one call in four with `PrlJob_GetResult: Invalid argument`, which is a retry, not a wedge. The attach unit tests need an interactive console: `no_daemon_path_reports_no_daemon_without_spawning` wedges under `prlctl exec` and three `mux::attach::render` tests fail there, so run the lib suite with `--skip attach`. Of the integration targets only `mux_cli` has tests that are not ignored on Windows. <!-- doc-path: example -->

### Streaming Server & Web Frontend

```bash
make streamer-run        # Build + run streaming server on ws://127.0.0.1:8099
make streamer-run-http   # With HTTP server serving web_term/
make web-build-static    # Build Next.js frontend → web_term/ (run after frontend changes)

# Proto regeneration (after editing proto/terminal.proto)
make proto-rust          # Generate terminal.pb.rs
make proto-typescript    # Generate TypeScript proto code
make web-build-static    # Rebuild frontend with new proto
```

## Architecture

### Crate Structure

The crate produces three artifacts:
- **Python extension** (`cdylib`): Built via maturin, exposes `par_term_emu_core_rust._native` module
- **Rust library** (`rlib`): For use by other Rust projects (e.g., `par-term`)
- **Streaming server binary** (`par-term-streamer`): Requires `streaming-bin` feature flag

It is a Cargo workspace (ARC-007 O2): the terminal core (`Terminal`, grid, sequences, PTY session, graphics, screenshot, tmux control parser, text/unicode utils) lives in the **`par-term-emu-core`** member at `crates/par-term-emu-core/`; the multiplexer (`mux` + `mux::attach` + the `par-mux` binary) lives in the **`par-mux`** member at `crates/par-mux/`; the root crate keeps streaming, Python bindings, FFI, and the streamer binary, and re-exports every core module and `mux` at its historical `par_term_emu_core_rust::…` path. Boundary, feature mapping, and version train: `crates/par-term-emu-core/DESIGN.md`. Core-only tests run with `cargo test -p par-term-emu-core [--features …]` (no pyo3 flags needed).

### Feature Flags

| Feature | Purpose |
|---------|---------|
| `python` (default) | PyO3 bindings with `extension-module`; also enables `pty_session`, `screenshot`, and `macro-yaml` |
| `python-test` | The `python` feature's dependencies with `pyo3/auto-initialize` instead of `extension-module`, so the bindings (and their unit tests) link a real interpreter under `cargo test` |
| `screenshot` | Terminal-to-image renderer (embedded fonts + swash/image). Enabled by `python`/`python-test`; excluded from `sim` since 0.54.0 — render-capable sim embedders add `features = ["sim", "screenshot"]` (ENH-024). Free functions: `screenshot::render_terminal` / `save_terminal`; the `Terminal::screenshot*` forwarders were removed in 0.55.0 |
| `pty_session` | Real PTY backend (`PtySession`/`PtyTerminal`): portable-pty + Unix signals. Auto-enabled by `python`, `streaming-bin`, and `mux` |
| `streaming` | Library streaming: WebSocket server, protobuf, TLS, HTTP. Excludes the binary-only CLI/logging/download deps (see `streaming-bin`) |
| `self-update` | Shared checksum-required GitHub release updater in the core member (`self_update`), forwarded by the root. Enabled by root `streaming-bin` and member `mux-bin`; adds SHA-256, semver, and temporary-file dependencies. Uses curl for bounded HTTPS downloads. |
| `streaming-bin` | Standalone `par-term-streamer` binary only: CLI/logging/download deps on top of `streaming` (also enables `pty_session` and `macro-yaml`) |
| `otel` | OTLP metrics for the streaming server (kanban 01a18331, patterned on par-rt-db ENH-018): opt-in OpenTelemetry instruments under the runtime gate `--otel-enabled`/`PAR_TERM_STREAMER_OTEL_ENABLED`; default builds carry no OpenTelemetry code or deps. The shared OTLP layer (grammar, provider lifecycle, reporting exporter) lives in the core member's `otel` feature, which this and par-mux's `otel` feature forward to (ARC-001); per-binary instrument facades stay in `src/streaming/metrics/` and `crates/par-mux/src/mux/metrics/`. Implies `streaming`. Gate: `make otel-check` |
| `mux` | `par-mux` multiplexer library, re-exported from the `par-mux` member as `crate::mux`: PTYs, session tree, control-mode socket, on-disk persistence. Enables `par-mux/mux`, `pty_session`, `interprocess` (for the streaming `MuxSessionFactory`), and `serde`. No `clap` |
| `mux-bin` | Forwards to the `par-mux` member's `mux-bin` (`mux` + `clap`, plus the agent-integration installers and `skill_installer` (`jsonc-parser`)). The binary builds from the member: `cargo build -p par-mux --bin par-mux --features mux-bin` |
| `attach` | The `par-mux attach` client (`crate::mux::attach`): raw-mode terminal attach with size/keypress reads and SIGWINCH resize reports (crossterm + ratatui pane renderer). Forwards to `mux-bin` + `par-mux/attach` |
| `macro-yaml` | `Macro::{save_yaml, load_yaml, to_yaml, from_yaml}` via `serde_yaml_ng`. Enabled by `python`, `python-test`, and `streaming-bin` |
| `serde` | Serde derives on the replay-snapshot types (`TerminalSnapshot`/`GridSnapshot` and their leaves) — the on-disk format for par-mux persistence |
| `ffi` | The C ABI (`src/ffi.rs`, `ptec_terminal_*` exports). Off by default so Python wheels export no C symbols; `make xcframework` builds `rust-only,ffi` (ARC-112) |
| `rust-only` | No Python bindings (empty convenience feature) |
| `sim` | Headless profile: grid + terminal only (no PTY/python/streaming/screenshot — screenshot is opt-in since 0.54.0). For pure-Rust embedders, e.g. a server-side screen model |
| `full` | `python` + `streaming` + `streaming-bin`; deliberately excludes `mux`/`attach` (add them explicitly) |
| `regenerate-proto` | Rebuild protobuf from `proto/terminal.proto` |
| `jemalloc` | Better server performance (non-Windows) |

### Data Flow

```text
Input bytes → VTE Parser → Perform trait callbacks → Terminal state (Grid/Cursor) → Python API queries
                           (crates/par-term-emu-core/src/terminal/sequences/)   (crates/par-term-emu-core/src/terminal/mod.rs)        (src/python_bindings/)
```

### Key Source Layout

- `crates/par-term-emu-core/src/terminal/mod.rs` - Main `Terminal` struct, construction, and `process()`; its ~30 `pub(crate)` state sub-structs live in `terminal/state.rs`, and themed `impl Terminal` blocks in sibling files (`modes_api.rs`, `host_config.rs`, `damage.rs`, `tmux_api.rs`, …; ARC-003)
- `crates/par-term-emu-core/src/terminal/sequences/` - VTE escape sequence handlers, split into `csi/`, `osc/`, `dcs/` directories (each with `mod.rs` + per-topic files) plus a single `esc.rs`
- `crates/par-term-emu-core/src/terminal/write.rs` - Character writing logic
- `crates/par-term-emu-core/src/terminal/trigger.rs` - Regex-based output pattern matching
- `crates/par-term-emu-core/src/grid/` - 2D terminal buffer with scrollback (boxed screen rows and a deque of boxed scrollback rows), split into `mod.rs`, `edit.rs`, `erase.rs`, `export.rs`, `rect.rs`, `scroll.rs`, `snapshot.rs` (`GridSnapshot`, re-exported by `terminal::replay_snapshot`), `zone.rs`
- `crates/par-term-emu-core/src/pty_session/` - PTY session: `mod.rs` (struct, construction, Drop, `UpdateWaiter`), `lifecycle.rs` (spawn/wait/kill), `io.rs` (writes, input handle, resize/SIGWINCH), `query.rs` (terminal access/export), `updates.rs` (generation counter), `coprocess.rs`, the image filter `image_strip.rs`, and the background reader thread (`reader.rs`)
- `src/python_bindings/` - PyO3 wrappers (`terminal/` directory with `mod.rs` + themed `*_api.rs` files, `pty.rs`, `streaming.rs`, `types/` directory of data types, `enums.rs`, `common.rs`)
- `src/streaming/` - WebSocket streaming protocol; `mux_factory.rs` + `mux_factory/` is the streamer-to-par-mux bridge (`lifecycle.rs` session factory, `stream.rs` pane output and input, `mirror.rs` mirror protocol, `control.rs` control-socket reads, `upload.rs`)
- `crates/par-mux/src/mux/` - par-mux multiplexer daemon (the `par-mux` workspace member; binary at `crates/par-mux/src/bin/par_mux/`, integration suites in `crates/par-mux/tests/`) (tmux control mode over a local socket; `server/` accept loop + client/protocol/broadcast/reap/endpoint seams + `dispatch/` per-command-group handlers + `command/` per-verb parsing + `persist.rs` + `persist/` on-disk state (`format.rs` schema types and restore bounds, `save.rs`, `restore.rs`, `state_file.rs` paths and lock, `layouts.rs` named layouts) + `tree/` session tree (`mod.rs` types and lookups, `lifecycle.rs`, `layout_ops.rs`) + `hooks/` hook-report grammar (`mod.rs` dispatch, `report.rs`, `telemetry.rs`, `release.rs`)) — operational reference in `docs/MUX.md`
- `crates/par-term-emu-core/src/screenshot/` - Terminal-to-image rendering (embedded JetBrains Mono + Noto Emoji fonts)
- `crates/par-term-emu-core/src/graphics/` - Unified Sixel/iTerm2/Kitty graphics (all normalized to `TerminalGraphic` with RGBA)
- `src/lib.rs` - Root module declarations, the core re-exports, and `_native` PyO3 module registration
- `crates/par-term-emu-core/src/lib.rs` - Core module declarations and the `From<…> for PyErr` conversions for core error types (member feature `python`)

### Streaming Protocol Layers

When modifying the streaming protocol, changes flow through 3 layers:

1. **`proto/terminal.proto`** → `src/streaming/terminal.pb.rs` (generated, don't edit directly)
2. **`src/streaming/protocol/`** - App-level types (`ServerMessage`, `ClientMessage`, `EventType` enums), split into per-direction modules (`server_messages.rs`, `client_messages.rs`, `events.rs`, `common.rs` shared leaves, `mux_types.rs`) re-exported from `mod.rs`
3. **`src/streaming/proto.rs`** - Conversion between app types ↔ protobuf wire format: message-level `From`/`TryFrom` are generated by `#[derive(ProtoConvert)]` on the `protocol/` module enums/structs; `proto.rs` holds the per-field `ToWire`/`FromWire` impls and `wire::*` field rules (clamps, presence checks). `proto_golden_tests.rs` pins the wire bytes

Also update:
- Python dict shape: derived by `#[derive(PyDictConvert)]` on the same `protocol/` module types (`src/python_bindings/streaming.rs` is generic over it and needs no per-message edit). Add `#[pydict(..)]` attrs only for a non-default shape; `src/streaming/py_convert.rs` holds the few hand-written escape hatches
- `tests/test_streaming.rs` - Integration tests (use `..` in destructuring for forward compat)
- `src/streaming/session.rs` - `build_connect_message()` (`SessionRegistry`) when extending `Connected`

### PTY Architecture

`PtySession` wraps `Arc<RwLock<Terminal>>` (using `parking_lot::RwLock` — no poisoning). The background reader thread takes the write lock to `process()` PTY output; queries take read locks. The `running` flag (`Arc<AtomicBool>`) is best-effort; use `try_wait()`/`wait()` for precise exit status.

## Development Workflows

### Adding ANSI Sequences
1. Add handler in `crates/par-term-emu-core/src/terminal/sequences/{csi,osc,dcs}/` or `esc.rs`
2. Implement grid/cursor changes if needed
3. Add tests (Rust + Python)
4. VT parameter 0 or missing defaults to 1

### Adding Streaming Message Types
1. Update the `src/streaming/protocol/` module (enum variant + constructors in the type's per-direction file)
2. Conversions are derived (`ProtoConvert`): add `#[proto(oneof_variant/message = ..)]` if the pb names differ; touch `src/streaming/proto.rs` only for a new field type pair (`ToWire`/`FromWire`) or a field rule (`#[proto(with = ..)]`); add a fixture to `proto_golden_tests.rs` and regenerate its golden
3. Python dicts are derived (`PyDictConvert`): add `#[pydict(..)]` attrs on the new variant only when its dict shape differs from one key per field (`type`, `default`, `nested`, `nested(keep_empty)`, struct-field `skip`, or a `py_convert.rs` escape hatch)
4. Update `tests/test_streaming.rs`
5. If extending `Connected`: add one method on `ConnectedBuilder` (+ the field in `Connected`/builder/build()) — the single edit site — and update `build_connect_message()` in `session.rs`; do NOT add new partial constructors

### Adding PTY Features
1. Modify `PtySession` in `crates/par-term-emu-core/src/pty_session/` (the concern file: `lifecycle.rs`, `io.rs`, `query.rs`, `updates.rs`, `coprocess.rs`)
2. Add Python wrapper in `src/python_bindings/pty.rs`
3. Ensure thread safety (Arc/Mutex or atomics)
4. Update generation counter for state changes

### Python API Conventions
- Return tuples: `(col, row)` for coordinates, `(r, g, b)` for colors
- Return `None` for invalid positions (no exceptions)
- Keep logic in Rust, Python wrappers thin

## Critical Reminders

- **Build**: Never use `cargo build` for PyO3 modules; use `make dev` (maturin)
- **Threading**: Never hold mutex while calling Python (GIL deadlock)
- **Unicode**: Use `unicode-width` crate (wide chars = 2 cols)
- **Bounds**: Validate col/row before grid access
- **Mouse**: VT coords are 1-indexed, internal are 0-indexed
- **Terminal events**: Queued in `terminal_events` vec, polled via `poll_events()` which takes/clears them

- **par-mux config location**: the daemon reads `~/Library/Application Support/par-mux/config.toml` (`dirs::config_dir()`; `PAR_MUX_CONFIG` overrides). `~/.config/par-mux/` is never read. `par-mux --gen-config` refuses to print while the file exists; a `--gen-config --force` rewrites it, keeping the settings, machines and themes the loader reads and dropping comments, unknown keys, invalid values and everything in a file that does not parse. After editing, `par-mux --cmd reload-config` applies the live `[daemon]` settings and prints one report line per setting.

## Workflow Rules

- Never push unless the user requests it
- Always run `make checkall` and fix all issues before pushing
- PyPI caps the project at 10 GiB across every file and enforces the cap per uploaded file, so an over-cap release publishes partially (0.98.0, 2026-12-07: 4 of 16 files, after the GitHub Release and crates.io had published). `deployment.yml` runs `scripts/check_pypi_quota.py` in `version-check` (an estimate, ahead of the release gate) and again in the PyPI job before the first upload; the cap is the `PYPI_PROJECT_LIMIT_GB` repository variable. To free space, delete old releases in the PyPI manage UI (yanking frees nothing), then `gh run rerun <run id> --failed`.
- Tests labeled `#[ignore = "load-sensitive ..."]` (the PTY/attach integration suites and timing-pinned render tests) are skipped by default `cargo` runs and by `make checkall`, with a deferred count printed; run exactly that set with `make test-rust-sensitive`. `make checkall-ci` keeps full coverage (its nextest legs pass `include-ignored`) and is the done gate for any change touching labeled tests — bare `checkall` no longer covers them.
- Tests follow "Timing in tests" in CONTRIBUTING.md: a failure under load is a defect, and `make test-timing-check` ratchets short deadlines and elapsed-time limits.
- Always add tests and update documentation for new features
- Always ensure the Python bindings are in sync with method signatures
- When bumping project version make sure CHANGELOG.md is updated
- Note breaking changes in changelog and README "What's New" sections
- Always run `make web-build-static` after updating the web terminal frontend
- **Every TUI-related mux setting ships in the settings dialog**: any `[client]` config.toml setting that affects the attach TUI must be editable in the sidebar menu → settings dialog (`crates/par-mux/src/mux/attach/render/modal_settings.rs`). Adding or changing such a setting without exposing it there is incomplete work.

### Version and Python Binding Sync (CRITICAL)

**Version Sync**: When bumping version, update ALL of these files to the same version. `make set-version VERSION=X.Y.Z` (`scripts/set_version_train.py`) rewrites every site below plus the three `Cargo.lock` workspace entries in one step and refuses (writing nothing) if any site has drifted; `derive/` is never touched:
- `Cargo.toml` (the `version` key)
- `pyproject.toml` (the `version` key)
- `python/par_term_emu_core_rust/__init__.py` (`__version__ = "X.Y.Z"`)
- `crates/par-term-emu-core/Cargo.toml` (the `version` key) **and** the root's `par-term-emu-core = { …, version = "=X.Y.Z" }` pin — lockstep, gated by `make core-version-check` (the XTVERSION reply embeds the member's version)
- `crates/par-mux/Cargo.toml` (the `version` key), its `par-term-emu-core = { …, version = "=X.Y.Z" }` pin, **and** the root's `par-mux = { …, version = "=X.Y.Z" }` pin — same lockstep gate (`mux::build_stamp()` embeds par-mux's version). Publish order: derive (if bumped) → `par-term-emu-core` → `par-mux` → root

**Derive crate exception**: `derive/Cargo.toml` versions independently — bump it only when the derive code changes, and keep the main crate's `par-term-emu-derive` dependency spec in `Cargo.toml` matching that version. The publish workflows publish the sub-crate before the main crate so the registry version exists when crates.io resolves the (path-stripped) dependency. `make derive-version-check` (part of `checkall` and `release-check`, and the CI version-check job) fails when the two drift.

**Surface freeze (ARC-001)**: the flat `Terminal`/`PtyTerminal` Python classes do not grow. A new API area ships as its own pyclass (like `ScreenshotConfig`/`StreamingConfig`), and `make api-surface-check` (in `checkall`) fails when either class's method count in `_native.pyi` exceeds its baseline in `scripts/check_api_surface.py`. When you remove methods, lower the baseline in the same commit. The Rust `Terminal` struct is frozen the same way: new state goes into a `pub(crate)` sub-struct in `terminal/state.rs`, and `make terminal-fields-check` (in `checkall`) fails when the struct's field count exceeds its baseline in `scripts/check_terminal_fields.py`.

**Python Binding Sync**: When adding/modifying Rust methods on `Terminal` or `PtySession`:
1. **Add Python binding** in `src/python_bindings/terminal/` (themed `*_api.rs` file or the `common.rs` macro layer) or `src/python_bindings/pty.rs`
2. **Add docstrings** with Args, Returns, and Example sections (Google style)
3. **Update API docs** in `docs/API_REFERENCE.md`
4. **Update README.md** if it's a user-facing feature
5. **Add Python tests** in `tests/` if the feature is testable from Python

Files that must stay in sync:
- Rust impl (`crates/par-term-emu-core/src/terminal/mod.rs` + its themed `*_api.rs`/`host_config.rs`/`damage.rs` impl files) ↔ Python binding (`src/python_bindings/terminal/`)
- Rust impl (`crates/par-term-emu-core/src/pty_session/`) ↔ Python binding (`src/python_bindings/pty.rs`)
- Python binding ↔ API Reference (`docs/API_REFERENCE.md`)
- C FFI surface (`src/ffi.rs` + `crates/par-term-emu-core/src/keyboard.rs`) ↔ `include/terminal_core.h` — GENERATED by cbindgen (`make ffi-header`); never hand-edit. `TERM_*` constants and layout asserts live in `include/terminal_core_layout.h`. Both directions gated in `checkall` (`ffi-header-check`, `ffi-surface-check`); every export must appear in `docs/FFI_GUIDE.md`

## Resources

- **docs/ARCHITECTURE.md** - Detailed internal architecture with diagrams
- **docs/SECURITY.md** - PTY security considerations
- **docs/MUX.md** - par-mux multiplexer daemon operational reference
- **docs/par-mux.md** - par-mux design decision record (the D-numbers cited from Cargo.toml feature comments and code)
- **docs/DOCUMENTATION_STYLE_GUIDE.md** - Documentation standards
- [PyO3 guide](https://pyo3.rs/) - Python bindings reference
- [xterm sequences](https://invisible-island.net/xterm/ctlseqs/ctlseqs.html) - VT spec
