.PHONY: help build build-release build-streaming dev-streaming app test test-rust test-rust-streaming test-python test-pty coverage coverage-html coverage-python clean install install-force python-install python-uninstall par-mux-install par-mux-uninstall streamer-uninstall uninstall dev fmt lint check \
        examples examples-basic examples-pty examples-streaming examples-all setup-venv watch test-integrations \
        typecheck clippy fmt-python lint-python lint-check checkall checkall-ci test-mux-ci test-python-streaming-ci cross-target-check check-features check-feature-combos bench pre-commit-install pre-commit-uninstall \
        caps-table caps-table-check gen-extensions extensions-check web-term-freshness-check ffi-header ffi-header-check ffi-surface-check core-version-check package-exclude-check doc-hidden-check reexports-check api-surface-check test-timing-check python-features-check mux-streaming-tests-check terminal-fields-check handler-surface-check terminal-event-check mux-docs-check mux-schema mux-schema-check completions completions-check _completions-into env-docs-check pinned-tests-check stub-docs-check doc-links-check doc-paths-check release-check derive-version-check workflow-toolchain-check release-gate-wiring-check pypi-quota-check fleet-update-check set-version version-train-check audit-deps \
        mux-manual-seed mux-package-check rustdoc-check \
        pre-commit-run pre-commit-update deploy \
        proto-generate proto-rust proto-typescript proto-clean \
        web-install web-dev web-build web-build-static web-start web-clean web-open test-web \
        streamer-build streamer-build-release streamer-run streamer-run-auth streamer-run-http streamer-run-macro streamer-install streamer-install-mux \
        stubs stub-check stub-drift \
        grind-start grind-start-anthropic grind-start-zai grind-start-grok grind-start-codex grind-start-omp grind-stop grind-clean-logs

help:
	@echo "==================================================================="
	@echo "  par-term-emu-core-rust Makefile"
	@echo "==================================================================="
	@echo ""
	@echo "  Rust terminal emulator library with Python bindings"
	@echo ""
	@echo "==================================================================="
	@echo ""
	@echo "Setup & Installation:"
	@echo "  setup-venv      - Create virtual environment and install tools"
	@echo "  dev             - Install library in development mode (release, streaming included)"
	@echo "  install         - Install everything: python extension + par-mux (daemon + attach TUI) + streamer"
	@echo "  uninstall       - Uninstall everything installed by 'install'"
	@echo "  python-install  - Build the wheel and install the python extension into the venv"
	@echo "  python-uninstall- Uninstall the python extension from the venv"
	@echo "  par-mux-install - cargo install the par-mux binary (daemon + attach TUI, features mux-bin,attach)"
	@echo "  par-mux-uninstall - cargo uninstall par-mux"
	@echo "  install-force   - Force uninstall and reinstall the package (python, dev mode)"
	@echo ""
	@echo "Building:"
	@echo "  build            - Build the library in development mode (debug, streaming included)"
	@echo "  build-release    - Build the library in development mode (release, streaming included)"
	@echo "  build-streaming  - Alias of build (streaming is in pyproject features)"
	@echo "  dev-streaming    - Alias of dev (streaming is in pyproject features)"
	@echo "  xcframework      - Build TerminalCore.xcframework (iOS device + simulator) from the C FFI (needs Xcode)"
	@echo "  app              - macOS only: build+sign the Par-mux.app TCC wrapper into build/ (never installs; see docs/MUX.md)"
	@echo "  app-restart      - macOS only: restart the daemon under the app bundle's launchd label (keeps TCC grants)"
	@echo "  watch            - Auto-rebuild on file changes (requires cargo-watch)"
	@echo ""
	@echo "Testing:"
	@echo "  test            - Run all tests (Rust + Rust streaming + Python)"
	@echo "  test-rust       - Run Rust tests only"
	@echo "  test-rust-streaming - Run Rust streaming tests only"
	@echo "  test-python     - Run Python tests only"
	@echo "  test-pty        - Run the PTY test family with a longer per-test timeout"
	@echo "  test-web        - Run web frontend tests (vitest)"
	@echo "  test-integrations - Agent-state extension wire tests (vitest; part of checkall)"
	@echo "  coverage        - Rust coverage via cargo-llvm-cov (lib + integration tests, streaming feature)"
	@echo "  coverage-html   - Generate and open an HTML Rust coverage report"
	@echo "  coverage-python - Python coverage via pytest-cov"
	@echo ""
	@echo "Code Quality:"
	@echo "  fmt             - Format Rust code"
	@echo "  fmt-python      - Format Python code with ruff"
	@echo "  lint            - Run Rust linters (clippy + fmt, auto-fix)"
	@echo "  lint-python     - Run Python linters (format + ruff + pyright, auto-fix)"
	@echo "  lint-check      - Non-mutating lint gate: fmt --check, clippy, ruff --check, pyright (used by checkall)"
	@echo "  check           - Check Rust code without building"
	@echo "  typecheck       - Run type checks (Rust cargo check + Python pyright)"
	@echo "  clippy          - Run Rust clippy (check only, no auto-fix)"
	@echo "  stubs           - Regenerate python/par_term_emu_core_rust/_native.pyi (after make dev)"
	@echo "  stub-check      - Verify the module imports, the stub parses under pyright, and API_REFERENCE.md matches the stub"
	@echo "  stub-drift      - Rebuild (dev-streaming), regenerate the stub, and fail if it differs from the committed file"
	@echo "  ffi-header      - Regenerate include/terminal_core.h with cbindgen (needs: cargo install cbindgen --locked)"
	@echo "  ffi-header-check - Fail when the committed terminal_core.h is not what cbindgen generates"
	@echo "  ffi-surface-check - Fail when the FFI docs drift: exported fns, header typedefs, TERM_* constants, the ABI table, or a stale 'hand-written header' claim"
	@echo "  mux-docs-check  - Fail when MUX.md / the API_REFERENCE notification_type list drifts from the mux code, or a doc claims a par-mux --flag clap lacks"
	@echo "  mux-schema      - Regenerate crates/par-mux/schema/par-mux-commands.json from the COMMANDS table + MUX.md Command Reference"
	@echo "  mux-schema-check - Fail when the committed par-mux command schema drifts from the COMMANDS table or the MUX.md Command Reference"
	@echo "  completions     - Regenerate the par-mux shell completions (bash/zsh/fish/powershell/elvish) under crates/par-mux/completions/"
	@echo "  completions-check - Fail when the committed par-mux shell completions drift from the clap CLI surface"
	@echo "  env-docs-check  - Fail when an env var production code reads is missing from CONFIG_REFERENCE (or vice versa)"
	@echo "  pinned-tests-check - Fail when a 'pinned by <test>' doc citation names no test in the tree"
	@echo "  rustdoc-check    - Fail when rustdoc has broken or private intra-doc links in par-mux, par-term-emu-core, or the root crate (RUSTDOCFLAGS=-D warnings)"
	@echo "  mux-manual-seed - Build the attach daemon and seed the docs/MANUAL-PASS.md demo (daemon + session + split on /tmp/manual-mux)"
	@echo "  derive-version-check - Fail when Cargo.toml's par-term-emu-derive dependency spec differs from derive/Cargo.toml's version (ARC-008)"
	@echo "  core-version-check - Fail when crates/par-term-emu-core's version or the root's exact pin on it drifts from the root version (ARC-007)"
	@echo "  package-exclude-check - Fail when the root [package] exclude list drifts from the ARC-011 baseline or cargo package --list ships a forbidden path (ARC-011)"
	@echo "  workflow-toolchain-check - Fail when a workflow rust-toolchain/toolchain pin is older than Cargo.toml's rust-version floor (card 01a1f77c)"
	@echo "  release-gate-wiring-check - Fail when deployment.yml's github-release job does not need the release-gate test job (card 01a2777b3c)"
	@echo "  fleet-update-check - Self-test the fleet par-mux update script (arch map, version check, restart announcement, Linux swap leaves named daemons running)"
	@echo "  pypi-quota-check - Self-test the PyPI project-storage preflight deployment.yml runs before the release gate and before the first upload (card 01a25301be)"
	@echo "  set-version VERSION=X.Y.Z - Rewrite the whole version train (5 versions, 3 exact pins, Cargo.lock) in one step; derive excluded (ARC-009)"
	@echo "  version-train-check - Self-test the set-version writer against a temp copy of the train (ARC-009)"
	@echo "  doc-hidden-check - Fail when par-term-emu-core's #[doc(hidden)] pub set differs from the DESIGN.md baseline or grows past its ceilings (ARC-005, ARC-002)"
	@echo "  api-surface-check - Fail when Terminal/PtyTerminal method counts in _native.pyi leave the frozen baseline (ARC-001)"
	@echo "  test-timing-check - Fail when tests gain short positive deadlines or upper limits on elapsed time"
	@echo "  python-features-check - Fail when the python and python-test feature lists differ beyond the pyo3 activation entry (audit 2026-11-06 ARC-001)"
	@echo "  mux-streaming-tests-check - Fail when MUX_STREAMING_TESTS and ci.yml's mux-backed streaming step name different modules"
	@echo "  terminal-fields-check - Fail when the core Terminal struct's field count leaves its frozen baseline (ARC-001)"
	@echo "  handler-surface-check - Ratchet the sequence handlers' &mut self/&mut Terminal surface (ARC-007)"
	@echo "  terminal-event-check - Fail when TerminalEvent's variant count leaves its ARC-012 baseline"
	@echo "  stub-docs-check - Fail when a _native.pyi def lacks a docstring outside the accessor/__init__ allow-list (DOC-004)"
	@echo "  doc-links-check - Fail on broken intra-repo links or heading anchors in docs/ and the top-level guides (lychee; needs: brew install lychee)"
	@echo "  doc-paths-check - Fail on backticked repo-path citations in the doc set that do not resolve (DOC-004)"
	@echo "  release-check   - Fail when the top CHANGELOG section misses a feat/fix commit since the previous release tag; also lints that section's structure (duplicate subsections, detached bullets, <this>, stale paths, [Unreleased] link base); then runs the script's --self-test (release-time only, not part of checkall)"
	@echo "  audit-deps      - cargo deny + bun audit + pip-audit across Rust, web frontend and Python (needs network; not part of checkall)"
	@echo "  caps-table      - Regenerate the resource-caps table in docs/SECURITY.md from /// cap: annotations"
	@echo "  caps-table-check - Fail when the docs/SECURITY.md caps table differs from the code"
	@echo "  gen-extensions  - Regenerate the pi/omp agent-state extension assets from scripts/gen_extensions.py (ARC-002)"
	@echo "  extensions-check - Fail when a committed extension asset differs from the template, or the renderer self-test fails"
	@echo "  web-term-freshness-check - Fail when web_term/ is older than the web-terminal-frontend sources (QA-004)"
	@echo "  checkall        - All quality checks (non-mutating; run 'make lint lint-python' to auto-fix)"
	@echo "  checkall-ci     - CI-parity gate: checkall + Windows MSVC cross-checks + CI mux-test suites + the python-test,streaming combo (heavy; run before pushing)"
	@echo "  cross-target-check - cargo check par-mux (mux-bin,attach) + par-term-emu-core + root crate (python-test,mux,ffi) for aarch64/x86_64-pc-windows-msvc, -D warnings (part of checkall-ci)"
	@echo "  bench           - Run VTE throughput benchmarks (criterion, not part of checkall)"
	@echo "  check-features  - Feature matrix + dependency-tree assertions (not part of checkall; needs cargo-hack)"
	@echo "  check-feature-combos - cargo check the pinned consumer profiles and risky feature pairings (ARC-005; part of checkall-ci)"
	@echo "  reexports-check - Fail when a par-term-emu-core module has no root re-export at its historical path (ARC-006)"
	@echo ""
	@echo "Fuzzing (nightly + cargo-fuzz; not part of checkall):"
	@echo "  fuzz-all              - Run all eleven fuzz targets for FUZZ_SECONDS each (default 60)"
	@echo "  fuzz-terminal_process - Fuzz the whole VTE pipeline"
	@echo "  fuzz-sixel            - Fuzz the Sixel state machine"
	@echo "  fuzz-kitty            - Fuzz the Kitty graphics APC parser"
	@echo "  fuzz-apc_filter       - Fuzz the APC pre-filter"
	@echo "  fuzz-tmux_control     - Fuzz the tmux control-mode parser"
	@echo "  fuzz-mux_parse_command - Fuzz the par-mux control-line parser"
	@echo "  fuzz-mux_hook_report  - Fuzz the par-mux hook-report JSON grammar"
	@echo "  fuzz-attach_input     - Fuzz the par-mux attach stdin tokenizer (paste + split invariants)"
	@echo "  fuzz-ipc_rows         - Fuzz the par-mux reply-row parsers (roster/snapshot rows)"
	@echo "  fuzz-iterm_transfer   - Fuzz the OSC 1337 file-transfer state machine (ENH-064)"
	@echo "  fuzz-cell_border      - Fuzz the cell border protocol parser and interned store"
	@echo ""
	@echo "Pre-commit Hooks:"
	@echo "  pre-commit-install   - Install pre-commit hooks"
	@echo "  pre-commit-uninstall - Uninstall pre-commit hooks"
	@echo "  pre-commit-run       - Run pre-commit on all files"
	@echo "  pre-commit-update    - Update pre-commit hook versions"
	@echo ""
	@echo "Examples:"
	@echo "  examples           - Run basic terminal examples"
	@echo "  examples-basic     - Run the basic terminal examples"
	@echo "  examples-pty       - Run PTY/shell examples"
	@echo "  examples-streaming - Run streaming demo (requires streaming feature)"
	@echo "  examples-all       - Run all examples (basic + PTY)"
	@echo ""
	@echo "Streaming Server (Standalone Rust Binary):"
	@echo "  streamer-build        - Build streaming server binary (debug)"
	@echo "  streamer-build-release - Build streaming server binary (release)"
	@echo "  streamer-run          - Build and run streaming server (WebSocket only)"
	@echo "  streamer-run-auth     - Build and run with authentication (API key: test-key)"
	@echo "  streamer-run-http     - Build and run with HTTP server (serves web_term)"
	@echo "  streamer-run-macro    - Build and run with macro playback demo"
	@echo "  streamer-install      - Install streaming server to ~/.cargo/bin"
	@echo "  streamer-install-mux  - Install mux-enabled streaming server (mirrors par-mux panes)"
	@echo ""
	@echo "Protocol Buffers (requires protoc installed):"
	@echo "  proto-generate    - Generate protobuf code for Rust and TypeScript"
	@echo "  proto-rust        - Generate Rust protobuf code and copy to source tree"
	@echo "  proto-typescript  - Generate TypeScript protobuf code only"
	@echo "  proto-clean       - Clean generated protobuf files"
	@echo ""
	@echo "Web Frontend (Next.js):"
	@echo "  web-install     - Install web frontend dependencies"
	@echo "  web-dev         - Start dev server and open in browser"
	@echo "  web-open        - Open http://localhost:3000 in a browser"
	@echo "  web-build       - Build web frontend for production (Next.js server)"
	@echo "  web-build-static - Build and copy static frontend to web_term/"
	@echo "  web-start       - Start production server"
	@echo "  web-clean       - Clean web frontend build artifacts"
	@echo ""
	@echo "Deployment:"
	@echo "  deploy          - Trigger GitHub 'Build and Deploy' workflow"
	@echo ""
	@echo "Grind Loop (unattended /work-loop via ~/Repos/par-grind):"
	@echo "  make grind-start        - Start the grind loop (foreground; z.ai backend, effort high)"
	@echo "  make grind-stop         - Stop a running loop after the current iteration"
	@echo "  make grind-clean-logs   - Delete all but the newest 2 grind run dirs"
	@echo "                            (backends: grind-start-anthropic/zai/grok/codex/omp)"
	@echo ""
	@echo "Cleanup:"
	@echo "  clean           - Clean all build artifacts"
	@echo ""
	@echo "==================================================================="

# ============================================================================
# Setup & Installation
# ============================================================================

setup-venv:
	@echo "Creating virtual environment and syncing dependencies..."
	uv venv .venv
	uv sync --all-extras
	@echo ""
	@echo "Virtual environment created and dependencies synced!"
	@echo "Activate it with:"
	@echo "  source .venv/bin/activate"
	@echo ""
	@echo "Then run 'make dev' to build the library"

dev:
	@echo "Syncing dependencies and building library in development mode..."
	@if [ ! -d ".venv" ]; then \
		echo "Warning: .venv not found. Run 'make setup-venv' first."; \
		exit 1; \
	fi
	uv sync
	uv run maturin develop --release

python-install:
	rm -rf target/wheels
	uv run maturin build --release
	uv pip install target/wheels/*.whl --force-reinstall
	@# --no-sync: a syncing uv run reinstalls the editable project over the
	@# wheel just installed, so the lookup would sign the source tree's _native.
	@native=$$(uv run --no-sync python -c 'import par_term_emu_core_rust._native as n; print(n.__file__)') && \
		bash scripts/sign-installed-artifact.sh com.paulrobello.par-term-emu-core-rust.native "$$native"

# Everything this repo installs: the python extension, the par-mux binary
# (the daemon and the attach TUI are one binary; attach adds the ratatui
# client), and the streaming server.
install: python-install par-mux-install streamer-install-mux
	@echo ""
	@echo "Installed: python extension, par-mux (daemon + attach TUI), par-term-streamer (mux-enabled)."

uninstall: python-uninstall par-mux-uninstall streamer-uninstall

python-uninstall:
	uv pip uninstall par-term-emu-core-rust

par-mux-install:
	cargo install --path crates/par-mux --bin par-mux --features mux-bin,attach --force
	@bash scripts/sign-installed-artifact.sh com.paulrobello.par-mux "$(HOME)/.cargo/bin/par-mux"

fleet-par-mux-update: ## Update par-mux on minimac + lenny1/2/6 from a release: announce the restarts to the director five minutes ahead, then restart the daemons (TAG=v0.89.0; FLEET_HOSTS overrides the host list)
	bash scripts/fleet_update_par_mux.sh $(TAG)

par-mux-uninstall:
	cargo uninstall par-mux

streamer-uninstall:
	cargo uninstall par-term-streamer

install-force:
	@echo "Force uninstalling and reinstalling library..."
	@if [ ! -d ".venv" ]; then \
		echo "Warning: .venv not found. Run 'make setup-venv' first."; \
		exit 1; \
	fi
	uv pip uninstall par-term-emu-core-rust
	uv run maturin develop --release
	@echo ""
	@echo "======================================================================"
	@echo "  Force reinstall complete!"
	@echo "======================================================================"

# ============================================================================
# Building
# ============================================================================

build:
	@echo "Building library in development mode..."
	@if [ ! -d ".venv" ]; then \
		echo "Warning: .venv not found. Run 'make setup-venv' first."; \
		exit 1; \
	fi
	uv run maturin develop

build-release:
	@echo "Building library in release mode..."
	@if [ ! -d ".venv" ]; then \
		echo "Warning: .venv not found. Run 'make setup-venv' first."; \
		exit 1; \
	fi
	uv run maturin develop --release

# ARC-105: `streaming` is in pyproject's [tool.maturin] features, so every
# maturin build already includes it; kept as an alias for muscle memory.
build-streaming: build

# TerminalCore.xcframework (iOS device + simulator) from the C FFI surface —
# what ParDeck embeds. Requires Xcode; not part of checkall.
xcframework:
	bash scripts/build-xcframework.sh

# macOS only: the Par-mux.app TCC wrapper (crates/par-mux/app/) — a launcher
# that fires the Screen Recording / Accessibility / Microphone / Local Network
# prompts and execs the daemon in-process, so pane children inherit the
# bundle's grants. Deliberately does NOT install: TCC grants bind to the
# bundle's designated requirement — stable across rebuilds under the Developer
# ID identity, voided by every rebuild when the ad-hoc fallback signs it
# (docs/MUX.md "macOS app bundle"). Not part of checkall.
app:
	mkdir -p build/Par-mux.app/Contents/MacOS build/Par-mux.app/Contents/Resources
	cc -O2 -o build/Par-mux.app/Contents/MacOS/Par-mux \
		crates/par-mux/app/launcher.c crates/par-mux/app/permissions.m \
		-framework CoreGraphics -framework ApplicationServices -framework AVFoundation
	cp crates/par-mux/app/Info.plist build/Par-mux.app/Contents/Info.plist
	printf 'APPL????' > build/Par-mux.app/Contents/PkgInfo
	@if security find-identity -v -p codesigning 2>/dev/null | grep -q '"Developer ID Application:'; then \
		ID=$$(security find-identity -v -p codesigning 2>/dev/null | grep '"Developer ID Application:' | head -1 | sed -E 's/.*"(.*)".*/\1/'); \
		echo "Signing bundle with: $$ID"; \
		codesign --force --timestamp --options runtime --entitlements crates/par-mux/app/Par-mux.entitlements --sign "$$ID" build/Par-mux.app/Contents/MacOS/Par-mux && \
		codesign --force --timestamp --options runtime --entitlements crates/par-mux/app/Par-mux.entitlements --sign "$$ID" build/Par-mux.app; \
	else \
		echo "ERROR: no Developer ID identity in keychain; refusing to build the bundle ad-hoc" >&2; \
		echo "(ad-hoc signatures void TCC grants on every rebuild and cannot hold a stored deny)" >&2; \
		exit 1; \
	fi
	plutil -lint build/Par-mux.app/Contents/Info.plist

# macOS only: restart the daemon under the installed Par-mux.app bundle's
# launchd label (com.paulrobello.par-mux) so the relaunch keeps the bundle's
# TCC grants — the one restart shape pane children inherit permissions from.
# The launcher execs ~/.cargo/bin/par-mux, so the restart lands on whatever
# `make par-mux-install` last installed. kickstart -k blocks until the old
# instance exits (its final state save) — a scrollback-heavy tree takes a
# few seconds; sessions restore on the way back up.
app-restart:
	launchctl kickstart -k gui/$(shell id -u)/com.paulrobello.par-mux

# ARC-105: alias of `dev` (streaming comes from pyproject features).
dev-streaming: dev
	@echo ""
	@echo "You can now run the streaming demo:"
	@echo "  make examples-streaming"
	@echo ""
	@echo "Or manually:"
	@echo "  python examples/streaming_demo.py"
	@echo ""
	@echo "Then open examples/streaming_client.html in your browser"
	@echo ""

watch:
	@if ! command -v cargo-watch > /dev/null; then \
		echo "cargo-watch not found. Install with:"; \
		echo "  cargo install cargo-watch"; \
		exit 1; \
	fi
	cargo watch -x "build --release" -s "uv run maturin develop --release"

# ============================================================================
# Testing
# ============================================================================

test: test-rust test-rust-streaming test-python

# The src/streaming modules holding tests that exist only with `mux`; no leg
# without it compiles them. A new `#[cfg(feature = "mux")]` test in another
# module needs that module here and in ci.yml's mux-backed streaming step
# (mux-streaming-tests-check compares the two).
# Named rather than `streaming::`, which adds minutes of tests other legs run.
MUX_STREAMING_TESTS := streaming::mux_factory streaming::session streaming::roster_watcher streaming::tree_watcher streaming::watcher_common

# A test pane with no command runs `$SHELL`. On macOS that is the developer's
# login shell, whose prompt can take longer to appear than a test waits.
# Elsewhere the suites keep the environment's shell, as CI has it.
PANE_SHELL_ENV := $(if $(filter Darwin,$(shell uname -s)),env SHELL=/bin/sh)

test-rust:
	@echo "Running Rust tests (lib unit tests + integration tests in tests/)..."
	@n=`cargo test -p par-mux --features attach -- --list --ignored 2>/dev/null | grep -c ': test'`; echo "Deferred $$n load-sensitive tests (run via make test-rust-sensitive; checkall-ci still covers them)"
	cargo test --no-default-features --features pyo3/auto-initialize,ffi
	@echo "Running par-term-streamer binary tests (bin unit + end-to-end; the binary needs streaming-bin, so no other run builds them)..."
	cargo test --no-default-features --features rust-only,streaming-bin,mux --bin par-term-streamer --test test_streamer_binary
	@echo "Running python_bindings unit tests (python-test: python minus extension-module, so tests link a real interpreter)..."
	cargo test --lib --no-default-features --features python-test
	@echo "Running serde-feature tests (replay-snapshot round-trip; rust-only keeps the dep tree small)..."
	cargo test --lib --no-default-features --features rust-only,serde
	@echo "Running the root with the mux re-export on (mux_feature_isolation + the root lib under mux features)..."
	$(PANE_SHELL_ENV) cargo test --no-default-features --features rust-only,mux-bin,serde,attach -- --test-threads=1
	@echo "Running the full par-mux member suite (lib + bin unit tests + integration tests; serialized because PTY spawns contend in parallel)..."
	PAR_MUX_NO_APP_WRAPPER=1 $(PANE_SHELL_ENV) cargo test -p par-mux --features attach -- --test-threads=1
	@echo "Running the mux-backed streaming tests (MuxSessionFactory needs both features; no other run enables them together)..."
	@set -e; \
	retry_once() { \
		name="$$1"; shift; \
		if ! "$$@"; then \
			echo ""; \
			echo "RETRY 1 for $$name: first run failed above; re-running the suite once."; \
			"$$@" || { echo "$$name failed on the retry too"; exit 1; }; \
			echo "$$name: PASSED ON RETRY 1 (first run failed; treating as a load flake)"; \
		else \
			echo "$$name: passed"; \
		fi; \
	}; \
	retry_once "mux-backed streaming suite" $(PANE_SHELL_ENV) cargo test --lib --no-default-features --features rust-only,streaming,mux,serde -- --test-threads=1 --nocapture $(MUX_STREAMING_TESTS)
	@echo "Running the par-term-emu-core member suites (ARC-007 O2: each mirrors the root run above that compiled the same core features before the split)..."
	cargo test -p par-term-emu-core --features ffi
	cargo test -p par-term-emu-core --lib --features python,pty_session,screenshot,macro-yaml
	cargo test -p par-term-emu-core --lib --features serde
	cargo test -p par-term-emu-core --features mux,serde -- --test-threads=1
	cargo test --locked -p par-term-emu-core --lib --features self-update self_update::

test-rust-streaming:
	@echo "Running Rust streaming tests (lib unit tests + integration tests in tests/)..."
	cargo test --no-default-features --features pyo3/auto-initialize,streaming
	cargo test -p par-term-emu-core

# Load-sensitive leg (2026-10-27): tests labeled `#[ignore = "load-sensitive ..."]`
# are skipped by every default cargo/nextest run, so a loaded host can gate
# load-insensitive changes. This target runs exactly the labeled set;
# test-mux-ci's nextest legs carry --run-ignored all, so checkall-ci keeps full
# coverage and stays the done gate for changes touching labeled tests.
.PHONY: test-rust-sensitive
test-rust-sensitive:
	@echo "Running the load-sensitive Rust tests (labeled ignore = load-sensitive)..."
	@n=`cargo test -p par-mux --features attach -- --list --ignored 2>/dev/null | grep -c ': test'`; echo "  $$n labeled tests"
	PAR_MUX_NO_APP_WRAPPER=1 $(PANE_SHELL_ENV) cargo test -p par-mux --features attach -- --test-threads=1 --ignored

test-python: dev
	@echo "Running Python tests..."
	uv run pytest tests/ -v

# QA-111: the PTY-spawning family runs in the default local suite too, but
# GitHub runners hang on PTY I/O, so CI keeps its --ignore entries for these
# files (ci.yml) and this target gives them a dedicated, more generous entry
# point (the 5s default timeout races wait_for's own 5s budget).
test-pty: dev
	@echo "Running PTY tests..."
	uv run pytest tests/test_pty.py tests/test_pty_resize_sigwinch.py tests/test_nested_shell_resize.py tests/test_ioctl_size.py tests/test_pty_screenshot.py -v --timeout=30

coverage:
	@echo "Running Rust coverage via cargo-llvm-cov (lib + integration tests, streaming feature)..."
	@command -v cargo-llvm-cov >/dev/null 2>&1 || { \
		echo "cargo-llvm-cov not installed. Install with:"; \
		echo "  cargo install cargo-llvm-cov"; \
		echo "  rustup component add llvm-tools-preview"; \
		exit 1; }
	cargo llvm-cov --no-default-features --features pyo3/auto-initialize,streaming --summary-only

coverage-html:
	@echo "Generating HTML Rust coverage report at target/llvm-cov/html/index.html ..."
	cargo llvm-cov --no-default-features --features pyo3/auto-initialize,streaming --open

coverage-python: dev
	@echo "Running Python coverage via pytest-cov..."
	uv run pytest tests/ --cov=par_term_emu_core_rust --cov-report=term-missing

# ============================================================================
# Code Quality
# ============================================================================

fmt:
	@echo "Formatting Rust code..."
	cargo fmt --all

fmt-python:
	@echo "Formatting Python code..."
	uv run ruff format .

lint:
	@echo "Running Rust linters and auto-fixing issues..."
	cargo clippy --all-targets --features python,streaming,mux,mux-bin,serde,streaming-bin,ffi,attach --fix --allow-dirty --allow-staged -- -D warnings
	cargo clippy -p par-term-emu-core --all-targets --features screenshot,pty_session,serde,macro-yaml,mux,ffi,python --fix --allow-dirty --allow-staged -- -D warnings
	cargo clippy -p par-mux --all-targets --features mux-bin --fix --allow-dirty --allow-staged -- -D warnings
	cargo clippy -p par-mux --all-targets --features mux-bin,attach --fix --allow-dirty --allow-staged -- -D warnings
	cargo fmt --all

lint-python:
	@echo "Running Python linters and auto-fixing issues..."
	uv run ruff format .
	uv run ruff check --fix .
	uv run pyright .

# ARC-115: the non-mutating lint gate checkall runs. `lint`/`lint-python`
# stay the auto-fix targets; a gate reports drift instead of rewriting it.
# Keep the clippy feature lists in sync with `lint`, `clippy`, the
# pre-commit clippy hooks, and ci.yml's clippy steps (attach included).
lint-check:
	@echo "Running non-mutating lint checks (Rust fmt + clippy, Python ruff + pyright)..."
	cargo fmt --all -- --check
	cargo clippy --all-targets --features python,streaming,mux,mux-bin,serde,streaming-bin,ffi,attach -- -D warnings
	cargo clippy -p par-term-emu-core --all-targets -- -D warnings
	cargo clippy -p par-term-emu-core --all-targets --features screenshot,pty_session,serde,macro-yaml,mux,ffi,python -- -D warnings
	cargo clippy -p par-mux --all-targets -- -D warnings
	cargo clippy -p par-mux --all-targets --features mux-bin -- -D warnings
	cargo clippy -p par-mux --all-targets --features mux-bin,attach -- -D warnings
	uv run ruff format --check .
	uv run ruff check .
	uv run pyright .

check:
	@echo "Checking Rust code..."
	cargo check

typecheck:
	@echo "Running type checks (Rust + Python)..."
	cargo check --all-targets --features python,streaming,mux,mux-bin,ffi,attach
	cargo check -p par-term-emu-core --all-targets --features screenshot,pty_session,serde,macro-yaml,mux,ffi,python
	cargo check -p par-mux --all-targets --features attach
	uv run pyright

clippy:
	@echo "Running Rust clippy (check only, no auto-fix)..."
	cargo clippy --all-targets --features python,streaming,mux,mux-bin,serde,streaming-bin,ffi,attach -- -D warnings
	cargo clippy -p par-term-emu-core --all-targets --features screenshot,pty_session,serde,macro-yaml,mux,ffi,python -- -D warnings
	cargo clippy -p par-mux --all-targets --features mux-bin -- -D warnings
	cargo clippy -p par-mux --all-targets --features mux-bin,attach -- -D warnings

# Regenerate the _native.pyi stub from the built module (ARC-002).
# Needs a streaming build so streaming-only classes are captured; since
# ARC-105 `make dev` is one:
#   make dev && make stubs
stubs:
	@echo "Regenerating python/par_term_emu_core_rust/_native.pyi..."
	@if [ ! -d ".venv" ]; then \
		echo "Warning: .venv not found. Run 'make setup-venv' first."; \
		exit 1; \
	fi
	uv run python scripts/generate_stubs.py
	uv run ruff format python/par_term_emu_core_rust/_native.pyi

# Verify imports against the extension built from this checkout (ARC-002).
stub-check: dev
	@echo "Checking Python stub..."
	@if [ ! -d ".venv" ]; then \
		echo "Warning: .venv not found. Run 'make setup-venv' first."; \
		exit 1; \
	fi
	uv run python -c "import par_term_emu_core_rust"
	uv run pyright python/par_term_emu_core_rust/_native.pyi
	uv run python scripts/check_api_reference.py
	@uv run python scripts/check_docstring_examples.py

# QA-204: regenerate the stub from a streaming build and fail on drift.
# Not in checkall: it rebuilds the extension. The stub must come from a
# streaming build; since ARC-105 `dev` is one (dev-streaming is its alias).
stub-drift: dev-streaming stubs
	git diff --exit-code -- python/par_term_emu_core_rust/_native.pyi

# ENH-022: regenerate the resource-caps table in docs/SECURITY.md from the
# `/// cap:` doc comments on the size constants; the check flavor gates drift.
caps-table:
	python3 scripts/gen_caps_table.py

caps-table-check:
	python3 scripts/gen_caps_table.py --check

# ARC-002: the pi/omp agent-state extension assets are generated from one
# template (scripts/gen_extensions.py), so a fix lands once, not per fork.
# Run gen-extensions after editing the template; commit the regenerated
# assets; extensions-check gates drift in checkall.
gen-extensions:
	python3 scripts/gen_extensions.py

extensions-check:
	python3 scripts/gen_extensions.py --check
	python3 scripts/gen_extensions.py --self-test

# QA-004: web_term/ is the committed static export the streamer serves;
# fail when a web-terminal-frontend input is newer than the committed
# build (the remedy is a rebuild, not a commit-time copy).
web-term-freshness-check:
	python3 scripts/check_web_term_freshness.py --self-test
	python3 scripts/check_web_term_freshness.py

# ENH-027: generate include/terminal_core.h from src/ffi.rs. Run after any
# #[repr(C)] type or extern "C" fn change; commit the regenerated header.
# Requires cbindgen: cargo install cbindgen --locked
ffi-header:
	@command -v cbindgen >/dev/null 2>&1 || { \
		echo "ERROR: cbindgen not found — cargo install cbindgen --locked"; \
		exit 1; \
	}
	cbindgen --config cbindgen.toml --crate par-term-emu-core-rust --output include/terminal_core.h

# Fail when the committed header is not what cbindgen would generate.
# cbindgen's skip-warnings (crate consts it refuses to export) are noise —
# captured and printed only when generation actually fails.
ffi-header-check:
	@command -v cbindgen >/dev/null 2>&1 || { \
		echo "ERROR: cbindgen not found — cargo install cbindgen --locked"; \
		exit 1; \
	}
	@tmp=$$(mktemp); err=$$(mktemp); \
	cbindgen --config cbindgen.toml --crate par-term-emu-core-rust --output $$tmp 2>$$err; \
	status=$$?; \
	if [ $$status -ne 0 ]; then cat $$err; rm -f $$tmp $$err; exit $$status; fi; \
	diff -u include/terminal_core.h $$tmp; \
	status=$$?; \
	rm -f $$tmp $$err; \
	if [ $$status -ne 0 ]; then \
		echo "ERROR: include/terminal_core.h is stale — run: make ffi-header"; \
	fi; \
	exit $$status

# ENH-027/ENH-034: fail when the FFI documentation drifts from src/ffi.rs
# and the headers — exported fns, header typedefs, TERM_* constants, the
# ABI Version table, and stale "hand-written header" claims. Pure python3,
# no build needed; --self-test injects one drift per check. Same shape as
# the mux docs gate.
ffi-surface-check:
	python3 scripts/check_ffi_surface.py
	python3 scripts/check_ffi_surface.py --self-test

# ENH-033: gate MUX.md and the API_REFERENCE notification_type list against
# the mux code (COMMANDS, mutates(), emit(), notification_type). Pure
# python3, no build needed — same as the FFI gates.
mux-docs-check:
	python3 scripts/check_mux_docs.py
	python3 scripts/check_mux_docs.py --self-test

# ARC-005: ratchet the daemon tree's raw tree.lock()/state.lock() sites
# against the baseline in the script; conversion target is the scoped
# handle (crates/par-mux/src/mux/tree/lock.rs). Pure python3, no build.
mux-lock-sites-check:
	python3 scripts/check_mux_lock_sites.py
	python3 scripts/check_mux_lock_sites.py --self-test

# H-API: the versioned JSON command schema (list-commands -J,
# par-mux --print-schema) is generated from the COMMANDS table and the
# MUX.md Command Reference; the check fails when the committed file drifts.
mux-schema:
	python3 scripts/gen_mux_schema.py

mux-schema-check:
	python3 scripts/gen_mux_schema.py --check
	python3 scripts/gen_mux_schema.py --self-test

# par-mux shell completions, generated from the clap surface by the hidden
# `--print-completions SHELL` flag (release feature set mux-bin,attach).
# Names follow clap_complete's Shell::file_name. The check regenerates into
# a temp dir and fails when the tracked scripts drift from the CLI.
PAR_MUX_COMPLETIONS_DIR := crates/par-mux/completions
PAR_MUX_COMPLETIONS := bash:par-mux.bash zsh:_par-mux fish:par-mux.fish powershell:_par-mux.ps1 elvish:par-mux.elv

define gen_par_mux_completions
	cargo build -q -p par-mux --bin par-mux --features mux-bin,attach
	mkdir -p $(1)
	@for pair in $(PAR_MUX_COMPLETIONS); do \
		shell=$${pair%%:*}; file=$${pair#*:}; \
		cargo run -q -p par-mux --bin par-mux --features mux-bin,attach -- --print-completions $$shell > $(1)/$$file || exit 1; \
	done
endef

completions:
	$(call gen_par_mux_completions,$(PAR_MUX_COMPLETIONS_DIR))

completions-check:
	@tmp=$$(mktemp -d); \
	$(MAKE) --no-print-directory _completions-into DIR=$$tmp || { rm -rf $$tmp; exit 1; }; \
	if diff -ru $(PAR_MUX_COMPLETIONS_DIR) $$tmp; then rm -rf $$tmp; echo "par-mux completions are in sync"; \
	else rm -rf $$tmp; echo "par-mux completions drifted from the clap surface: run 'make completions' and commit $(PAR_MUX_COMPLETIONS_DIR)"; exit 1; fi

_completions-into:
	$(call gen_par_mux_completions,$(DIR))

# ENH-057: every "pinned by `test`" citation in docs/*.md and CHANGELOG
# [Unreleased] names a test fn or test target that exists. Pure python3.
pinned-tests-check:
	python3 scripts/check_pinned_tests.py
	python3 scripts/check_pinned_tests.py --self-test

# ENH-055: every env var production code reads is in the CONFIG_REFERENCE
# table (or MUX.md's pane env contract / STREAMING.md). Pure python3.
env-docs-check:
	python3 scripts/check_env_docs.py
	python3 scripts/check_env_docs.py --self-test

# Kanban 01a18331: the streamer's OTLP metrics ride the opt-in `otel` feature,
# which no other gate compiles — keep the feature build green and the default
# build OTel-free (criterion 1).
otel-check:
	cargo check --locked --no-default-features --features rust-only,streaming,otel
	cargo test --locked --lib --no-default-features --features rust-only,streaming,otel streaming::metrics::
	cargo test --locked -p par-term-emu-core --features otel --lib otel::
	@count=$$(cargo tree --no-default-features --features rust-only -e normal | grep -ci "^opentelemetry"); \
	if [ "$$count" != "0" ]; then echo "ERROR: default build pulls opentelemetry ($$count refs)"; exit 1; fi
	@dup=$$(cargo tree -d | grep -cE "^opentelemetry"); \
	if [ "$$dup" != "0" ]; then echo "ERROR: duplicate opentelemetry tree"; exit 1; fi
	python3 scripts/check_env_docs.py --self-test

# Kanban 01a18d2606: the daemon's OTLP metrics ride the par-mux member's
# opt-in `otel` feature, which no other gate compiles — keep the feature
# build green, run the metrics tests through an in-memory exporter, and keep
# the default member build OTel-free.
mux-otel-check:
	cargo check --locked -p par-mux --features mux-bin,otel
	cargo test --locked -p par-mux --features mux-bin,otel --lib mux::metrics::
	@count=$$(cargo tree --no-default-features -p par-mux -e normal | grep -ci "^opentelemetry"); \
	if [ "$$count" != "0" ]; then echo "ERROR: default par-mux build pulls opentelemetry ($$count refs)"; exit 1; fi
	@dup=$$(cargo tree -d | grep -cE "^opentelemetry"); \
	if [ "$$dup" != "0" ]; then echo "ERROR: duplicate opentelemetry tree"; exit 1; fi

# ARC-008: the main crate's par-term-emu-derive dependency spec must name
# derive/Cargo.toml's version (publish strips `path`, so crates.io resolves
# the spec). Pure python3 stdlib; also runs from release-check.
derive-version-check:
	python3 scripts/check_derive_version.py
	python3 scripts/check_derive_version.py --self-test

# ARC-007 O2: crates/par-term-emu-core versions in lockstep with the root
# (its CARGO_PKG_VERSION is the XTVERSION reply) and the root pins it exactly.
core-version-check:
	python3 scripts/check_core_version.py
	python3 scripts/check_core_version.py --self-test

# ARC-011: the root [package] exclude list is baseline-locked and the real
# `cargo package --list` output must contain no forbidden path, so agent
# config dirs and repo-infra files can never reach a published crate again.
package-exclude-check:
	python3 scripts/check_package_exclude.py
	python3 scripts/check_package_exclude.py --self-test

# Card 01a28736: the release run publishes each crate only when its version
# is missing from crates.io, so a member whose packaged form drifted (a root
# [workspace.dependencies] bump changes both members' manifests with no file
# change under crates/) kept its version and was skipped. The two scripts
# below run in the release workflow (version-check and publish-crates); the
# offline self-tests ride in checkall and release-check. The live targets are
# NOT in either gate: they need the network, and check-published fails by
# design whenever a member's source moved since its published version.
publish-gates-selftest:
	python3 scripts/check_published_crates.py --self-test
	python3 scripts/check_publish_graph.py --self-test

# Packaged form of every member vs crates.io (STALE members need a bump).
check-published:
	python3 scripts/check_published_crates.py

# The root crate as a registry consumer; add --patch-missing to patch members
# crates.io lacks (a local run before the members are published).
check-publish-graph:
	python3 scripts/check_publish_graph.py

# Card 01a1f77c: the 0.84.1 deploy run burned on maturin-action pins left at
# 1.99.0 after rust-version rose to 1.100 — a divergence local gates never see.
workflow-toolchain-check:
	python3 scripts/check_workflow_toolchains.py
	python3 scripts/check_workflow_toolchains.py --self-test

# Card 01a2777b3c: 8055b9c2 added the release-gate test job as a leaf, so
# github-release could start on a red test that merely ran in parallel.
# deployment.yml runs the check itself before any build starts; this leg
# is the check plus its mutation self-test.
release-gate-wiring-check:
	python3 scripts/check_release_gate_wiring.py
	python3 scripts/check_release_gate_wiring.py --self-test

# Card 01a25301be: the 0.98.0 cut stored 4 of its 16 files before PyPI's
# 10 GiB project cap refused the fifth, after the GitHub Release and
# crates.io had published. deployment.yml runs the check before the release
# gate and again before the first upload; this leg is the offline self-test.
pypi-quota-check:
	python3 scripts/check_pypi_quota.py --self-test

# The fleet update script's offline self-test: the Linux swap must leave
# named daemons running (card 01a2575144ec). No network, no host.
fleet-update-check:
	bash scripts/fleet_update_par_mux.sh --self-test

# ARC-009: the writer for the lockstep train the two checks above verify.
# Refuses (writes nothing) unless every site matches the current version once.
set-version:
	@if [ -z "$(VERSION)" ]; then echo "usage: make set-version VERSION=X.Y.Z"; exit 1; fi
	python3 scripts/set_version_train.py $(VERSION)

version-train-check:
	python3 scripts/set_version_train.py --self-test

# ARC-005 / ARC-002: the member's #[doc(hidden)] pub promotions are public API
# to any embedder of the published crate; the set must match the DESIGN.md
# baseline and may only shrink (ceilings in the script: zero fields, a total
# that is lowered when items are removed).
doc-hidden-check:
	python3 scripts/check_doc_hidden.py
	python3 scripts/check_doc_hidden.py --self-test

# Ratchet on fragile test timing (CONTRIBUTING.md, "Timing in tests").
test-timing-check:
	python3 scripts/check_test_timing.py
	python3 scripts/check_test_timing.py --self-test

# ARC-001: Terminal/PtyTerminal flat-method ratchet over the committed
# _native.pyi (no build needed). New API areas ship as separate pyclasses.
api-surface-check:
	python3 scripts/check_api_surface.py
	python3 scripts/check_api_surface.py --self-test

# ARC-006: every public par-term-emu-core module keeps its historical
# par_term_emu_core_rust::<module> path; src/lib.rs's re-export list is
# hand-maintained, so this compares it against the member's module list.
reexports-check:
	python3 scripts/check_reexports.py
	python3 scripts/check_reexports.py --self-test

# python/python-test feature parity gate (audit 2026-11-06 ARC-001): the
# two lists must differ only in the pyo3 activation entry, so cargo test
# exercises the same surface the shipped wheel builds. Pure python3.
python-features-check:
	python3 scripts/check_python_features.py
	python3 scripts/check_python_features.py --self-test

# A module in only one of the two lists is never run by the other gate.
# Pure python3.
mux-streaming-tests-check:
	python3 scripts/check_mux_streaming_tests.py
	python3 scripts/check_mux_streaming_tests.py --self-test

# ARC-001: field-count ratchet on the core Terminal struct. New state goes
# into a terminal/state.rs sub-struct, never a new top-level field.
terminal-fields-check:
	python3 scripts/check_terminal_fields.py
	python3 scripts/check_terminal_fields.py --self-test

# ARC-007: ratchet on the sequence handlers' terminal access. Handlers
# take capabilities, not &mut Terminal; the sanctioned ctx builders are
# allowlisted (crates/par-term-emu-core/DESIGN.md).
handler-surface-check:
	python3 scripts/check_handler_surface.py
	python3 scripts/check_handler_surface.py --self-test

# ARC-012: variant-count ratchet on TerminalEvent. A new variant lands with
# its event_fields.rs branch (and _native.pyi when Python-visible) in the
# same commit; growth past the baseline is a reviewed decision.
terminal-event-check:
	python3 scripts/check_terminal_event.py
	python3 scripts/check_terminal_event.py --self-test

# DOC-004: docstring coverage of the generated Python stub. Pure python3
# over the committed _native.pyi, so no build or venv is needed.
stub-docs-check:
	python3 scripts/check_stub_docstrings.py
	python3 scripts/check_stub_docstrings.py --self-test

# Release packaging for the standalone par-mux binaries (deployment.yml
# build-mux-binaries). Pure python3 stdlib; --self-test builds a fake binary
# and verifies archive layout, exec-bit preservation, and checksum integrity.
mux-package-check:
	python3 scripts/package_mux_release.py --self-test

# Card 01a11f5dd65177beb5fd8e5f85ddfa02 follow-up: 22 broken/private
# intra-doc links sat undetected because nothing ran rustdoc with -D
# warnings. Audit DOC-001: the gate covered only par-mux, so 17 more
# accumulated in the two other crates.io-published crates; all three are
# gated now. The root runs python-test (not the extension-module default)
# so it links. ~1s each warm; the full graph docs only on change.
# The streaming,mux root leg compiles src/streaming/mux_factory (gated on
# BOTH features) — the plain `--features mux` form never reaches it, and a
# private intra-doc link from MuxUploadPipe hid there until 2026-10-29.
rustdoc-check:
	RUSTDOCFLAGS="-D warnings" cargo doc -p par-mux --features mux-bin --no-deps
	RUSTDOCFLAGS="-D warnings" cargo doc -p par-term-emu-core --no-deps
	RUSTDOCFLAGS="-D warnings" cargo doc --no-default-features --features python-test --no-deps
	RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --features streaming,mux -p par-term-emu-core-rust

# Seed the docs/MANUAL-PASS.md daemon: fresh daemon on /tmp/manual-mux with a
# split demo session, ready to attach from the terminal under test. Re-runs
# WIPE the socket's saved tree (stop, then remove the state file and its
# last-good snapshot — a plain restart would restore every stale session
# from previous runs), so the seed is always a clean single-session tree.
# Pane ids restart at %0 on a wiped tree; the split still targets the pane
# id `list-panes` reports rather than assuming one.
mux-manual-seed:
	@cargo build --release -p par-mux --bin par-mux --features mux-bin,attach && \
	P=target/release/par-mux; \
	$$P --socket /tmp/manual-mux --stop >/dev/null 2>&1 || true; \
	STATE_DIR="$$HOME/.local/state/par-mux"; \
	[ -d "$$HOME/Library/Application Support/par-mux" ] && STATE_DIR="$$HOME/Library/Application Support/par-mux"; \
	rm -f "$$STATE_DIR"/manual-mux.state.json*; \
	($$P --socket /tmp/manual-mux --no-attach &); \
	sleep 1; \
	$$P --socket /tmp/manual-mux --cmd "new-session -s demo" && \
	PANE=$$($$P --socket /tmp/manual-mux --cmd list-panes | head -1) && \
	$$P --socket /tmp/manual-mux --cmd "split-window -t $$PANE -h" && \
	echo "Seeded: target/release/par-mux attach --socket /tmp/manual-mux  (session demo, first pane $$PANE)"

# ENH-035: offline intra-repo link + GitHub-slug anchor check over the
# shipped docs. External URLs are skipped (--offline). The non-recursive
# docs/*.md glob keeps out docs/opus/, docs/fable/ and docs/research/
# (planning and archive material); AUDIT*.md quote broken links as audit
# evidence and stay out. No --cache: an offline run is sub-second and --cache
# would drop .lycheecache into the working tree.
DOC_LINK_FILES := docs/*.md README.md CONTRIBUTING.md QUICKSTART.md CHANGELOG.md CLAUDE.md AGENTS.md .github/workflows/README.md crates/*/DESIGN.md crates/par-mux/skills/par-mux/SKILL.md
doc-links-check:
	@command -v lychee >/dev/null 2>&1 || { \
		echo "ERROR: lychee not found — brew install lychee (or cargo install lychee --locked)"; \
		exit 1; \
	}
	lychee --offline --include-fragments --no-progress $(DOC_LINK_FILES)

# DOC-004: root-relative backticked path citations over the same file set
# (CHANGELOG.md excluded — its citations are as-of-release history that must
# not be rewritten). The script parses DOC_LINK_FILES above, so AGENTS.md is
# covered without a second list; <!-- doc-path: example --> lines are waived
# (the style guide's marker for intentionally nonexistent paths).
doc-paths-check:
	python3 scripts/check_doc_paths.py
	python3 scripts/check_doc_paths.py --self-test

# ENH-036: release-time gate, deliberately NOT part of checkall — mid-cycle
# the top CHANGELOG section is legitimately incomplete. Run before tagging.
# audit-deps joins it (SEC-002): a cut cannot leave with the advisory gate
# red (needs network, like the rest of this target's inputs).
release-check: derive-version-check core-version-check package-exclude-check publish-gates-selftest audit-deps
	python3 scripts/check_release_notes.py && python3 scripts/check_release_notes.py --self-test

# SEC-001: verify a cut's built assets all carry minisign signatures that
# verify against the pinned key. Run against the assembled asset directories
# before uploading (CI signs and uploads its own; this is the local-cut check).
release-signature-check:
	bash scripts/check-release-signatures.sh release-binaries mux-release web-frontend

# ENH-040: dependency advisories across all three ecosystems. Needs network
# (advisory DB, npm and PyPI audit APIs); deliberately NOT in checkall.
# pip-audit runs under --python-preference only-system: uv-managed
# (python-build-standalone) interpreters abort during pip-audit's venv
# bootstrap on macOS because it copies the interpreter binary; system
# interpreters survive the copy, on macOS and CI alike.
# bun audit ignores GHSA-vfj7-8cjw-p6xm (SEC-214): braces <=3.0.3
# stack-exhaustion DoS with no patched release (checked 2026-10-12), reached
# only through the eslint dev chain (eslint-config-next >
# @next/eslint-plugin-next > fast-glob > micromatch), never in the static
# build or runtime. Remove the ignore once a patched braces ships, then add
# "braces": ">=<patched>" to web-terminal-frontend/package.json overrides.
# pip-audit ignores CVE-2026-137940: a crafted TIFF crashes ImageMath integer
# division in pillow 13.0.0, with no patched release (checked 2026-12-22).
# Nothing here uses ImageMath, and pillow is only the optional `image` extra
# for tests and examples. Remove the ignore and raise the floor once a
# patched pillow ships.
audit-deps:
	@command -v cargo-deny >/dev/null 2>&1 || { echo "ERROR: cargo-deny not found — cargo install cargo-deny --locked"; exit 1; }
	@command -v bun >/dev/null 2>&1 || { echo "ERROR: bun not found — install from https://bun.sh"; exit 1; }
	@command -v uvx >/dev/null 2>&1 || { echo "ERROR: uv not found — brew install uv (or https://docs.astral.sh/uv)"; exit 1; }
	cargo deny check advisories sources bans
	cd web-terminal-frontend && bun audit --ignore=GHSA-vfj7-8cjw-p6xm
	@reqs=$$(mktemp); \
	uv export --frozen --no-emit-project --no-hashes --all-extras --format requirements-txt -o $$reqs && \
	uvx --python-preference only-system pip-audit --strict --ignore-vuln CVE-2026-137940 -r $$reqs; \
	status=$$?; rm -f $$reqs; exit $$status

# Leg order is fail-fast ascending cost (audit ARC-006): cheap
# version/header/API-surface gates first, then lint-check, then the feature
# builds (otel) and the doc builds, then the test legs. Keep lint-check
# ahead of every build leg; later edits to this list must preserve that.
checkall: extensions-check web-term-freshness-check ffi-header-check ffi-surface-check derive-version-check core-version-check package-exclude-check publish-gates-selftest workflow-toolchain-check release-gate-wiring-check pypi-quota-check fleet-update-check version-train-check doc-hidden-check reexports-check api-surface-check test-timing-check python-features-check mux-streaming-tests-check terminal-fields-check handler-surface-check terminal-event-check mux-docs-check mux-lock-sites-check caps-table-check mux-schema-check completions-check env-docs-check lint-check otel-check mux-otel-check pinned-tests-check stub-docs-check mux-package-check rustdoc-check doc-links-check doc-paths-check test-integrations test-rust test-rust-streaming stub-check test-python test-web
	@echo ""
	@echo "======================================================================"
	@echo "  All code quality checks passed!"
	@echo "======================================================================"
	@echo ""
	@echo "Summary:"
	@echo "  ✓ FFI header + surface checks"
	@echo "  ✓ Derive crate version spec in sync"
	@echo "  ✓ Rust tests"
	@echo "  ✓ Rust streaming tests"
	@echo "  ✓ Rust format (checked)"
	@echo "  ✓ Rust lint (clippy, -D warnings)"
	@echo "  ✓ Python format (checked)"
	@echo "  ✓ Python lint (ruff)"
	@echo "  ✓ Python type check (pyright)"
	@echo "  ✓ Python stub check (pyright)"
	@echo "  ✓ Python tests"
	@echo "  ✓ Agent-state extension wire tests (vitest)"
	@echo "  ✓ Web frontend tests (vitest)"
	@echo "  ✓ Caps table in sync"
	@echo "  ✓ Doc links + anchors (lychee, offline)"
	@echo "  ✓ Doc path citations (backticked repo paths)"
	@echo ""

# CI-parity gate (two-tier convention: checkall stays fast, checkall-ci adds
# what CI's mux-test job runs that the fast gate skips — the par-mux
# integration suites incl. the attach client, the D1 sim isolation build,
# the mux feature-set runs — plus the local-only python-test,streaming combo,
# the pinned feature-combination checks, and the Windows MSVC cross-target
# checks).
# stub-drift (ARC-001) rides here, not in checkall, because it rebuilds the
# extension: the regenerated _native.pyi must match the committed file or
# every stub-reading gate measures a file the wheel does not ship.
# Heavy; run before pushing, not per-iteration.
# CI-parity legs run last: the fast gate's version/lint failures surface
# before the Windows cross-target builds and the feature-combo matrix.
checkall-ci: checkall test-mux-ci test-python-streaming-ci stub-drift cross-target-check check-feature-combos
	@echo ""
	@echo "======================================================================"
	@echo "  All CI-parity checks passed!"
	@echo "======================================================================"

# The mux nextest runs of CI's mux-test job, same serial ci profile
# (.config/nextest.toml), plus the D1 isolation build and dep assertion.
# The three daemon-spawning legs retry once on failure — a first run lost
# to host-load flake re-runs the whole suite once before the gate fails,
# while a genuine failure still fails on the retry. The retry is printed
# ("RETRY 1 for ...") so gate readers see it; assertions are untouched.
# The D1 denylist is single-sourced in scripts/d1_denylist.txt (one crate
# name per line; grep -f treats blank/comment lines as patterns, so keep
# the file pure). The same file feeds ci.yml's D1 step and the sim
# assert_absent block in scripts/check_features.sh.
D1_DENYLIST_FILE := scripts/d1_denylist.txt
test-mux-ci:
	@echo "Running the mux CI suites (nextest ci profile, serial)..."
	cargo build --locked --no-default-features --features sim
	@out=$$(cargo tree --locked --no-default-features --features sim -e normal); \
	if echo "$$out" | grep -qEf $(D1_DENYLIST_FILE); then \
		echo "D1 violation: sim pulled a denylisted crate (list: $(D1_DENYLIST_FILE)):"; \
		echo "$$out" | grep -Ef $(D1_DENYLIST_FILE); \
		exit 1; \
	fi
	@set -e; \
	retry_once() { \
		name="$$1"; shift; \
		if ! "$$@"; then \
			echo ""; \
			echo "RETRY 1 for $$name: first run failed above; re-running the suite once."; \
			"$$@" || { echo "$$name failed on the retry too"; exit 1; }; \
			echo "$$name: PASSED ON RETRY 1 (first run failed; treating as a load flake)"; \
		else \
			echo "$$name: passed"; \
		fi; \
	}; \
	retry_once "mux integration suites" env PAR_MUX_NO_APP_WRAPPER=1 $(PANE_SHELL_ENV) cargo nextest run --profile ci --locked -p par-mux --features attach --run-ignored all; \
	retry_once "root mux re-export suites" $(PANE_SHELL_ENV) cargo nextest run --profile ci --locked --no-default-features --features rust-only,mux-bin,serde,attach --run-ignored all; \
	retry_once "mux-backed streaming suite" $(PANE_SHELL_ENV) cargo nextest run --profile ci --locked --lib --no-default-features --features rust-only,streaming,mux,serde --success-output=immediate $(MUX_STREAMING_TESTS); \
	cargo nextest run --profile ci --locked -p par-term-emu-core --features mux,serde --run-ignored all

# Windows MSVC cross-target checks: a misplaced #[cfg(unix)] broke the Windows
# attach build for weeks (merge 37da2f8d) while every host gate stayed green.
# `cargo check` stops before the link step, so no MSVC linker is needed; the
# triples only need `rustup target add`. Warnings fail via RUSTFLAGS="-D
# warnings" (same shape as rustdoc-check): with --target the flags reach only
# target/<triple> artifacts, so the host build cache is untouched, and
# registry deps stay cap-lints'd. One cargo line per check so either triple
# going red fails the target.
CROSS_TARGETS := aarch64-pc-windows-msvc x86_64-pc-windows-msvc
cross-target-check:
	@for t in $(CROSS_TARGETS); do \
		rustup target list --installed | grep -qx "$$t" || { echo "Missing rustup target $$t: run 'rustup target add $$t'"; exit 1; }; \
	done
	RUSTFLAGS="-D warnings" cargo check --locked --target aarch64-pc-windows-msvc -p par-mux --lib --tests --features mux-bin,attach
	RUSTFLAGS="-D warnings" cargo check --locked --target aarch64-pc-windows-msvc -p par-term-emu-core --lib --tests
	RUSTFLAGS="-D warnings" cargo check --locked --target x86_64-pc-windows-msvc -p par-mux --lib --tests --features mux-bin,attach
	RUSTFLAGS="-D warnings" cargo check --locked --target x86_64-pc-windows-msvc -p par-term-emu-core --lib --tests
	# Root crate: pyo3 needs PYO3_CROSS_PYTHON_VERSION when cross-compiling
	# without an abi3 feature; check stops before linking so no libpython is
	# needed. `streaming` is excluded: its rustls -> aws-lc-sys C build needs
	# Windows SDK headers that do not exist for a macOS->MSVC cross build —
	# CI covers the root crate's streaming surface natively on windows-latest.
	PYO3_CROSS_PYTHON_VERSION=3.12 RUSTFLAGS="-D warnings" cargo check --locked --target aarch64-pc-windows-msvc -p par-term-emu-core-rust --lib --tests --no-default-features --features python-test,mux,ffi
	PYO3_CROSS_PYTHON_VERSION=3.12 RUSTFLAGS="-D warnings" cargo check --locked --target x86_64-pc-windows-msvc -p par-term-emu-core-rust --lib --tests --no-default-features --features python-test,mux,ffi

# The streaming Python bindings and their tests compile only with python-test
# and streaming together; CI runs each feature alone and never the combo, so
# this leg is local-only by decision (Paul, 2026-10-15: no ci.yml change).
# Unfiltered: a name filter here hid 11 tests until 2026-12-23.
test-python-streaming-ci:
	cargo test --locked --lib --no-default-features --features python-test,streaming

# ENH-019: not part of checkall — the matrix takes minutes. Run after any
# [features] or dependency edit in Cargo.toml.
check-features:
	bash scripts/check_features.sh

# ARC-005: the pinned list of feature combinations real consumers build and
# the pairings no named profile covers. Bounded (about 90 s warm), unlike a
# cargo-hack powerset, so it rides checkall-ci rather than the fast gate.
check-feature-combos:
	bash scripts/check_feature_combos.sh

bench:
	@echo "Running VTE throughput benchmarks (criterion, ENH-007)..."
	cargo bench --no-default-features --features bench,ffi

# ============================================================================
# Pre-commit Hooks
# ============================================================================

pre-commit-install:
	@echo "Installing pre-commit hooks..."
	@if [ ! -d ".venv" ]; then \
		echo "Warning: .venv not found. Run 'make setup-venv' first."; \
		exit 1; \
	fi
	uv sync
	uv run pre-commit install
	@echo ""
	@echo "======================================================================"
	@echo "  Pre-commit hooks installed successfully!"
	@echo "======================================================================"
	@echo ""
	@echo "Hooks will now run automatically on 'git commit'."
	@echo "To run hooks manually: make pre-commit-run"
	@echo "To skip hooks on commit: git commit --no-verify"
	@echo ""

pre-commit-uninstall:
	@echo "Uninstalling pre-commit hooks..."
	uv run pre-commit uninstall
	@echo "Pre-commit hooks uninstalled."

pre-commit-run:
	@echo "Running pre-commit on all files..."
	uv run pre-commit run --all-files

pre-commit-update:
	@echo "Updating pre-commit hook versions..."
	uv run pre-commit autoupdate
	@echo ""
	@echo "Hook versions updated. Review changes in .pre-commit-config.yaml"

# ============================================================================
# Examples
# ============================================================================

examples: examples-basic

examples-basic: dev
	@echo "======================================================================"
	@echo "  Running Basic Terminal Examples"
	@echo "======================================================================"
	@echo ""
	@echo "Running basic_usage_improved.py..."
	uv run python examples/basic_usage_improved.py
	@echo ""
	@echo "Running colors_demo.py..."
	uv run python examples/colors_demo.py
	@echo ""
	@echo "Running cursor_movement.py..."
	uv run python examples/cursor_movement.py
	@echo ""
	@echo "Running scrollback_demo.py..."
	uv run python examples/scrollback_demo.py
	@echo ""
	@echo "Running text_attributes.py..."
	uv run python examples/text_attributes.py
	@echo ""
	@echo "======================================================================"
	@echo "  Basic examples completed!"
	@echo "======================================================================"

examples-pty: dev
	@echo "======================================================================"
	@echo "  Running PTY/Shell Examples"
	@echo "======================================================================"
	@echo ""
	@echo "Running pty_basic.py..."
	uv run python examples/pty_basic.py
	@echo ""
	@echo "Running pty_shell.py..."
	uv run python examples/pty_shell.py
	@echo ""
	@echo "Running pty_custom_env.py..."
	uv run python examples/pty_custom_env.py
	@echo ""
	@echo "Running pty_resize.py..."
	uv run python examples/pty_resize.py
	@echo ""
	@echo "Running pty_multiple.py..."
	uv run python examples/pty_multiple.py
	@echo ""
	@echo "Running pty_event_loop.py..."
	uv run python examples/pty_event_loop.py
	@echo ""
	@echo "Running pty_mouse_events.py..."
	uv run python examples/pty_mouse_events.py
	@echo ""
	@echo "======================================================================"
	@echo "  PTY examples completed!"
	@echo "======================================================================"

examples-streaming: dev-streaming
	@echo "======================================================================"
	@echo "  Running Terminal Streaming Demo"
	@echo "======================================================================"
	@echo ""
	@echo "Starting WebSocket streaming server..."
	@echo ""
	@echo "Once the server starts, open examples/streaming_client.html"
	@echo "in your web browser and connect to ws://localhost:8099"
	@echo ""
	@echo "Press Ctrl+C to stop the server"
	@echo ""
	uv run python examples/streaming_demo.py

examples-all: examples-basic examples-pty
	@echo ""
	@echo "======================================================================"
	@echo "  All examples completed!"
	@echo "======================================================================"

# ============================================================================
# Streaming Server (Standalone Rust Binary)
# ============================================================================

streamer-build:
	@echo "======================================================================"
	@echo "  Building Streaming Server (Debug)"
	@echo "======================================================================"
	@echo ""
	cargo build --bin par-term-streamer --no-default-features --features streaming-bin
	@echo ""
	@echo "Binary built: target/debug/par-term-streamer"
	@echo ""

streamer-build-release:
	@echo "======================================================================"
	@echo "  Building Streaming Server (Release)"
	@echo "======================================================================"
	@echo ""
	cargo build --bin par-term-streamer --no-default-features --features streaming-bin --release
	@echo ""
	@echo "Binary built: target/release/par-term-streamer"
	@echo ""

streamer-run: streamer-build-release
	@echo "======================================================================"
	@echo "  Running Streaming Server"
	@echo "======================================================================"
	@echo ""
	@echo "Starting server on ws://127.0.0.1:8099"
	@echo "Open examples/streaming_client.html or run 'make web-dev' in browser"
	@echo ""
	@echo "Press Ctrl+C to stop"
	@echo ""
	./target/release/par-term-streamer --port 8099 --theme iterm2-dark

streamer-run-auth: streamer-build-release
	@echo "======================================================================"
	@echo "  Running Streaming Server with Authentication"
	@echo "======================================================================"
	@echo ""
	@echo "Starting server on ws://127.0.0.1:8099"
	@echo "Authentication: ENABLED"
	@echo "API Key: test-key"
	@echo ""
	@echo "Connect with:"
	@echo "  - Header: Authorization: Bearer test-key"
	@echo "  - URL: ws://127.0.0.1:8099?api_key=test-key"
	@echo ""
	@echo "Press Ctrl+C to stop"
	@echo ""
	./target/release/par-term-streamer --port 8099 --theme iterm2-dark --api-key test-key

streamer-run-http: streamer-build-release
	@echo "======================================================================"
	@echo "  Running Streaming Server with HTTP Support"
	@echo "======================================================================"
	@echo ""
	@if [ ! -d "web_term" ]; then \
		echo "Error: web_term directory not found. Run 'make web-build-static' first."; \
		exit 1; \
	fi
	@echo "Starting server on http://127.0.0.1:8099"
	@echo "HTTP Server: ENABLED"
	@echo "Web Root: ./web_term"
	@echo ""
	@echo "Open your browser to:"
	@echo "  http://127.0.0.1:8099"
	@echo ""
	@echo "WebSocket endpoint:"
	@echo "  ws://127.0.0.1:8099/ws"
	@echo ""
	@echo "Press Ctrl+C to stop"
	@echo ""
	./target/release/par-term-streamer --port 8099 --theme iterm2-dark --enable-http --web-root ./web_term

streamer-run-macro: streamer-build-release
	@echo "======================================================================"
	@echo "  Running Streaming Server with Macro Playback"
	@echo "======================================================================"
	@echo ""
	@if [ ! -f "examples/demo.yaml" ]; then \
		echo "Error: examples/demo.yaml not found."; \
		echo "Create a macro file first or use a different path."; \
		exit 1; \
	fi
	@echo "Starting server on ws://127.0.0.1:8099"
	@echo "Mode: MACRO PLAYBACK"
	@echo "Macro file: examples/demo.yaml"
	@echo ""
	@echo "The server will play back the macro in a loop."
	@echo "Connect with a WebSocket client or open examples/streaming_client.html"
	@echo ""
	@echo "Press Ctrl+C to stop"
	@echo ""
	./target/release/par-term-streamer --port 8099 --theme iterm2-dark --macro-file examples/demo.yaml --macro-loop

streamer-install: streamer-build-release
	@echo "======================================================================"
	@echo "  Installing Streaming Server"
	@echo "======================================================================"
	@echo ""
	cargo install --path . --bin par-term-streamer --no-default-features --features streaming-bin --force
	@bash scripts/sign-installed-artifact.sh com.paulrobello.par-term-streamer "$(HOME)/.cargo/bin/par-term-streamer"
	@echo ""
	@echo "======================================================================"
	@echo "  Installation Complete!"
	@echo "======================================================================"
	@echo ""
	@echo "The streaming server has been installed to ~/.cargo/bin"
	@echo ""
	@echo "Run it with:"
	@echo "  par-term-streamer --help"
	@echo "  par-term-streamer --port 8099"
	@echo ""

# The mux track compiles the cfg(mux) mux_factory bridge (streamer mirrors
# par-mux panes) and fixes the binary's self-update track to the
# `par-term-streamer-mux-` release assets, so a plain-streamer install can
# never update into it (or vice versa). help/--version output is identical
# between the tracks, so the guard greps the installed binary for a string
# from the feature-gated bridge module — structurally present only in mux builds.
streamer-install-mux:
	@echo "======================================================================"
	@echo "  Installing Streaming Server (mux-enabled)"
	@echo "======================================================================"
	@echo ""
	cargo install --path . --bin par-term-streamer --no-default-features --features streaming-bin,mux --force
	@bash scripts/sign-installed-artifact.sh com.paulrobello.par-term-streamer "$(HOME)/.cargo/bin/par-term-streamer"
	@strings "$(HOME)/.cargo/bin/par-term-streamer" | grep -q "mux_factory" || { echo "ERROR: installed streamer lacks the mux bridge (plain build?)" >&2; exit 1; }
	@echo ""
	@echo "======================================================================"
	@echo "  Installation Complete!"
	@echo "======================================================================"
	@echo ""
	@echo "The mux-enabled streaming server has been installed to ~/.cargo/bin"
	@echo ""

# ============================================================================
# Web Frontend (Next.js)
# ============================================================================

# ============================================================================
# Protocol Buffers
# ============================================================================

proto-generate: proto-rust proto-typescript
	@echo ""
	@echo "======================================================================"
	@echo "  Protocol Buffers code generated successfully!"
	@echo "======================================================================"
	@echo ""
	@echo "Generated files:"
	@echo "  Rust:       src/streaming/terminal.pb.rs"
	@echo "  TypeScript: web-terminal-frontend/lib/proto/"
	@echo ""

proto-rust:
	@echo "Generating Rust protobuf code..."
	@echo "Note: This requires protoc to be installed"
	cargo build --features streaming,regenerate-proto --no-default-features
	@# Find and copy the generated file to source tree
	@GENERATED=$$(find target -name "terminal.rs" -path "*/par-term-emu-core-rust*/out/*" -newer proto/terminal.proto 2>/dev/null | head -1); \
	if [ -n "$$GENERATED" ]; then \
		cp "$$GENERATED" src/streaming/terminal.pb.rs; \
		echo "Copied generated code to src/streaming/terminal.pb.rs"; \
		cargo fmt -- src/streaming/terminal.pb.rs; \
		echo "Formatted src/streaming/terminal.pb.rs"; \
		CHECKSUM=$$(python3 -c "h=0xcbf29ce484222325;[(h:=((h^b)*0x100000001b3)&0xFFFFFFFFFFFFFFFF) for b in open('proto/terminal.proto','rb').read().replace(b'\r',b'')];print(f'{h:016x}')"); \
		sed -i '' '/^\/\/ proto-fnv1a:/d' src/streaming/terminal.pb.rs; \
		sed -i '' "1s|^|// proto-fnv1a:$$CHECKSUM\n|" src/streaming/terminal.pb.rs; \
		echo "Stamped proto checksum $$CHECKSUM (verified by ARC-020 in build.rs)"; \
	else \
		echo "Error: Could not find generated protobuf file"; \
		exit 1; \
	fi

proto-typescript: web-install
	@echo "Generating TypeScript protobuf code..."
	@mkdir -p web-terminal-frontend/lib/proto
	cd web-terminal-frontend && bun run proto:generate
	@echo "TypeScript protobuf code generated in web-terminal-frontend/lib/proto/"

proto-clean:
	@echo "Cleaning generated protobuf files..."
	rm -rf web-terminal-frontend/lib/proto
	@echo "Generated protobuf files cleaned!"

# ============================================================================
# Web Frontend (Next.js)
# ============================================================================

web-install:
	@echo "======================================================================"
	@echo "  Installing Web Frontend Dependencies"
	@echo "======================================================================"
	@echo ""
	@if [ ! -d "web-terminal-frontend" ]; then \
		echo "Error: web-terminal-frontend directory not found!"; \
		exit 1; \
	fi
	cd web-terminal-frontend && bun install
	@echo ""
	@echo "Dependencies installed successfully!"
	@echo ""

web-dev: web-install
	@echo "======================================================================"
	@echo "  Starting Web Frontend Development Server"
	@echo "======================================================================"
	@echo ""
	@echo "Dev server will start at http://localhost:3000"
	@echo "Opening browser in 3 seconds..."
	@echo ""
	@echo "Make sure the streaming server is running:"
	@echo "  make examples-streaming"
	@echo ""
	@(sleep 3 && (command -v xdg-open > /dev/null && xdg-open http://localhost:3000 || \
	              command -v open > /dev/null && open http://localhost:3000 || \
	              echo "Please open http://localhost:3000 in your browser")) &
	cd web-terminal-frontend && bun run dev

web-build: web-install
	@echo "======================================================================"
	@echo "  Building Web Frontend for Production"
	@echo "======================================================================"
	@echo ""
	cd web-terminal-frontend && bun run build
	@echo ""
	@echo "======================================================================"
	@echo "  Production build complete!"
	@echo "======================================================================"
	@echo ""
	@echo "Start the production server with:"
	@echo "  make web-start"
	@echo ""

web-build-static: web-install
	@echo "======================================================================"
	@echo "  Building Static Web Frontend for HTTP Server"
	@echo "======================================================================"
	@echo ""
	@echo "Building static export..."
	cd web-terminal-frontend && bun run build
	@echo ""
	@echo "Copying to web_term/..."
	rm -rf web_term
	mkdir -p web_term
	cp -r web-terminal-frontend/out/* web_term/
	@echo ""
	@echo "Copying external theme..."
	@if [ -f theme.css ]; then \
		cp theme.css web_term/theme.css; \
		echo "  ✓ Copied theme.css to web_term/"; \
	else \
		echo "  ℹ No external theme.css found, using default"; \
	fi
	@echo ""
	@echo "======================================================================"
	@echo "  Static build complete!"
	@echo "======================================================================"
	@echo ""
	@echo "Files copied to: web_term/"
	@echo "Theme: web_term/theme.css (edit and refresh to customize)"
	@echo ""
	@echo "Run the streaming server with HTTP support:"
	@echo "  make streamer-run-http"
	@echo ""

web-start:
	@echo "======================================================================"
	@echo "  Starting Web Frontend Production Server"
	@echo "======================================================================"
	@echo ""
	@if [ ! -d "web-terminal-frontend/.next" ]; then \
		echo "Error: Production build not found. Run 'make web-build' first."; \
		exit 1; \
	fi
	@echo "Production server will start at http://localhost:3000"
	@echo "Opening browser in 3 seconds..."
	@echo ""
	@(sleep 3 && (command -v xdg-open > /dev/null && xdg-open http://localhost:3000 || \
	              command -v open > /dev/null && open http://localhost:3000 || \
	              echo "Please open http://localhost:3000 in your browser")) &
	cd web-terminal-frontend && bun run start

web-open:
	@echo "Opening web frontend in browser..."
	@(command -v xdg-open > /dev/null && xdg-open http://localhost:3000 || \
	  command -v open > /dev/null && open http://localhost:3000 || \
	  echo "Please open http://localhost:3000 in your browser")

# Frontend unit tests for the extracted connection/protocol modules (QA-005).
test-web:
	@echo "==================================================================="
	@echo "  Running Web Frontend Tests (vitest)"
	@echo "==================================================================="
	@echo ""
	@if [ ! -d "web-terminal-frontend" ]; then \
		echo "Error: web-terminal-frontend directory not found!"; \
		exit 1; \
	fi
	@if [ ! -d "web-terminal-frontend/node_modules" ]; then \
		echo "node_modules missing - bootstrapping (bun install --frozen-lockfile)..."; \
		cd web-terminal-frontend && bun install --frozen-lockfile; \
	else \
		echo "node_modules already present - skipping install"; \
	fi
	cd web-terminal-frontend && bun run test
	@echo ""

# ENH-063: the shipped agent-state extensions' vitest wire-shape harness.
# bun install --frozen-lockfile self-bootstraps a fresh checkout or
# worktree; it is a fast no-op once node_modules matches the lockfile.
test-integrations:
	@echo "Running agent-state extension wire tests (vitest)..."
	cd crates/par-mux/integrations && bun install --frozen-lockfile
	cd crates/par-mux/integrations && bun run test
	@echo ""

web-clean:
	@echo "Cleaning web frontend build artifacts..."
	cd web-terminal-frontend && rm -rf .next out node_modules .turbo
	rm -rf web_term
	@echo "Web frontend clean complete!"

# ============================================================================
# Deployment
# ============================================================================

deploy:
	@echo "======================================================================"
	@echo "  Triggering GitHub 'Build and Deploy' workflow"
	@echo "======================================================================"
	@echo ""
	@if ! command -v gh > /dev/null; then \
		echo "Error: GitHub CLI (gh) not found. Install it from:"; \
		echo "  https://cli.github.com/"; \
		exit 1; \
	fi
	gh workflow run deployment.yml
	@echo ""
	@echo "Workflow triggered successfully!"
	@echo "Monitor progress at:"
	@echo "  https://github.com/paulrobello/par-term-emu-core-rust/actions"
	@echo ""
	@echo "Or use: gh run list --workflow=deployment.yml"
	@echo ""

# ============================================================================
# Cleanup
# ============================================================================

clean:
	@echo "Cleaning build artifacts..."
	cargo clean
	rm -rf target/
	rm -rf dist/
	rm -rf build/
	rm -rf *.egg-info
	find . -type d -name __pycache__ -exec rm -rf {} + 2>/dev/null || true
	find . -type f -name "*.pyc" -delete
	@if [ -d "web-terminal-frontend" ]; then \
		echo "Cleaning web frontend..."; \
		cd web-terminal-frontend && rm -rf .next out .turbo; \
	fi
	@echo "Clean complete!"

# ==== Grind loop (~/Repos/par-grind) ========================================
# The full grind target set, pasted from par-grind's examples/Makefile.grind.
# Targets are project-agnostic — per-project knobs (prompt, model, clean
# command, post-iter check) live in the project's .grind.local.json; every
# GRIND_* env var overrides a config key. See the par-grind README's config
# table. Pasted rather than included so `make help` output stays clean
# (include + a grep-based help target renders file-prefixed lines).
#
# Invoked via `bash` on purpose: `ps` then shows `bash …/grind.sh <repo>`,
# the command shape grind's overseer recipes and probes match on. A
# shebang-direct invocation puts the script at a different ps field and reads
# as grind GONE to them.
GRIND_SH := $(HOME)/Repos/par-grind/grind.sh

# grind-start runs the z.ai backend at effort high (2026-09-12);
# grind-start-zai keeps the zai arm's default effort (xhigh).
grind-start: ## Run the grind loop against this repo (foreground; z.ai backend, effort high)
	GRIND_BACKEND=zai GRIND_EFFORT=high bash $(GRIND_SH) "$(CURDIR)"

grind-start-anthropic: ## Run the grind loop against the Anthropic backend (foreground; model opus[1m], effort high)
	GRIND_BACKEND=anthropic GRIND_MODEL=opus[1m] GRIND_EFFORT=high bash $(GRIND_SH) "$(CURDIR)"

grind-start-zai: ## Run the grind loop against the z.ai backend (foreground; needs ZAI_API_KEY)
	GRIND_BACKEND=zai bash $(GRIND_SH) "$(CURDIR)"

grind-start-grok: ## Run the grind loop against the Grok backend (foreground; needs grok CLI login)
	GRIND_BACKEND=grok bash $(GRIND_SH) "$(CURDIR)"

grind-start-codex: ## Run the grind loop against the Codex backend (foreground; needs codex CLI login)
	GRIND_BACKEND=codex bash $(GRIND_SH) "$(CURDIR)"

# The omp arm is the only one with NO default model: OMP v18 applies
# --provider during explicit model resolution, so grind.sh derives omp's
# --provider from the exact model id (glm-5.3/glm-5.3-flash -> zai,
# gpt-5.6-terra/gpt-5.6-luna -> openai-codex, grok-4.6 -> xai-oauth).
# Refuse to launch without one rather than guess a provider.
grind-start-omp: ## Run the grind loop against the OMP backend (foreground; GRIND_MODEL required — provider derived from the exact model id)
	@test -n "$(GRIND_MODEL)" || { echo "grind-start-omp: GRIND_MODEL is required, e.g. GRIND_MODEL=glm-5.3 — the omp arm derives omp's --provider from the exact model id (glm-5.3/glm-5.3-flash->zai, gpt-5.6-terra/gpt-5.6-luna->openai-codex, grok-4.6->xai-oauth)" >&2; exit 2; }
	GRIND_BACKEND=omp GRIND_MODEL="$(GRIND_MODEL)" bash $(GRIND_SH) "$(CURDIR)"

grind-stop: ## Ask a running grind loop to stop after the current iteration
	@touch .exit-grind
	@echo "wrote .exit-grind — the loop stops after the current iteration finishes"

# .exit-grind is checked only at the top of each iteration: a stop takes
# effect once the in-flight session ends, and grind removes the file itself
# on exit — a grind-stop with nothing running just clears a stale sentinel.
# grind-start runs in the FOREGROUND (it owns the terminal); grind-stop runs
# from a second shell.

# 2*/ matches only the date-named run dirs — the latest symlink, the run.jsonl
# ledger, and stdout logs live at the root and never match. The newest 2 by
# mtime are kept (the active run is always newest, and the latest symlink's
# own target is excluded from removal as a belt-and-braces guard).
grind-clean-logs: ## Delete all but the newest 2 grind run dirs (latest symlink, run.jsonl kept)
	@latest=$$(readlink .grind-logs/latest 2>/dev/null | xargs basename 2>/dev/null); \
	old=$$(ls -dt .grind-logs/2*/ 2>/dev/null | tail -n +3 | sed 's:/$$::'); \
	[ -n "$$old" ] || { echo "grind-clean-logs: nothing to remove (<= 2 run dirs)"; exit 0; }; \
	if [ -n "$$latest" ]; then old=$$(echo "$$old" | grep -v "/$$latest$$"); fi; \
	[ -n "$$old" ] || { echo "grind-clean-logs: nothing to remove"; exit 0; }; \
	echo "$$old" | sed 's/^/  removing /'; \
	echo "$$old" | xargs rm -rf; \
	echo "grind-clean-logs: $$(ls -d .grind-logs/2*/ 2>/dev/null | wc -l | tr -d ' ') run dir(s) remain"

# --- Fuzzing (ENH-014) ---------------------------------------------------------
# cargo-fuzz targets over the untrusted-byte parsers; see CONTRIBUTING.md "Fuzzing".
# Needs nightly + cargo-fuzz (cargo install cargo-fuzz --locked).
# Not part of checkall: fuzzing is open-ended, the gate is bounded.
# -rss_limit_mb=512 (ENH-020): a memory blowup is a finding, not a laggier
# run — SEC-109's 581 MB zlib bomb sat under libFuzzer's 2 GiB default and
# was never flagged. 512 MB is well above every target's legitimate parser
# working set (spot-checked with 30 s runs per target).
FUZZ_SECONDS ?= 60

fuzz-terminal_process: ## Fuzz the whole VTE pipeline (Terminal::process)
	cargo +nightly fuzz run terminal_process -- -max_total_time=$(FUZZ_SECONDS) -rss_limit_mb=512

fuzz-sixel: ## Fuzz the Sixel state machine
	cargo +nightly fuzz run sixel -- -max_total_time=$(FUZZ_SECONDS) -rss_limit_mb=512

fuzz-kitty: ## Fuzz the Kitty graphics APC parser
	cargo +nightly fuzz run kitty -- -max_total_time=$(FUZZ_SECONDS) -rss_limit_mb=512

fuzz-apc_filter: ## Fuzz the APC pre-filter byte state machine (ENH-020)
	cargo +nightly fuzz run apc_filter -- -max_total_time=$(FUZZ_SECONDS) -rss_limit_mb=512

fuzz-tmux_control: ## Fuzz the tmux control-mode parser
	cargo +nightly fuzz run tmux_control -- -max_total_time=$(FUZZ_SECONDS) -rss_limit_mb=512

fuzz-mux_parse_command: ## Fuzz the par-mux control-line parser (ARC-121)
	cargo +nightly fuzz run mux_parse_command -- -max_total_time=$(FUZZ_SECONDS) -rss_limit_mb=512

fuzz-mux_hook_report: ## Fuzz the par-mux hook-report JSON grammar (ARC-121)
	cargo +nightly fuzz run mux_hook_report -- -max_total_time=$(FUZZ_SECONDS) -rss_limit_mb=512

fuzz-attach_input: ## Fuzz the par-mux attach stdin tokenizer (ENH-046)
	cargo +nightly fuzz run attach_input -- -max_total_time=$(FUZZ_SECONDS) -rss_limit_mb=512

fuzz-ipc_rows: ## Fuzz the par-mux reply-row parsers (ENH-060)
	cargo +nightly fuzz run ipc_rows -- -max_total_time=$(FUZZ_SECONDS) -rss_limit_mb=512

fuzz-iterm_transfer: ## Fuzz the OSC 1337 file-transfer state machine (ENH-064)
	cargo +nightly fuzz run iterm_transfer -- -max_total_time=$(FUZZ_SECONDS) -rss_limit_mb=512

fuzz-cell_border: ## Fuzz the cell border protocol parser and interned store
	cargo +nightly fuzz run cell_border -- -max_total_time=$(FUZZ_SECONDS) -rss_limit_mb=512

fuzz-all: fuzz-terminal_process fuzz-sixel fuzz-kitty fuzz-apc_filter fuzz-tmux_control fuzz-mux_parse_command fuzz-mux_hook_report fuzz-attach_input fuzz-ipc_rows fuzz-iterm_transfer fuzz-cell_border ## Run all eleven fuzz targets for FUZZ_SECONDS each (default 60)
