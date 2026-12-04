# Building par-term-emu-core-rust

This guide explains how to build and install the par-term-emu-core-rust library.

> **Warning:** **Never use `cargo build` directly for this PyO3 module.** Bare `cargo build` fails at the link stage because the `extension-module` feature produces a Python extension that cannot be linked as a normal Rust binary. Always build with **`make dev`** (which drives `maturin`) for Python bindings, or `make streamer-run` for the streaming server binary. The only time you invoke `cargo` directly is for tests, which require the `--no-default-features --features pyo3/auto-initialize` workaround (see [Running Tests](#running-tests) below). See `CLAUDE.md` and `docs/ARCHITECTURE.md` for background.

## Table of Contents

- [Prerequisites](#prerequisites)
  - [Rust](#rust)
  - [Python](#python)
  - [uv Package Manager](#uv-package-manager)
- [Features](#features)
- [Building from Source](#building-from-source)
  - [Quick Start](#quick-start)
  - [Development Build](#development-build)
  - [Production Build](#production-build)
  - [Auto-rebuild on Changes](#auto-rebuild-on-changes)
  - [Building with Streaming Feature](#building-with-streaming-feature)
  - [Building the Multiplexer Daemon](#building-the-multiplexer-daemon)
- [Running Tests](#running-tests)
  - [The root `tests/` directory mixes two runners](#the-root-tests-directory-mixes-two-runners)
  - [Rust Tests](#rust-tests)
  - [Python Tests](#python-tests)
  - [Code Quality Checks](#code-quality-checks)
  - [Pre-commit Hooks](#pre-commit-hooks)
- [Running Examples](#running-examples)
- [Protocol Buffers](#protocol-buffers)
- [Cross-Compilation](#cross-compilation)
  - [Linux](#linux)
  - [macOS](#macos)
  - [Windows](#windows)
- [Publishing to PyPI](#publishing-to-pypi)
- [Troubleshooting](#troubleshooting)
- [Docker Build](#docker-build)
- [Related Documentation](#related-documentation)

## Prerequisites

### cbindgen (C header generation)

`include/terminal_core.h` is generated from `src/ffi.rs` by [cbindgen](https://github.com/mozilla/cbindgen). `make checkall` regenerates it to a temp file and fails on drift, so every contributor needs the tool:

```bash
cargo install cbindgen --locked
```

After changing any `#[repr(C)]` type or `extern "C"` function, regenerate and commit the header: `make ffi-header`. The `TERM_*` constants and `_Static_assert` layout pins are NOT generated — they live in `include/terminal_core_layout.h` and are pinned to the Rust values by the `layout_header_defines_match_rust` test.

### Rust

You need the Rust version set by `rust-version` in `Cargo.toml` (the source of truth). Install Rust from [rustup.rs](https://rustup.rs):

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

> **Note:** The streaming feature uses pre-generated Protocol Buffers code (`src/streaming/terminal.pb.rs`), which `build.rs` checksum-verifies on every build — normal builds do not need `protoc`. See [Protocol Buffers](#protocol-buffers) for the regeneration workflow.

### Python

You need Python 3.12 or later. The project officially supports Python 3.12, 3.13, and 3.14 (as specified in `pyproject.toml` with `requires-python = ">=3.12"`). Check your version:

```bash
python --version
```

### uv Package Manager

**This project uses `uv` for Python package management.** Install it from [astral.sh](https://astral.sh/):

```bash
# macOS/Linux
curl -LsSf https://astral.sh/uv/install.sh | sh

# Windows
powershell -c "irm https://astral.sh/uv/install.ps1 | iex"
```

**Do not use `pip` directly** - always use `uv` commands as shown throughout this guide.

## Features

The library supports several optional features that can be enabled during the build:

- **`python`** (default) - Python bindings via PyO3 (`pyo3/extension-module`); also enables `pty_session`, `screenshot`, and `macro-yaml`
- **`python-test`** - The `python` feature's dependency set with `pyo3/auto-initialize` instead of `pyo3/extension-module`, so the bindings (and their `#[cfg(test)]` unit tests) link a real interpreter under `cargo test`. Not used by maturin wheel builds
- **`screenshot`** - Terminal-to-image renderer (`screenshot::render_terminal` / `save_terminal`, embedded fonts via `swash`). Enabled by `python`; opt-in for `sim` (`features = ["sim", "screenshot"]`)
- **`pty_session`** - Real PTY backend (`PtySession`/`PtyTerminal`): pulls in `portable-pty` and the Unix signal deps. Auto-enabled by `python` (so the `PyPtyTerminal` binding compiles) and by `streaming-bin` (the server binary spawns real shells). Omit it for a PTY-free build.
- **`streaming`** - WebSocket streaming server library with all related dependencies (tokio, axum, Protocol Buffers, TLS, HTTP auth, etc.)
- **`streaming-bin`** - Standalone `par-term-streamer` binary: CLI/logging/web-frontend-download deps layered on `streaming` (clap, anyhow, tracing, reqwest, tar, sha2); also enables `pty_session` and `macro-yaml` for `--macro-file`
- **`mux`** - The par-mux multiplexer library, re-exported as `par_term_emu_core_rust::mux` from the `par-mux` workspace member (Rust only; not in the default build or the Python wheel). Enables `pty_session` and `serde`; does not pull `clap`
- **`mux-bin`** - The `par-mux` daemon binary: `mux` plus its `clap` CLI parser. The binary lives in the `par-mux` workspace member (`crates/par-mux`): build it with `cargo build -p par-mux --bin par-mux --features mux-bin`; this root feature forwards to the member
- **`attach`** - The `par-mux attach` client (`crate::mux::attach`); implies `mux-bin` and forwards to the member's `attach` feature
- **`macro-yaml`** - `Macro` YAML save/load (`serde_yaml_ng`). Enabled by `python`, `python-test`, and `streaming-bin`; slim `rust-only`/`sim`/`mux` builds must add it to use `Macro::save_yaml`/`load_yaml`/`to_yaml`/`from_yaml`
- **`serde`** - Serde derives on the replay-snapshot types, which are the par-mux persistence format. Enabled by `mux`
- **`jemalloc`** - jemalloc memory allocator for improved performance (non-Windows only; must be enabled explicitly — not auto-included by `streaming`)
- **`regenerate-proto`** - Regenerate Protocol Buffers code from `proto/terminal.proto` (requires `protoc` installed)
- **`rust-only`** - Build without Python bindings (for pure Rust usage)
- **`sim`** - Headless simulation profile: grid + terminal only (no screenshot, PTY, Python, or streaming — screenshot is opt-in since 0.54.0, ENH-024; render-capable embedders use `features = ["sim", "screenshot"]`). Excludes the real-PTY backend, Python bindings, and streaming server, so a pure-Rust embedder can vendor the crate as a server-side screen model without pulling in `portable-pty` or the PyO3/streaming dep trees. Build with `cargo build --no-default-features --features sim`. (`graphics`/`sixel` remain compiled because the `Terminal` depends on them intrinsically.)
- **`full`** - Enable all features (`python` + `streaming` + `streaming-bin`)

> **Note:** When building the Python package with maturin, the default features (including `python`) apply, and `pyproject.toml` adds `pyo3/extension-module` and `streaming`. For standalone Rust binaries (like `par-term-streamer`), you need to explicitly specify features.

## Building from Source

### Quick Start

For first-time setup:

```bash
# Create virtual environment and install all dependencies
make setup-venv

# Build in release mode and install
make dev
```

The `setup-venv` target creates a `.venv` directory and syncs all development dependencies from `pyproject.toml`, including:
- **maturin** (≥1.15.0) - Build tool for PyO3 projects
- **pytest** (≥9.1.1), **pytest-asyncio**, and **pytest-cov** - Test runner, async support, and coverage
- **pytest-timeout** (≥2.4.0) - Per-test timeout (5-second default)
- **ruff** (≥0.17.0) - Fast Python linter and formatter
- **pyright** (≥1.1.414) - Static type checker
- **pre-commit** (≥4.6.2) - Git hook framework
- **rich** (≥15.0.0) - Rich text formatting for examples
- **websockets** (≥17.2) - WebSocket client for streaming examples
- **pillow** (≥13.0.0) - Image processing for screenshot tests and sixel examples (optional; installed via the `image` extra, included by `setup-venv`'s `--all-extras`)

### Development Build

For development, use `uv run maturin develop` to build and install the package in editable mode:

```bash
# Debug build (faster compilation, slower runtime)
uv run maturin develop

# Release build (slower compilation, faster runtime) - RECOMMENDED
uv run maturin develop --release

# Or use the make target (RECOMMENDED)
make dev
```

> **Note:** The `make dev` target also runs `uv sync` to ensure all dependencies are up-to-date before building.

This installs the package in your virtual environment, allowing you to import it:

```python
from par_term_emu_core_rust import Terminal
```

### Production Build

To create a wheel for distribution:

```bash
uv run maturin build --release

# Or build the wheel and install it in one step
make python-install
```

The wheel will be created in `target/wheels/`. (`make build-release` is a development-mode install into the venv — `maturin develop --release` — not a wheel build.)

Install it with:

```bash
uv pip install target/wheels/par_term_emu_core_rust-*.whl
# or if using pip directly (not recommended)
pip install target/wheels/par_term_emu_core_rust-*.whl
```

> **Note:** Always prefer `uv pip install` over direct `pip` usage for consistency with the project's package management approach.

### Auto-rebuild on Changes

For faster development, use `cargo-watch` to automatically rebuild when files change:

```bash
# Install cargo-watch (one-time setup)
cargo install cargo-watch

# Watch for changes and rebuild
make watch
```

> **Note:** The `watch` target automatically rebuilds and reinstalls the package whenever Rust source files change.

### Building with Streaming Feature

`streaming` is listed in `pyproject.toml` `[tool.maturin] features`, so every maturin build (`make dev`, `make build`, CI, and the PyPI wheels) includes it. No extra flag is needed:

```bash
# Release build (recommended); includes streaming
make dev

# Debug build; includes streaming
make build
```

`make dev-streaming` and `make build-streaming` remain as aliases of `make dev` and `make build`.

The streaming feature provides:
- WebSocket server functionality
- Protocol Buffers message encoding/decoding
- TLS/SSL support for secure connections
- Web frontend integration
- HTTP Basic Authentication support (via `--http-user`, `--http-password`, `--http-password-hash`, `--http-password-file`)
- Environment variable support for all CLI options (prefix: `PAR_TERM_`)

> **Note:** jemalloc is a separate optional feature for improved server performance on non-Windows platforms. Enable it explicitly with `--features streaming,jemalloc` (e.g. `uv run maturin develop --release --features streaming,jemalloc`). It is not enabled automatically by `streaming` and is unavailable on the Windows MSVC target.

See [STREAMING.md](STREAMING.md) for complete streaming server documentation.

### Building the Multiplexer Daemon

The `par-mux` daemon (tmux-control-mode terminal multiplexer) is a separate binary in the `par-mux` workspace member (`crates/par-mux`), built with its `mux-bin` feature (`mux` plus the `clap` CLI parser):

```bash
# Build the daemon binary
cargo build -p par-mux --bin par-mux --features mux-bin

# Run it (daemonizes, then attaches this terminal; add --no-attach for a
# detached start without attaching)
cargo run -p par-mux --bin par-mux --features mux-bin
```

The daemon is independent of the Python bindings — it is not part of the default `make dev` build or the PyPI wheel.

Its test suites must run serialized (the integration tests spawn daemons on colliding socket paths). The tests that exec the daemon fail to compile without `mux-bin`:

```bash
cargo test -p par-mux --features attach -- --test-threads=1
```

See [MUX.md](MUX.md) for the complete daemon reference (CLI, socket/state paths, protocol, persistence).

## Running Tests

The project includes comprehensive test coverage:
- **Rust unit tests** covering all modules and features
- **Python integration tests** covering VT sequences, grid operations, PTY sessions, screenshots, and Python bindings
- Tests are organized into separate test files for different feature areas

### The root `tests/` directory mixes two runners

The root `tests/` directory holds **Python and Rust integration suites side by side** — `test_capability.py` and `conftest.py` sit beside `test_coprocess.rs`, `test_flag_emoji.rs`, `ffi_dirty_ranges_alloc.rs`, and `mux_feature_isolation.rs`. This is deliberate, not an accident of layout: both suites exercise the same built extension against the same public surface. Each runner filters by extension, so nothing collides:

- **pytest** collects only `test_*.py` (plus `conftest.py` for fixtures); the `.rs` files are invisible to it.
- **cargo** compiles only `*.rs` files as integration-test crates (each gets its own harness; `[[test]]` entries in `Cargo.toml` gate some behind features, e.g. `ffi_dirty_ranges_alloc` requires `ffi`); the `.py` files are invisible to it.
- Rust *unit* tests live inline (`#[cfg(test)] mod tests`) next to the code under `src/` and `crates/*/src/`, and the par-mux integration suites live in `crates/par-mux/tests/` — the root `tests/*.rs` files are the root crate's cross-cutting integration tests.

When adding a test: feature-area integration tests against the Python-facing surface go in `tests/test_*.py`; Rust-only integration tests that exercise the root crate's lib surface (FFI, feature isolation, cross-module arcs) go in `tests/*.rs` with a `[[test]]` entry only if they need a non-default feature.

### Rust Tests

Run the Rust unit tests with the correct PyO3 feature flags:

```bash
# Correct command (required for PyO3 compatibility)
cargo test --lib --no-default-features --features pyo3/auto-initialize

# Terminal-core tests live in the par-term-emu-core workspace member
# (no PyO3 flags needed); add --features for the gated modules
cargo test -p par-term-emu-core --features pty_session,screenshot,serde

# Or use the make target (also runs the par-term-emu-core and par-mux
# member suites; the par-mux integration tests run serialized)
make test-rust
```

> **Warning:** The simple `cargo test` command will fail due to PyO3's `extension-module` feature. Tests require the `auto-initialize` feature instead. The Makefile target handles this automatically.

**Why different features?**
- **Production builds** use `pyo3/extension-module` (configured in `pyproject.toml` - tells linker NOT to link against libpython)
- **Rust tests** use `pyo3/auto-initialize` (configured in `dev-dependencies` - initializes Python interpreter for testing)

### Python Tests

First, install the package in development mode, then run pytest:

```bash
make dev
make test-python

# Or manually
uv run maturin develop --release
uv run pytest tests/ -v

# PTY test family with a longer per-test timeout
make test-pty
```

**Test configuration:**
- Default timeout: 5 seconds per test (configured in `pyproject.toml` with `timeout = 5`)
- Pytest warning filters suppress expected PyPtyTerminal unsendable warnings
- Some PTY tests may need special handling in CI environments due to signal handling

### Code Quality Checks

Run all code quality checks (format, lint, type check, tests):

```bash
# All quality checks (non-mutating; run 'make lint lint-python' to auto-fix)
make checkall

# CI-parity gate: checkall + Windows MSVC cross-target checks + the CI mux-test job's suites (heavy; run before pushing)
make checkall-ci

# Individual checks
make fmt              # Format Rust code (cargo fmt)
make fmt-python       # Format Python code (ruff format)
make lint             # Lint Rust code (clippy auto-fix across the three crates + fmt)
make lint-python      # Lint and type-check Python code (ruff format + ruff check --fix + pyright)
make lint-check       # Non-mutating lint gate checkall runs (fmt --check, clippy, ruff --check, pyright)
```

> **Note:** The `make checkall` target runs, fail-fast ascending cost: the extension-asset, FFI header and surface, doc-hidden, api-surface, derive/core version-sync, mux-docs, mux-schema, completions, and env-docs checks, the non-mutating lint gate (`lint-check`), the otel feature-build checks, pinned-tests, stub-docstring, and mux-package checks, the rustdoc check (par-mux, par-term-emu-core, and the root crate under `-D warnings`), the doc-links check, the Rust tests (`test-rust`, `test-rust-streaming`), the Python stub check, the Python tests (`test-python` - rebuilds the package with `make dev` first), the web frontend tests (`test-web`), and the caps-table check. It is non-mutating: `make lint lint-python` auto-fixes findings.

### Pre-commit Hooks

Install pre-commit hooks to automatically run checks before each commit:

```bash
# Install hooks
make pre-commit-install

# Run hooks manually on all files
make pre-commit-run

# Update hook versions
make pre-commit-update

# Uninstall hooks
make pre-commit-uninstall
```

**Pre-commit hooks include:**
- **Secrets**: `gitleaks`
- **File checks**: Trailing whitespace, end-of-file fixer, YAML/TOML validation, large files (max 1MB), merge conflicts, mixed line endings
- **Rust**: `cargo fmt`, `cargo clippy` (the project's clippy feature sets, including the `par-term-emu-core` and `par-mux` members), `cargo test --lib --no-default-features --features pyo3/auto-initialize,ffi`, and the `par-term-emu-core` member's unit tests (`cargo test -p par-term-emu-core --lib --features ffi`)
- **Python**: `ruff format`, `ruff check --fix`, `pyright`

Python tests are NOT run in pre-commit: the `maturin develop` rebuild made every Rust-touching commit slow and flaked the streaming suite's latency-sensitive timeouts. `make checkall` is the authoritative test gate — run it before pushing.

> **Note:** Pre-commit hooks will run automatically on `git commit`. To skip hooks temporarily, use `git commit --no-verify`.

## Running Examples

After installing the package, run the example scripts:

```bash
# Run all examples (basic + PTY examples)
make examples-all

# Run only basic terminal examples
make examples-basic

# Run only PTY/shell examples
make examples-pty

# Or run individual examples with uv
uv run python examples/basic_usage_improved.py
uv run python examples/colors_demo.py
uv run python examples/cursor_movement.py
uv run python examples/scrollback_demo.py
uv run python examples/text_attributes.py
uv run python examples/screenshot_demo.py
uv run python examples/pty_basic.py
uv run python examples/pty_shell.py
# ... and many more in the examples/ directory
```

> **Note:** The project includes 39 example scripts demonstrating various features including:
> - **Basic Terminal**: Basic usage (`basic_usage_improved.py`), colors, cursor movement, scrollback, text attributes, rectangle operations, alt screen, Unicode/emoji, gradient tests
> - **PTY/Shell**: Basic PTY (`pty_basic.py`), shell sessions (`pty_shell.py`), resize, custom environments, multiple PTYs, event loops, mouse events
> - **Graphics**: Sixel image display (`display_image_sixel.py`, `test_sixel_display.py`, `test_sixel_simple.py`)
> - **Advanced Features**: Mouse tracking, hyperlinks, notifications, shell integration, bracketed paste, synchronized updates, feature showcase
> - **Testing/Debug**: Underline styles, keyboard protocols (`test_kitty_keyboard.py`), clipboard (OSC 52 - `test_osc52_clipboard.py`), TUI integration (`test_tui_clipboard.py`), BCE scroll tests, character tests, scroll timing tests, rich rendering tests (`rich_mimic_test.py`)
> - **Streaming**: WebSocket streaming demo with debugging (`streaming_demo.py`, `streaming_debug.py` - requires streaming feature)
>
> See the `examples/` directory for the complete list of all 39 example scripts.

## Protocol Buffers

The streaming feature uses Protocol Buffers for efficient binary message encoding. Protocol buffer code generation is handled automatically:

### Rust (checked in, checksum-verified)

The Rust protobuf code is **not** generated at build time: `src/streaming/terminal.pb.rs` is checked in and is the build-time source of truth (included by `src/streaming/proto.rs` via a `#[path]` attribute). On every build, `build.rs` compares an FNV-1a checksum of `proto/terminal.proto` against the `// proto-fnv1a:` stamp on the generated file's first line and emits a build warning on mismatch — so a stale generated file cannot ship silently:

```text
warning: ARC-020: proto/terminal.proto changed without regenerating
src/streaming/terminal.pb.rs (checksum mismatch). Run `make proto-rust` ...
```

To regenerate after editing the proto (requires `protoc` installed):

```bash
make proto-rust
```

**TypeScript:** For the web frontend, generate TypeScript protobuf code:

```bash
# Generate TypeScript protobuf definitions
make proto-typescript

# Or manually
cd web-terminal-frontend && bun run proto:generate
```

### Manual Generation

```bash
# Generate both Rust and TypeScript code
make proto-generate

# Generate only Rust protobuf code
make proto-rust

# Generate only TypeScript protobuf code
make proto-typescript

# Clean generated files
make proto-clean
```

**Protocol Definition:**
- Source: `proto/terminal.proto`
- Rust output: `src/streaming/terminal.pb.rs` (checked in; `build.rs` verifies its checksum, `make proto-rust` regenerates)
- TypeScript output: `web-terminal-frontend/lib/proto/`

> **Note:** The Protocol Buffers implementation replaces JSON encoding for ~80% smaller message sizes. See [STREAMING.md](STREAMING.md) for protocol details.

## Cross-Compilation

Maturin supports cross-compilation for different platforms:

### Linux

```bash
# For x86_64
uv run maturin build --release --target x86_64-unknown-linux-gnu

# For aarch64 (ARM64)
uv run maturin build --release --target aarch64-unknown-linux-gnu
```

### macOS

```bash
# For x86_64 (Intel)
uv run maturin build --release --target x86_64-apple-darwin

# For aarch64 (Apple Silicon)
uv run maturin build --release --target aarch64-apple-darwin

# Universal binary (both architectures)
uv run maturin build --release --universal2
```

### Windows

```bash
# For x86_64
uv run maturin build --release --target x86_64-pc-windows-msvc
```

> **Note:** Cross-compilation may require additional toolchains. See [CROSS_PLATFORM.md](CROSS_PLATFORM.md) for detailed setup instructions.

## Publishing to PyPI

To publish the package to PyPI:

```bash
# Build wheels for the current platform
uv run maturin build --release

# Upload to PyPI (requires PyPI credentials)
uv run maturin publish

# Or build for multiple platforms and upload
uv run maturin build --release --target x86_64-unknown-linux-gnu
uv run maturin build --release --target aarch64-apple-darwin
uv run maturin publish
```

> **Note:** Release publishing normally runs through the GitHub workflows (`.github/workflows/deployment.yml` publishes to PyPI and crates.io); the commands above are the manual fallback. Registry credentials must be configured first.

## Troubleshooting

### Error: "cannot find -lpython3.x"

Make sure Python development headers are installed:

**Ubuntu/Debian:**
```bash
sudo apt-get install python3-dev
```

**Fedora/RHEL:**
```bash
sudo dnf install python3-devel
```

**macOS:**
```bash
# Install Python via Homebrew (3.12, 3.13, or 3.14 supported)
brew install python@3.14
```

### Error: "uv: command not found"

Install uv from [astral.sh](https://astral.sh/):

```bash
curl -LsSf https://astral.sh/uv/install.sh | sh
```

### Error: "no preset version for pyo3"

Make sure you're using a compatible Python version (3.12+):

```bash
python --version
```

### Slow Build Times

Use debug builds during development (faster compilation):

```bash
make build  # Debug build
```

Use release builds for testing performance or creating distributions:

```bash
make dev  # Release build (recommended for most development)
```

## Docker Build

> **Note:** This project does not currently include a Dockerfile. If you need to build in a containerized environment, you can create a Dockerfile based on this example:

```dockerfile
FROM rust:latest

# Install system dependencies
RUN apt-get update && apt-get install -y \
    python3 \
    python3-dev \
    && rm -rf /var/lib/apt/lists/*

# Install uv
RUN curl -LsSf https://astral.sh/uv/install.sh | sh
ENV PATH="/root/.local/bin:$PATH"

WORKDIR /build
COPY . .

# Sync dependencies and build
RUN uv sync
RUN uv run maturin build --release
```

Build and extract the wheel:

```bash
docker build -t par-term-emu-builder .
docker create --name builder par-term-emu-builder
docker cp builder:/build/target/wheels/ ./wheels/
docker rm builder
```

> **Note:** Screenshot functionality uses pure Rust libraries (Swash for font rendering), so no external font library dependencies (FreeType, HarfBuzz) are required.

## Related Documentation

- [README.md](../README.md) - Project overview and API reference
- [QUICKSTART.md](../QUICKSTART.md) - Quick start guide for new users
- [CLAUDE.md](../CLAUDE.md) - Project development guide for contributors
- [ARCHITECTURE.md](ARCHITECTURE.md) - Internal architecture and design
- [CROSS_PLATFORM.md](CROSS_PLATFORM.md) - Cross-platform build instructions
- [CONFIG_REFERENCE.md](CONFIG_REFERENCE.md) - Configuration file reference
- [SECURITY.md](SECURITY.md) - Security considerations for PTY operations
- [ADVANCED_FEATURES.md](ADVANCED_FEATURES.md) - Advanced features documentation
- [VT_SEQUENCES.md](VT_SEQUENCES.md) - VT sequence reference and implementation status
- [STREAMING.md](STREAMING.md) - Streaming server documentation, WebSocket API, and Protocol Buffers details
- [RUST_USAGE.md](RUST_USAGE.md) - Using the library directly from Rust
- [Sister Project: par-term-emu-tui-rust](https://github.com/paulrobello/par-term-emu-tui-rust) - Full-featured TUI application ([PyPI](https://pypi.org/project/par-term-emu-tui-rust/))
