# GitHub Actions Workflows

This directory contains the GitHub Actions workflows that build, test, and publish `par-term-emu-core-rust` to PyPI, crates.io, and GitHub Releases.

## Workflows at a glance

| Workflow | File | Trigger | Purpose |
|----------|------|---------|---------|
| **Build and Deploy** | `deployment.yml` | Manual (`workflow_dispatch`) | Full release: streaming + par-mux binaries + Python wheels + sdist + web frontend → GitHub Release (Sigstore) → PyPI + crates.io |
| **Release and Publish** | `release.yml` | Manual (`workflow_dispatch`) | Thin wrapper that dispatches `deployment.yml` on `main` |
| **CI** | `ci.yml` | Every pull request + pushes to `main` (version check and Linux mux tests only) + manual (`workflow_dispatch`) | Version check + multi-OS test/lint/build gate (no publish) |
| **Fuzz** | `fuzz.yml` | Manual (`workflow_dispatch`) + nightly schedule (`17 6 * * *`) | 10-min bounded libFuzzer run per target over every target in the matrix; crash artifacts uploaded on failure |
| **Dependency Audit** | `deps-audit.yml` | Weekly schedule (Mondays `23 7 * * 1`) + manual (`workflow_dispatch`) | cargo-deny advisories/sources/bans over the workspace + frontend and Python dependency audits |
| **Publish 🐍 📦 to TestPyPI** | `publish-testpypi.yml` | Manual (`workflow_dispatch`) | Build + publish to TestPyPI + verify install |
| **Publish to crates.io** | `publish-crates.yml` | Reusable (`workflow_call`, invoked by `deployment.yml`) + manual (`workflow_dispatch`) | The single copy of the ordered crates.io publish sequence; also dispatchable standalone to republish without a full release |
| **Claude Code** | `claude.yml` | Disabled (`disabled_manually`); author-gated — see below | Run a Claude Code session on GitHub that answers a `@claude` mention |
| **Claude Code Review** | `claude-code-review.yml` | Disabled (`disabled_manually`); author-gated — see below | AI review comment on the PR (quality, bugs, performance, security, test coverage) |

All release/publish workflows are **manual-dispatch only** — none of them run on push or PR. The exception is `ci.yml`, which additionally runs its cheap gates (version check, lint, FFI drift) and single-OS test/mux legs on every pull request; the full OS matrix, Windows mux, wheels, feature matrix, and xcframework stay manual. The everyday quality gate is the local pre-commit setup (`make pre-commit-run`, also enforced on commit); the release workflows are run on demand.

## The release process (`deployment.yml`)

`deployment.yml` is the canonical release workflow. It is what `make deploy` triggers (and what `release.yml` dispatches). It runs the whole pipeline end-to-end:

```
version-check ──┬─► rust-tests                 (3 release-gate suites)
                ├─► build-streaming-binaries  (5 targets)
                ├─► build-mux-binaries       (par-mux, 5 targets, native where possible)
                ├─► linux    (x86_64 + aarch64 × py 3.12/3.13/3.14)
                ├─► macos    (x86_64 + universal2 × py 3.12/3.13/3.14)
                ├─► windows  (x86_64 × py 3.12/3.13/3.14)
                ├─► sdist
                ├─► ios-xcframework          (TerminalCore.xcframework artifact)
                └─► package-web-frontend
                              │
                              ▼
                       github-release  ──► publish        (PyPI)
                              │        └─► publish-crates (crates.io)
                              ▼
                  GitHub Release v$VERSION
```

`github-release` names `rust-tests` in its `needs` list, so a red test keeps it and both publish jobs from starting. `scripts/check_release_gate_wiring.py` pins that and `version-check` runs it before any build.

**Jobs (11):**

1. **Verify Version Consistency** — asserts `Cargo.toml`, `pyproject.toml`, and `__init__.py` agree on the version; exports it for downstream jobs. Then checks **PyPI project storage**: PyPI caps a project at 10 GiB across every file and enforces the cap per uploaded file, so an over-cap release publishes partially (0.98.0 stored 4 of its 16 files). `scripts/check_pypi_quota.py` estimates the release from the newest releases already on PyPI and fails this job, which every build needs, before the release gate asks for an approval or any registry publishes. The cap is the `PYPI_PROJECT_LIMIT_GB` repository variable (default `10`, read as GiB). Last it checks **release gate wiring** with `scripts/check_release_gate_wiring.py`: `github-release` has to need `rust-tests`, both publish jobs have to need `github-release`, and `rust-tests` has to run the suites `publish-crates.yml` gates on. It also runs the version-train gates (`check_derive_version.py`, `check_core_version.py`, `check_package_exclude.py`), which `ci.yml` runs only on pull requests and which a push straight to main would otherwise skip, and `check_published_crates.py`, which packages every workspace member without building and compares the files with the crate of the same version on crates.io. A member that is already published at its version but packages differently is STALE: the publish steps skip a version that exists, so it would stay stale on crates.io. Bump it first (a root `[workspace.dependencies]` change alters both members' manifests with no file change under `crates/`).
2. **Rust tests (release gate)** — runs the three suites the crates.io publish gates on (`cargo test --locked --lib --no-default-features`, `cargo test --locked -p par-term-emu-core --lib --no-default-features`, `cargo test --locked -p par-mux --lib --no-default-features --features mux`) on the release commit. At the 0.100.0 cut these ran only inside the crates.io job, which needs `Create GitHub Release`, so one timing-dependent test failed the cut after the GitHub Release and PyPI had already landed.
3. **Build streaming binary** (matrix, 5 targets) — builds the standalone `par-term-streamer` server binary for Linux x86_64/aarch64, macOS x86_64/aarch64, and Windows x86_64 (`--no-default-features --features streaming-bin`). Linux ARM64 cross-compiles with `gcc-aarch64-linux-gnu`; Unix binaries are stripped.
4. **Build par-mux binary** (matrix, 5 targets) — builds the standalone `par-mux` daemon (`--no-default-features --features rust-only,mux-bin,attach`, no Python) and packages `par-mux-v$VERSION-<target>.tar.gz`/`.zip` archives plus per-target sha256 files via `scripts/package_mux_release.py`. Linux x86_64/ARM64 build **natively** (ARM64 on `ubuntu-24.04-arm`, no cross linker); macOS ARM64 is native, macOS x86_64 cross-compiles from the ARM runner; Windows x86_64 is native. Native targets are smoke-tested (`--version`/`--help`); the macOS x86_64 cross build is never executed (Rosetta is not assumed). The release job merges the per-target checksum files into `par-mux-v$VERSION-SHA256SUMS.txt`.
5. **linux / macos / windows** (matrix × Python 3.12/3.13/3.14) — builds wheels via `PyO3/maturin-action`. Linux ARM64 uses QEMU. x86_64 runners also install the wheel and run `pytest` (PTY/ioctl tests are ignored; Windows uses `-k "not pty"`). macOS builds both x86_64 and universal2 wheels.
6. **Build source distribution** — `maturin sdist`.
7. **Package web terminal frontend** — archives the committed `web_term/` directory into `par-term-web-frontend-v$VERSION.tar.gz` and `.zip`.
8. **Build iOS xcframework** — `make xcframework` on macOS (targets `aarch64-apple-ios` + `aarch64-apple-ios-sim`), asserts `Cargo.lock` is current first, zips `TerminalCore.xcframework`, and uploads it as the `ios-xcframework` artifact (1-day retention). The release job downloads it and attaches it to the release.
9. **Create GitHub Release** — needs `rust-tests` and the eight build jobs, so it cannot start on a red test. Carries `environment: release`, so the run **waits for owner approval** at this job before it starts; the pause is the expected approval stop, not a hang. Downloads the xcframework artifact. **minisign-signs** the streaming binaries, par-mux archives, and web-frontend archives with `MINISIGN_SECRET_KEY` (the verifier pins public key `7D5A457F1AB85B55`); the wheels + sdist ride **Sigstore** signing instead. Creates release `v$VERSION` (`--generate-notes --latest`) and uploads everything.
10. **Publish to PyPI** — re-checks project storage with the exact sizes of the downloaded artifacts, so an over-cap release stops before the first upload; then trusted publishing (OIDC), `skip-existing`, environment `pypi`.
11. **Publish to crates.io** — the ordered four-step publish: the `par-term-emu-derive` sub-crate **first** (crates.io strips `path` deps, so the sub-crate must exist on the registry before dependents can resolve it), then the `par-term-emu-core` member, then the `par-mux` member (each followed by an index-propagation wait), then the root crate with `--no-verify` (the PyO3 cdylib can't link libpython standalone at publish time; it is verified via `make dev` + the test suite). Publish failures fail the job — no `continue-on-error` fallback. This job **is the reusable workflow** `.github/workflows/publish-crates.yml` (`workflow_call`), invoked by `deployment.yml`; ARC-004 made it the single copy of the ordering after the deployment copy drifted from it. Before the first publish the workflow reruns the version-train and packaged-form gates (a standalone dispatch skips `deployment.yml`'s `version-check`). After the par-mux publish and its index wait, `scripts/check_publish_graph.py` type-checks a scratch consumer whose only local crate is the packaged root (features `streaming`, `mux`, `serde`, Python off), so the members resolve from the registry: a pin on a version crates.io lacks fails here, before the root's `--no-verify` publish. Uses `CARGO_REGISTRY_TOKEN`.

**Workflow permissions:** `contents: write` (create release + upload assets), `id-token: write` (PyPI trusted publishing + Sigstore signing).

### Platform & Python coverage

| Platform | Architecture | Python | Built | Tested |
|----------|--------------|--------|-------|--------|
| Linux | x86_64 | 3.12, 3.13, 3.14 | ✅ | ✅ pytest (PTY/ioctl tests ignored) |
| Linux | aarch64 | 3.12, 3.13, 3.14 | ✅ (QEMU cross-compile) | ⚠️ build only |
| macOS | x86_64 | 3.12, 3.13, 3.14 | ✅ | ✅ pytest (PTY/ioctl tests ignored) |
| macOS | universal2 (Intel + Apple Silicon) | 3.12, 3.13, 3.14 | ✅ | ✅ (on x86_64 runner) |
| Windows | x86_64 | 3.12, 3.13, 3.14 | ✅ | ✅ pytest (`-k "not pty"`) |
| Streaming binary | linux x86_64/aarch64, macos x86_64/aarch64, windows x86_64 | — | ✅ | ⚠️ build only |
| par-mux binary | linux x86_64/aarch64 (native), macos x86_64 (cross) / aarch64 (native), windows x86_64 (native) | — | ✅ | ⚠️ smoke (`--version`/`--help`) on native targets |

## Triggering & verifying a release

Trigger the release workflow (any of these are equivalent — `release.yml` just dispatches `deployment.yml`):

```bash
make deploy            # runs: gh workflow run deployment.yml
gh workflow run deployment.yml
gh workflow run release.yml
```

Watch the run to green, then confirm each registry actually shows the new version (a green workflow is not the same as a published artifact):

```bash
gh run watch <run-id> --exit-status
curl -s https://pypi.org/pypi/par-term-emu-core-rust/json | jq -r .info.version
curl -s -H "User-Agent: release-check/1.0" https://crates.io/api/v1/crates/par-term-emu-core-rust | jq -r .crate.max_stable_version
gh release view v$VERSION --repo paulrobello/par-term-emu-core-rust
```

> **crates.io API gotcha:** anonymous `curl` to `crates.io/api/v1/...` is rejected with a data-access-policy error and returns empty/null. Always pass a `User-Agent` header when querying it.

## Other workflows

### `ci.yml` — CI
Runs on every pull request and on demand (`workflow_dispatch`, with an `os-scope` input that narrows the test/mux matrices; wheels, the feature matrix, and the xcframework run only on a full `all` dispatch). A push to `main` runs only Version Check and the Linux mux job. That job uses the self-hosted runner only for pushes to and dispatches on the protected `main`; pull requests and other branches use GitHub-hosted runners. Pull requests run the cheap gates — the version check, a **lint** job (`cargo fmt --check`, `cargo clippy --all-targets --features python,streaming`, `ruff format --check`, `ruff check`, `pyright`), the `make checkall` FFI drift gates (**ffi-drift**: `make ffi-header-check ffi-surface-check` with cbindgen pinned to the version that generated `include/terminal_core.h`), **web-term-drift**, and single-OS **test**/**mux-test**/**integrations-test** legs; the full test matrix (ubuntu/macos/windows × Python 3.12/3.13/3.14), the **build** job (maturin wheel on each OS), the **features** matrix, and the **xcframework** job (`make xcframework` on macOS, no upload; release artifacts still come from `deployment.yml`) run on a full dispatch. The version-check job asserts `Cargo.toml`, `pyproject.toml`, and `__init__.py` agree and then runs the derive spec check (`scripts/check_derive_version.py`), the core lockstep check (`scripts/check_core_version.py`) and the release gate wiring check (`scripts/check_release_gate_wiring.py`, with its mutation self-test) **inside the same job**. No publishing. Use it for an on-demand full multi-OS gate independent of local pre-commit.

### `publish-testpypi.yml` — TestPyPI
Manual-only. Builds wheels for 5 platforms (Linux x86_64/aarch64, macOS x86_64/universal2, Windows) on **Python 3.14 only**, plus an sdist, publishes to TestPyPI via trusted publishing (environment `testpypi`), then verifies installation by importing `Terminal`/`PtyTerminal` and checking `__version__`.

### `publish-crates.yml` — standalone crates.io publish
Manual-only, with a `skip_tests` input. Checks whether the version already exists on crates.io (`cargo search`); if not, runs tests, dry-runs, then publishes with `CARGO_REGISTRY_TOKEN`. Idempotent — use it to republish or repair a crates.io release without rebuilding the Python wheels or cutting a new GitHub release.

### `claude.yml` — Claude Code on mentions (disabled)
Both Claude workflows are **disabled** (`disabled_manually` per the GitHub API); nothing below runs today. When re-enabled, `claude.yml` fires when an issue comment, PR review comment, PR review, or new issue contains `@claude` and starts a Claude Code session (via `anthropics/claude-code-action`) authenticated with `CLAUDE_CODE_OAUTH_TOKEN`, which reads the mention and responds; it can also read CI results on PRs (`actions: read`). The job is **author-gated** (SEC-003): the `if:` requires the commenter's `author_association` to be `OWNER`, `MEMBER`, or `COLLABORATOR`, the action runs with `allowed_non_write_users: 'none'`, and the job grants no `id-token: write`. Keep those gates in place when re-enabling.

### `claude-code-review.yml` — AI review on PRs (disabled)
Disabled like `claude.yml`. When enabled it runs on every PR open/update **by a trusted author** — the same SEC-003 gate: the job's `if:` requires `author_association` `OWNER`/`MEMBER`/`COLLABORATOR`, the action runs with `allowed_non_write_users: 'none'`, and no `id-token: write`. Claude reviews the diff for code quality, bugs, performance, security, and test coverage — using the repository's CLAUDE.md for conventions — and posts the review as a PR comment via `gh pr comment` (tool access restricted to read-only `gh` commands). Authenticated with `CLAUDE_CODE_OAUTH_TOKEN`.

## Required secrets

| Secret | Used by | Purpose |
|--------|---------|---------|
| `DISCORD_WEBHOOK` | all publishing jobs | Success notifications (`continue-on-error: true`, so a bad webhook never fails a release) |
| `CARGO_REGISTRY_TOKEN` | `publish-crates.yml` (invoked by `deployment.yml`) and standalone `publish-crates.yml` dispatches | crates.io publish |
| `MINISIGN_SECRET_KEY` | `github-release` job in `deployment.yml`, held by the `release` environment | minisign-signs the streaming binaries, par-mux archives, and web-frontend archives (verifier pins public key `7D5A457F1AB85B55`) |
| `CLAUDE_CODE_OAUTH_TOKEN` | `claude.yml`, `claude-code-review.yml` | Claude Code OAuth token for `anthropics/claude-code-action` |

PyPI and TestPyPI use **trusted publishing (OIDC)** — no API-token secret is required, but the trusted publisher must be registered on each registry (see below).

**Repository variables (optional):** `PYPI_PROJECT_LIMIT_GB` is the PyPI project storage cap the release preflight assumes, in GiB (default `10`, PyPI's own default for a project without an organization). Set it only when PyPI raises the project's limit.

## Trusted-publishing setup

Register an OpenID Connect publisher on **PyPI** (https://pypi.org/manage/account/publishing/) and **TestPyPI** (https://test.pypi.org/manage/account/publishing/):

| Field | PyPI | TestPyPI |
|-------|------|----------|
| PyPI project name | `par-term-emu-core-rust` | `par-term-emu-core-rust` |
| Owner | `paulrobello` | `paulrobello` |
| Repository name | `par-term-emu-core-rust` | `par-term-emu-core-rust` |
| Workflow name | `deployment.yml` | `publish-testpypi.yml` |
| Environment name | `pypi` | `testpypi` |

crates.io uses a token (`CARGO_REGISTRY_TOKEN`) rather than OIDC.

## Workflow permissions

| Workflow | Permissions | Why |
|----------|-------------|-----|
| `deployment.yml` | `contents: write`, `id-token: write` | Create release + upload assets; PyPI trusted publish + Sigstore signing |
| `release.yml` | `actions: write` | Dispatch `deployment.yml` |
| `ci.yml` | `contents: read` | Checkout only |
| `publish-testpypi.yml` | `contents: read` (publish job adds `id-token: write`) | Checkout; TestPyPI trusted publish |
| `publish-crates.yml` | `contents: read` | Checkout only |
| `claude.yml` | `contents`, `pull-requests`, `issues`, `actions`: read — no `id-token` (SEC-003) | Read the repo/PR/issue + CI results; author-gated at the job `if:` |
| `claude-code-review.yml` | `contents`, `pull-requests`, `issues`: read — no `id-token` (SEC-003) | Read the PR; author-gated at the job `if:` |

## Troubleshooting

- **Discord notification not sent** — verify the `DISCORD_WEBHOOK` secret. Notifications use `continue-on-error: true`, so they never fail the workflow.
- **The run waits at Create GitHub Release** — that job carries `environment: release`, which requires owner approval; approve (or reject) the deployment in the GitHub UI. The pause is the approval stop, not a hang.
- **minisign signatures missing or verify fails** — the `MINISIGN_SECRET_KEY` secret lives in the `release` environment (not repo-level); verifiers pin public key `7D5A457F1AB85B55`.
- **PyPI publish fails** — confirm the trusted publisher is configured (workflow filename and environment name must match exactly), the version doesn't already exist on PyPI, and the `publish` job has `id-token: write`.
- **crates.io publish fails** — confirm `CARGO_REGISTRY_TOKEN` is set and valid. The `par-term-emu-derive` sub-crate publishes first, and a publish failure fails the job (no `continue-on-error` fallback), so check the job logs for the failing step.
- **Version check fails** — `Cargo.toml`, `pyproject.toml`, and `__init__.py` must agree. CI's version-check job additionally runs the derive spec check (`scripts/check_derive_version.py`) and the core lockstep check (`scripts/check_core_version.py`) inside the same job; the release workflow's version-check job does not run those two scripts, so keep the derive entries in sync with `make set-version`.
- **Packaged-form check fails (`check_published_crates.py`)** — the report names each STALE member and the files that differ (for `Cargo.toml`, the changed dependency lines). Bump that member's version (`make set-version VERSION=X.Y.Z` moves the whole train; the derive crate versions in `derive/Cargo.toml`), then rerun. Exit 2 means cargo or the network failed, which is never read as NEW. `make check-published` runs it locally; it fails whenever a member's source moved since its published version, so it is not part of `make checkall`.
- **Registry graph check fails (`check_publish_graph.py`)** — the consumer of the packaged root could not resolve or type-check against crates.io: a `=X.Y.Z` pin names a version that was never published, the lockfile holds two versions of a workspace crate, or `cargo check` failed. `make check-publish-graph` runs it locally; add `--patch-missing` before the members are published.
- **Release gate wiring check fails** — `scripts/check_release_gate_wiring.py` reports which wiring broke: `github-release` has to name `rust-tests` in its `needs` list (it was a leaf job from `8055b9c2` until the list was edited: the test ran in parallel and happened to finish first, which is not a dependency), `publish` and `publish-crates` have to name `github-release`, `rust-tests` has to run the suites `publish-crates.yml` gates on, and a `needs` list has to stay on one line for the check to read it.
- **`macos-latest` deprecation annotation** — informational only (the label migrates to macOS 26); it does not fail the run.

## Resources

- [PyPI Trusted Publishing](https://docs.pypi.org/trusted-publishers/)
- [Sigstore](https://www.sigstore.dev/)
- [Maturin Action](https://github.com/PyO3/maturin-action)
- [crates.io data-access policy](https://crates.io/data-access) (User-Agent requirement)
