# Project Audit Report

> **Project**: par-term-emu-core-rust
> **Date**: 2026-12-04
> **Stack**: Rust (Cargo workspace: terminal core, par-mux multiplexer daemon and attach TUI, WebSocket streaming server, PyO3 bindings, C FFI), Python 3.12+ (packaging, pytest), TypeScript / Next.js (web terminal client)
> **Audited by**: Claude Code Audit System
> **Audit base**: `main` at `4ce27ce7` (version 0.95.0), clean tree, two commits ahead of `origin/main`

---

## Executive Summary

The project is in good shape: no domain produced a Critical finding, and of the 53 findings filed by the two November audits only two recur, both in documentation that no gate reads (one from an incomplete fix, one from a release-cut step that keeps being skipped). The most urgent work is operational rather than structural. The dependency-advisory gate is red at HEAD (a yanked crate, and a critical upstream advisory on a dev-only package in the frontend's lint chain) and has not run since 2026-11-09, and the release runbook contradicts the workflows it documents ahead of the next cut. The four High findings are two small and two medium fixes. The eleven Medium findings are five small, five medium and one large. The strongest positive is the self-check gate suite: surface freeze, version lockstep, stub docs, the caps table and generated-artifact freshness are all enforced, and production Rust carries no debt markers.

### Issue Count by Severity

| Severity | Architecture | Security | Code Quality | Documentation | Total |
|----------|:-----------:|:--------:|:------------:|:-------------:|:-----:|
| 🔴 Critical | 0 | 0 | 0 | 0 | **0** |
| 🟠 High | 1 | 0 | 1 | 2 | **4** |
| 🟡 Medium | 4 | 2 | 3 | 2 | **11** |
| 🔵 Low | 3 | 1 | 4 | 3 | **11** |
| **Total** | **8** | **3** | **8** | **7** | **26** |

Four findings trace back to cards that earlier audits closed, and this report states how on each one: [DOC-001](#doc-001-the-release-runbook-contradicts-itself-and-the-workflows-it-documents-recurring) and [DOC-003](#doc-003-the-architecturemd-verification-banner-is-four-releases-stale-recurring) are true recurrences, [QA-002](#qa-002-cmd_agent_prompt-is-a-second-200-line-two-loop-function-and-agent-start-has-repeated-untag-and-return-exits) extends a card closed with a condition, and [QA-003](#qa-003-arc-008-moved-one-in-tree-test-module-three-larger-ones-remain-in-the-src-tree) is a follow-up to a card with a narrower scope.

### Known work already on the board (not re-reported)

- **blocked**: "Streaming and web terminal: negotiate and render cell borders". The server side is shipped. The bundled web client has no supported xterm.js seam for below-text border strokes and outside fills. [QA-001](#qa-001-the-attach-client-keeps-a-hand-maintained-fork-of-the-cores-cell-border-export-encoder) touches the same wire format on the Rust side and should land with it.
- **watch**: "[ARC-005] Watch: mux broadcast fan-out holds one map lock across all clients in the hot path". One instance of the class filed here as [ARC-005](#arc-005-the-daemons-session-tree-is-one-global-mutex-with-about-200-hand-scoped-lock-sites).
- **watch**: "Watch: cell border protocol spec drift and adoption".

---

## 🔴 Critical Issues (Resolve Immediately)

None.

---

## 🟠 High Priority Issues

### [ARC-001] The stub-drift gate is wired to nothing, and every stub-reading gate trusts the committed file
- **Area**: Architecture
- **Location**: `Makefile:499` (`stub-drift`), `Makefile:821` (`checkall`), `Makefile:852` (`checkall-ci`), `.github/workflows/ci.yml:141`
- **Description**: `stub-drift` rebuilds, regenerates `_native.pyi` and fails on a diff, but it is a dependency of neither `checkall` nor `checkall-ci`, of no CI job and of no pre-commit hook. Every gate that reads the stub (`api-surface-check`, `stub-docs-check`, `python-features-check`, and CI's pyright run) reads the committed file. `stub-check` only imports the module.
- **Impact**: A Rust binding change merged without `make stubs` passes every gate. The surface-freeze ratchet then measures a file that may not describe the shipped wheel, which is the gate `crates/par-term-emu-core/DESIGN.md:188-195` names as the reason the freeze holds.
- **Evidence**: Measured. `grep -n "stub-drift" Makefile .github/workflows/*.yml .pre-commit-config.yaml` returns only `Makefile:10`, `Makefile:66` and `Makefile:499`. The orchestrator re-ran the grep with the same result.
- **Remedy**: Add `stub-drift` to `checkall-ci`, which already builds `dev-streaming`.
- **Not asserted**: That the committed stub is stale at HEAD. A rebuild was outside a read-only audit.
- **Effort**: S

### [DOC-001] The release runbook contradicts itself and the workflows it documents (RECURRING)
- **Area**: Documentation
- **Location**: `.github/workflows/README.md` lines 51, 90-91, 100 and 146
- **Description**: Four statements are wrong at HEAD.
  1. Lines 90-91 head the `ci.yml` section "CI (manual gate)" and say "Manual-only". The same file's table (line 11) and line 19 say CI runs on every pull request, and `ci.yml` declares `on: pull_request` plus `workflow_dispatch`.
  2. Line 146 says the `derive/Cargo.toml` entries "are not checked by the job". `ci.yml:68-72` runs `scripts/check_derive_version.py` and `scripts/check_core_version.py` inside the version-check job.
  3. Job 9 (line 51) says the crates.io publish is derive first, "then the main crate". `deployment.yml` publishes derive, `par-term-emu-core`, `par-mux`, then the root (lines 113, 133, 162, 187).
  4. The job list omits the `ios-xcframework` job, the minisign signing step and the `environment: release` approval stop on the `github-release` job.

  Line 100 also calls `claude.yml` the only other event-triggered workflow. The GitHub API reports both Claude workflows as `disabled_manually` today.
- **Impact**: A contributor reading the section rather than the table expects no CI on a pull request. A release operator expects a two-step publish, no approval stop and no signing step, and sees the run wait with no explanation.
- **Evidence**: Measured at HEAD. The orchestrator re-read lines 11, 19, 51, 90-91, 100 and 146 and the `ci.yml` trigger block.
- **Recurrence**: 2026-11-27 ARC-006 (card `01a21e31aa0b77eb8972820e0e820653`), fix incomplete. Commits `cfc8f56f` and `959fbd2b` corrected the table and the summary and left the per-workflow section as it was.
- **Root cause**: `DOC_LINK_FILES` (`Makefile:779`) covers `docs/*.md` and the top-level guides. This README sits outside every documentation gate.
- **Remedy**: Rewrite the four passages, state that the Claude workflows are disabled, and add `.github/workflows/README.md` to `DOC_LINK_FILES`.
- **Effort**: M

### [DOC-002] The quick start's streaming walkthrough produces a read-only terminal and never says so
- **Area**: Documentation
- **Location**: `QUICKSTART.md:126-176`, `docs/TROUBLESHOOTING.md:107-113`
- **Description**: Since 0.92.0 every streaming client is read-only unless the operator passes `--read-write` (`src/streaming/config.rs:498` is `default_read_only: true`, and `ws_session.rs:68` applies it with no per-client opt-out). The quick start starts the server three ways with no flag (lines 146, 164 and 175) and then says "Open browser to http://localhost:8099". `QUICKSTART.md` does not contain "read-write" or "read-only". The only "read-only" mention in `TROUBLESHOOTING.md` is about `--macro-file` (line 111). The entry titled "Keystrokes have no effect" lists three causes around `dropped_messages` and omits the default.
- **Impact**: A new user on the first-run path gets a web terminal that ignores typing. The troubleshooting entry for exactly that symptom sends them to counters instead of the flag.
- **Evidence**: Measured. The orchestrator's greps found 0 matches for read-only or read-write in `QUICKSTART.md` and 1 unrelated match in `TROUBLESHOOTING.md`.
- **Not verified**: Whether a read-only drop increments `dropped_messages`, and whether the web UI shows an indicator. A grep for `read[_-]?only` over non-test files in `web-terminal-frontend/src` found nothing, so none is inferred.
- **Remedy**: Explain at each of the three entry points that the terminal is read-only by default, and document `--read-write` as an explicit opt-in for a trusted local host, with the shared-host caveat already in `cli.rs:212-214`. Keep the read-only default in the quick-start commands. Add the read-only default as the first bullet under "Keystrokes have no effect".
- **Effort**: S

### [QA-001] The attach client keeps a hand-maintained fork of the core's cell-border export encoder
- **Area**: Code Quality
- **Location**: `crates/par-mux/src/mux/attach/render/cell_borders.rs:317` (`push_border_paint`), `:87` (`wide_pen_is_exact`), `:96` (`masked`). Core originals at `crates/par-term-emu-core/src/grid/export.rs:310` and `:280-282`.
- **Description**: `push_border_paint` is byte-identical in both files apart from the parameter name. Worse than the copy: the attach version of the wide-glyph check re-derives the terminal's print masking by hand (`wide_pen_is_exact` plus `masked` and the `BASE_DROPS`/`SPACER_SQUARES` constants), while the core exporter calls `BorderState::wide_variant_batch(pen)`. The attach comment says this mirrors "the core's own print masking, which its exporter checks the same way". That is an invariant nothing enforces.
- **Impact**: Two encoders of one DCS wire format must agree with the core parser and with each other. This area had three fixes on 2026-11-29 alone (`e8d648a0`, `8fab2778`, `258ad08a`). A change to the core's print masking silently desynchronises the attach TUI's border repaint.
- **Evidence**: Measured. parsight `duplicate_code` reports a near-duplicate group at similarity 0.9925, and the orchestrator read both bodies side by side. No test references both encoders: each is validated against the parser on its own.
- **Remedy**: Publish one `cell_borders::encode_set(set: BorderSet) -> String` in the core and call it from both sites. Replace `masked` and `wide_pen_is_exact` with a call to `wide_variant_batch`. Add a parity test that asserts both emit identical bytes for a shared fixture.
- **Effort**: S to dedupe, M with the parity test

---

## 🟡 Medium Priority Issues

### Architecture

#### [ARC-002] `MirrorLink` is a bag of 17 cells whose cross-cell invariants hold by convention
- **Location**: `src/streaming/mux_factory/mirror.rs:26-90`, `mirror.rs:550-640`, `src/streaming/mux_factory/lifecycle.rs:280-319`
- **Description**: The streamer-to-daemon mirror keeps pane, window, terminal, writer, sink, sent images, graphics attribution, status, process, cwd, session and the output fence in 13 separate `Mutex`/`RwLock`/atomic cells. A workspace retarget (`apply_workspace_target`) takes about ten locks across eight cells in sequence. Cells that must describe one pane (pane, window, status, process, cwd) are never updated under one lock. A related fragile connector: `lifecycle.rs:231` treats any `io::ErrorKind::Other` from `list-commands` as "older daemon" and silently disables cell-border reports.
- **Impact**: Input retargets at `mirror.rs:564` while viewers still show the old pane until the restore, so a keypress in that window is typed blind into the new pane. This choreography has already produced one shipped bug class, the replay fence fixed in 0.93.0.
- **Evidence**: Measured for the lock scopes. `link.set_target(target.pane, target.window.clone());` at `:564`, then `*link.output_fence.lock() = target.generation;` at `:584`. The orchestrator confirmed both lines and the error-kind sentinel at `lifecycle.rs:231`. The blind-keypress window is inferred from the ordering and was not reproduced.
- **Remedy**: Group the cells that change together on a retarget into one `Mutex<MirrorTarget { pane, window, status, process, cwd }>` and retarget under that single guard after the seed is applied. Replace the error-kind sentinel with a parsed "unknown command" reply.
- **Effort**: M

#### [ARC-003] One global admission lock is held across the daemon handshake, with no overall connect deadline
- **Location**: `src/streaming/server/sessions.rs:253-255`, `src/streaming/mux_factory/lifecycle.rs:199-262`, `src/streaming/mux_factory.rs:55`
- **Description**: `resolve_session_off_runtime` takes `session_lifecycle.lock()` and holds it across `resolve_session`, which for `MuxSessionFactory` runs five to six sequential daemon round trips. Each gets its own 10 s `MUX_REPLY_TIMEOUT`, so the worst case is about 50 to 60 s per connect.
- **Impact**: A daemon that accepts connections but stalls on replies queues every new admission behind it, including non-mux PTY sessions and reconnects. Existing sessions keep running, so the failure is "nobody can connect" rather than a crash.
- **Evidence**: Measured for the lock scope and the timeout. `spawn_blocking` at `sessions.rs:253`, the lock at `:254`, `resolve_session` at `:255`, and `MUX_REPLY_TIMEOUT` is 10 s. That a stalled daemon is a realistic state is inferred.
- **Remedy**: Give `create_session` one overall deadline (about 5 s) shared by its round trips, and narrow the lifecycle lock to the registry insert and the viewer-slot claim.
- **Effort**: S

#### [ARC-004] The ordered crates.io publish sequence exists twice and the copies have drifted
- **Location**: `.github/workflows/deployment.yml:67-200`, `.github/workflows/publish-crates.yml:20-180`
- **Description**: Both workflows hand-maintain the derive, core, par-mux, root publish order. They differ today. The standalone workflow checks the registry and polls for index propagation before publishing derive. The deployment copy publishes derive with `continue-on-error: true` and an `|| echo "already published, continuing..."` fallback.
- **Impact**: A real derive publish failure (network, token scope) on the deployment path is swallowed and surfaces later as a confusing member-publish error. Any future fix to the ordering or the polling lands in one copy.
- **Evidence**: Measured. `deployment.yml:113-114` against `publish-crates.yml:94-97`. The orchestrator confirmed both.
- **Remedy**: Make `publish-crates.yml` a reusable `workflow_call` workflow and have `deployment.yml` call it.
- **Effort**: S

#### [ARC-005] The daemon's session tree is one global mutex with about 200 hand-scoped lock sites
- **Location**: `crates/par-mux/src/mux/tree/`, `dispatch/`, `server/` (22 sites in `dispatch/panes.rs` alone)
- **Description**: `Mutex<MuxTree>` is passed by reference and each call site chooses its own scope. The code read is careful (block scopes, owned snapshots in `observe`, sleeps and process-table reads off-lock, each with a comment stating why), but nothing makes holding the lock across a slow call impossible.
- **Impact**: Correctness depends on convention at every one of about 200 sites. The open watch card on the broadcast fan-out lock is one instance of this class.
- **Evidence**: Measured. The auditor counted 193 `tree.lock()`/`state.lock()` sites in non-test daemon code. The orchestrator's grep, which excludes a slightly different set of test files, counted 202 across 25 files.
- **Remedy**: Introduce a scoped handle (`with_tree(|t| ..)`, `with_tree_mut`) so a guard cannot outlive a closure, and ratchet the raw `.lock()` count down.
- **Sequencing**: Carve `cmd_agent_start` and `cmd_agent_prompt` (QA-002) first. Both functions hold this lock and would otherwise be rewritten twice.
- **Effort**: L

### Security

#### [SEC-001] The par-mux upload staging directory is a fixed name in the shared temp dir with no owner or mode check
- **CWE/OWASP**: CWE-377, CWE-276, CWE-367. OWASP A01, A05.
- **Location**: `crates/par-mux/src/mux/uploads.rs:64-68` (`staging_dir`), `:117-123`, `:227-246` (`commit`). The counterpart it did not reuse is `crates/par-mux/src/mux/ipc.rs:1052-1091` (`ensure_owned_socket_dir`).
- **Description**: The daemon stages client uploads under `std::env::temp_dir().join("par-mux-uploads")`, a world-observable fixed name. On Linux that is `/tmp` or a shared `$TMPDIR`, world-writable and sticky. The code runs `create_dir_all`, then `let _ = set_permissions(.., 0o700)`, discarding the error, and never checks that the directory is owned by the daemon's user or is a directory and not a symlink. The module's own comment claims "0600 in a 0700 directory (same-uid only, like the control socket)". The socket path it cites does verify that fail-closed: `ipc.rs` returns `PermissionDenied` for a wrong owner (`:1069-1075`) or any group or other bits (`:1085-1087`), and `docs/SECURITY.md:1196-1203` documents that guard as the defense against the world-writable temp dir.
- **Preconditions**: A multi-user Linux host with the default shared temp dir. The attacker is any other local user. macOS and Windows resolve `temp_dir()` to a per-user directory, which removes all three scenarios there.
- **Exploit scenarios** (inferred from POSIX semantics, not reproduced):
  1. Cross-user denial of service. Whichever user's daemon creates `par-mux-uploads` first owns it `0700`. Every other user's `upload-begin` then fails with "cannot open the upload spool file" on every attempt.
  2. Content substitution. An attacker pre-creates the directory under their own ownership. The victim's chmod fails silently and uploads land in a directory the attacker controls. Spool files are `0600`, but a directory owner can rename entries, so between `commit` and the pane application opening the path by name, the attacker swaps in their own file or a symlink.
  3. Arbitrary chmod. An attacker plants a symlink at the fixed path pointing at a victim-owned directory. The daemon's `set_permissions(0o700)` follows the link and chmods that directory.
- **Evidence**: Measured for the code at `uploads.rs:66-68` and `:117-123`. The orchestrator re-read both ranges.
- **Remedy**: Stage under the per-UID directory the socket layer already maintains and reuse its directory guard: refuse a symlink or non-directory through `symlink_metadata`, require the owner to equal the current UID and mode `0700`, and fail closed with `PermissionDenied` before any upload file is created. Propagate the chmod error instead of discarding it. Add a test that pre-creates the directory with mode `0777` and asserts `upload-begin` is refused. This is a security change and needs manual review before it is committed.
- **Effort**: S

#### [SEC-002] The dependency-advisory gate is red at HEAD and nothing watches it, while releases keep cutting
- **CWE/OWASP**: CWE-1395. OWASP A06 and A08 (process gap).
- **Location**: `Cargo.lock:2514` (`pin-project-lite 0.2.18`), `deny.toml:9` (`yanked = "deny"`), `Makefile:93` and `:810` (`audit-deps`, not part of `checkall`), `.github/workflows/deps-audit.yml`, `docs/SECURITY.md:973-977`
- **Description**: Four facts, each verified by the orchestrator on 2026-12-04.
  1. Rust leg. `cargo deny check advisories` exits 1 at HEAD with `error[yanked]: detected yanked crate (try cargo update -p pin-project-lite)`. The repo's own policy check fails.
  2. Frontend leg. `bun audit` in `web-terminal-frontend` exits 1 with 3 vulnerabilities (1 critical, 2 high), all in `cross-spawn@7.0.6` through the `eslint` chain.
  3. Monitoring. The only thing that runs the gate is the weekly scheduled `deps-audit` workflow. Its last six runs are five failures (2026-10-05, 10-12, 10-26, 11-02, 11-09) and one success (10-19). The 11-09 run failed in `bun audit` (8 advisories) while `cargo deny` passed that day. The workflow is `active`, but no run has fired on the three scheduled Mondays since (11-16, 11-23, 11-30). The cause was not determined.
  4. Release path. `audit-deps` is in neither `checkall` nor `release-check`, so 0.93.0, 0.94.0 and 0.95.0 were cut with the gate red.
- **Impact**: `docs/SECURITY.md` promises that "a CVE in any linked crate surfaces there and is remediated on the normal dependency-bump train". The gate exists, but its signal reaches no one. No known-vulnerable runtime dependency is present: `cargo audit` reports 0 Rust vulnerabilities over 499 locked dependencies, the one unmaintained advisory (`unsafe-libyaml`, RUSTSEC-2024-0449) is accepted in `deny.toml:24` with a stated reason, and `cross-spawn` is a dev-only lint chain whose advisories are Windows-only command injection. The critical rating is the upstream rating for that dev-only package, not a Critical finding against the shipped terminal.
- **Evidence**: The commands and outputs above. Run log of `gh run view 42667024395 --log-failed` for the 11-09 failure.
- **Remedy**: `cargo update -p pin-project-lite` to a non-yanked release. Resolve or date-stamp an ignore for `cross-spawn`, as the Makefile already does for `braces`. Add the advisory check to `make release-check` so a cut cannot leave with a red policy check, and consider `checkall-ci`. Check why the schedule is not firing.
- **Effort**: S

### Code Quality

#### [QA-002] `cmd_agent_prompt` is a second 200-line two-loop function, and agent start has repeated untag-and-return exits
- **Location**: `crates/par-mux/src/mux/dispatch/agents.rs:467-655` (`cmd_agent_prompt`), `:223-438` (`cmd_agent_start`). `untag_undetected` is defined at `:443`.
- **Description**: `cmd_agent_prompt` is 189 lines at cyclomatic complexity 31 and no earlier card covered it. It and `cmd_agent_start` (216 lines, complexity 32) each inline sleep-poll state machines, and `cmd_agent_start` returns through several failure exits that must each remember `untag_undetected(ctx.tree, pane, kind)` first. A new exit path that forgets the untag leaves a pane permanently tagged with an agent that never started.
- **Impact**: The agent-start command is the entry point for the agent roster. Every interrupt-rule or placeholder-composer fix (five such commits since 11-27 landed in neighbouring files) has to reason about a long function with duplicated cleanup.
- **Evidence**: Measured. parsight `most_complex_functions` lists both. The orchestrator confirmed the spans against the next function start at `:661`. Its grep counts 4 calls of the exact shape `untag_undetected(ctx.tree, pane, kind)` in the file, against the auditor's 5, so the exit count is not pinned here.
- **Prior decision**: The 2026-11-27 audit filed `cmd_agent_start` as QA-006 (card `01a21e31de0072008041d23791f2700f`) and closed it "verify-only, no action per remedy (split only if growing): carve at next feature touch". That still governs `cmd_agent_start`: no commit has touched `agents.rs` since 2026-11-23, and the function is unchanged at 216 lines. The auditor rated this High as a recurrence. The orchestrator set it to Medium because the earlier decision covers the unchanged function and only the sibling and the cleanup hazard are new.
- **Remedy**: Extract `wait_for_shell_prompt`, `tag_pane`, `compose_launch_line` and `await_detection` as phase functions. Replace the repeated untag calls with one `fail(ctx, pane, kind, msg)` helper or a drop guard that untags unless disarmed. Apply the same split to `cmd_agent_prompt`.
- **Effort**: M

#### [QA-003] ARC-008 moved one in-tree test module; three larger ones remain in the `src/` tree
- **Location**: `crates/par-mux/src/mux/persist/tests.rs` (4,618 lines), `crates/par-mux/src/mux/dispatch/tests.rs` (4,031), `crates/par-mux/src/mux/command/tests.rs` (3,881). Two more sit below the moved file's size: `tree/tests.rs` (3,339) and `hooks/tests.rs` (1,946).
- **Description**: Commit `4ce27ce7` moved `server/tests.rs` (3,667 lines) to `crates/par-mux/tests/unit/server_tests.rs` via `#[path]` because it was "inflating the src tree". The same rationale applies to the three modules named above, each bigger than the file that was moved.
- **Impact**: In-tree test bulk at this size dominates file-size rankings and slows navigation of the daemon's production modules. The arbitrary line between what moved and what stayed invites the next audit to re-file it.
- **Evidence**: Measured. `wc -l` over every `tests.rs` under `crates/par-mux/src`. The orchestrator re-ran it.
- **Prior card**: 2026-11-27 ARC-008 (`01a21e31b00572cd9994a010e5c3f257`, done 3 of 3) was scoped to `server/tests.rs`, so this is a follow-up rather than an incomplete fix. Its `#[path]` recipe removes the `pub(crate)` access problem that parked the original card on 2026-11-29.
- **Remedy**: Repeat the `4ce27ce7` recipe (`#[path]` include, unchanged module path and test names) for the three files, or record in `CLAUDE.md` that in-tree `tests.rs` siblings are the project's placement rule and close the question.
- **Effort**: M

#### [QA-004] `StreamingServer::send_output` reports success while dropping terminal output under backpressure
- **Location**: `src/streaming/server/send.rs:7-16`
- **Description**: On `TrySendError::Full` the chunk is dropped, a counter is bumped, and the function returns `Ok(())`. The drop happens at the ingestion boundary (embedder to session), so the bytes are never processed by the session's terminal and never reach any client. The existing lag resync (`ws_session.rs:308`, `session.rs:723`) covers a different loss point: frames lost between the session and a slow websocket client after the session already processed them.
- **Impact**: The embedder cannot distinguish a delivered chunk from a dropped one, so it cannot slow the PTY reader. The server-side screen and every client diverge from the real PTY until something else redraws.
- **Evidence**: Measured for the code: `Ok(()) // Drop silently under backpressure`. The orchestrator read the function. How often `Full` occurs was not measured.
- **Remedy**: Return a distinct error variant or result on `Full` so the embedder can apply backpressure, or offer a blocking `send_output_blocking` for embedders whose reader thread can wait. Keep the drop-and-count behaviour as an explicit opt-in.
- **Effort**: S

### Documentation

#### [DOC-003] The ARCHITECTURE.md verification banner is four releases stale (RECURRING)
- **Location**: `docs/ARCHITECTURE.md:5`
- **Description**: The banner reads "Last verified against v0.91.0 (2026-11-27)". The tree is 0.95.0. The banner's own tolerance is to "trail the tree by a release", and `CONTRIBUTING.md:125` makes the refresh a pre-tagging step. Releases 0.92.0, 0.93.0, 0.94.0 and 0.95.0 all shipped without it, and the tree changed in that window (the `cell_borders/` module landed in 0.93.0 and the ARC-008 test moves began).
- **Impact**: The sections the banner names (crate layout, module lists, dependency lists, CI summary) carry a verification claim that stopped being true four releases ago.
- **Evidence**: Measured for the banner text and the version. Whether individual sections have drifted is inferred.
- **Recurrence**: The same banner was filed on 2026-11-17 (DOC-002) and 2026-11-27 (DOC-001) and in at least two earlier cycles (archived cards `01a1144d6d0670d09ba440dbbc7d82ad` and `01a1880ae8db73cbb76b41c169b95ae7`). The reason is a regressed process: each audit refreshes it, no release cut does, and no gate ties the banner to the version.
- **Remedy**: Re-verify and refresh to v0.95.0. To stop the recurrence, have `scripts/check_release_notes.py` (already run by `release-check`) fail when the banner trails `Cargo.toml` by more than one release.
- **Sequencing**: After the QA-003 test moves, or after that card closes, because each move changes the module lists the banner re-verifies.
- **Effort**: M for the re-verification pass, S for the gate

#### [DOC-004] Two live stale path citations, and no gate checks path-shaped references
- **Location**: `docs/MUX.md:910`, `docs/MUX_DECISIONS.md:9`, `docs/DOCUMENTATION_STYLE_GUIDE.md:197-212`, `Makefile:779-785`
- **Description**: `MUX.md:910` cites `crates/par-mux/src/mux/server/tests.rs`, which `4ce27ce7` moved to `crates/par-mux/tests/unit/server_tests.rs`. `MUX_DECISIONS.md:9` cites `crates/par-mux/src/mux/scrape.rs`, which is now the directory `scrape/`, in a file whose stated purpose is keeping "the citations resolvable from this repository". `doc-links-check` runs lychee on markdown links and anchors and does not read backticked path spans. No Makefile target, script or hook checks them. The style guide still annotates example paths with `<!-- doc-path: example -->`, a waiver for a gate that does not exist in this repo. The same marker appears in `docs/MUX.md`, `docs/REGIONAL_FLAG_LIMITATION.md`, the par-mux `SKILL.md` and several `docs/opus` plans.
- **Impact**: Small today, two citations. It will grow with the rest of the ARC-008 test moves, since each move leaves a stale citation that no gate reports.
- **Evidence**: Measured. The orchestrator confirmed both citations and the file moves. parsight `doc_links` broken mode reports both at confidence `high`.
- **Remedy**: Fix the two paths. Then either implement a path check over `DOC_LINK_FILES` or delete the waiver markers from the style guide and the docs that carry them.
- **Effort**: S for the paths, M for a gate

---

## 🔵 Low Priority / Improvements

### Architecture

#### [ARC-006] Gate leg ordering contradicts the stated fail-fast rule, and the D1 denylist is triplicated
- **Location**: `Makefile:821`, `Makefile:852`, `Makefile:627-646`, `Makefile:745`, `Makefile:867`, `.github/workflows/ci.yml:224`, `scripts/check_features.sh:74-78`
- **Description**: `checkall-ci` runs `cross-target-check` and `check-feature-combos` first. `checkall` places two `otel` legs (a `cargo check` plus a `cargo test --lib` each, on an otherwise unshared feature set) and four `cargo doc` builds ahead of `lint-check`, so a formatting slip surfaces after those builds. The D1 denylist regex `tokio|portable-pty|subtle|zeroize|prost|axum|swash` appears verbatim at `Makefile:867` and `ci.yml:224`, with the same list again as `assert_absent` calls in the script.
- **Evidence**: Measured. `checkall-ci: cross-target-check check-feature-combos checkall ...`. The orchestrator confirmed the target line.
- **Remedy**: Move `lint-check` and the version checks ahead of the otel and doc legs, move the two CI-parity legs after `checkall`, and generate the denylist from one source. The reorder must keep any lint or typecheck leg that depends on artifacts an earlier leg generates behind it.
- **Plan note**: Promoted to Phase 2 because it reorders the gate lists that ARC-001, SEC-002 and DOC-004 edit.
- **Effort**: S

#### [ARC-007] The "handlers take capabilities, not `Terminal`" rule has no gate
- **Location**: `crates/par-term-emu-core/DESIGN.md:197-234`, `crates/par-term-emu-core/src/terminal/sequences/`
- **Description**: The rule is followed today but enforced only by review. `terminal-fields-check` bounds the struct (53 fields, 38 sub-structs in `state.rs`), not handler signatures.
- **Evidence**: Measured. 6 `handle_*(&mut self)` methods, 3 sanctioned ctx builders naming `&mut Terminal` (`csi/window.rs:32`, `csi/report.rs:47`, `osc/shell.rs:19`), no other production handler taking `&mut Terminal`, and no `scripts/check_*.py` mentions `sequences`.
- **Remedy**: A baseline ratchet counting `&mut self` and `&mut Terminal` handlers under `sequences/`, with the documented exceptions allowlisted.
- **Effort**: S

#### [ARC-008] The par-mux root mixes 24 flat files with 12 themed subdirectories
- **Location**: `crates/par-mux/src/mux/mod.rs:11-59`
- **Description**: An agent-integration cluster (`agent_resume.rs`, `discovery.rs`, `plugins.rs`, `git_status.rs`, `worktree.rs`, `win_resume.rs`, `machine_config.rs`, `doctor.rs`, `host_probe.rs`, `foreground.rs`, about 7,500 lines) sits at the top level beside the daemon core, while siblings like `scrape/`, `hooks/` and `integrations/` have directories. `client.rs` (1,994 lines), `layout.rs` (1,876) and `ipc.rs` (1,650) remain the largest production files.
- **Evidence**: Measured. `wc -l` over `crates/par-mux/src/mux/` and the `mod` list.
- **Remedy**: Group the agent cluster under one directory with a `mod.rs` facade. The auditor could not find a documented size threshold, so this is not labelled a recurrence of the 2026-11-27 ARC-002.
- **Effort**: M

### Security

#### [SEC-003] The Claude workflows grant `id-token: write` and have no author gate (disabled today)
- **CWE/OWASP**: CWE-250, CWE-285. OWASP A01, A05.
- **Location**: `.github/workflows/claude.yml:4-38`, `.github/workflows/claude-code-review.yml:21-38`
- **Description**: Both workflows hand `secrets.CLAUDE_CODE_OAUTH_TOKEN` to `anthropics/claude-code-action` with `permissions: id-token: write`, which the action does not need unless it mints OIDC tokens for a cloud provider. `claude.yml` fires on `issue_comment` and `pull_request_review_comment` for any commenter whose text contains `@claude`. The job-level `if:` has no `author_association` check, so the only thing stopping a non-collaborator from spending the owner's token on attacker-authored issue text is the action's internal default, which the auditor did not verify at the pinned commit `acfe7992`.
- **Orchestrator correction**: The GitHub API reports both workflows as `disabled_manually` (2026-12-04). There is no live exposure. The finding is latent and applies before either workflow is re-enabled.
- **Evidence**: Measured. `claude.yml:15-19` holds the trigger conditions and `:25` grants `id-token: write`. No workflow in the repo uses `pull_request_target`.
- **Remedy**: Drop `id-token: write` from both jobs. Add an `author_association` condition for `OWNER`, `MEMBER` or `COLLABORATOR` to the `if:` and set `allowed_non_write_users` explicitly, so the gate is visible in the workflow rather than implied by the action.
- **Effort**: S

### Code Quality

#### [QA-005] Dead public debug hook `log_pty_write`
- **Location**: `crates/par-term-emu-core/src/debug.rs:440`
- **Description**: "Log PTY input bytes as a hex string when debug logging is enabled" has zero callers in any file type, including tests, Python stubs, headers and docs. Its sibling `log_pty_read` is called from `pty_session/reader.rs:139`. Because it is `pub`, rustc's `dead_code` lint cannot flag it, and unlike `PtySession::fire_output_callback` it carries no note about an out-of-crate caller.
- **Impact**: The documented PTY write logging never happens. An embedder enabling debug logging sees reads but no writes.
- **Evidence**: Measured. The orchestrator's repo-wide word grep returns the definition only.
- **Remedy**: Call it from the PTY write path in `pty_session/io.rs`, or deprecate it for removal at the next breaking release.
- **Effort**: S

#### [QA-006] Plugin global state uses poisoning std locks with `expect`, against the daemon's `parking_lot` convention
- **Location**: `crates/par-mux/src/mux/plugins.rs:15`, `:216`, `:258`, `:319-352`
- **Description**: `static ENGINE: OnceLock<RwLock<..>>` and `LOADED_DIR: OnceLock<Mutex<..>>` are `std::sync` locks with 11 `.lock().expect(..)` or `.write().expect(..)` sites. The `expect` messages argue the lock is held briefly (a deadlock argument), but the panic fires on poisoning. One panic while holding the plugin engine lock turns every later plugin command, on every connection, into a panic until restart. The tree lock elsewhere in the same daemon is `parking_lot` and is used with no `Result`.
- **Impact**: Double-fault only, but it makes the daemon's failure posture inconsistent across modules.
- **Evidence**: Measured. `plugins.rs:15` imports `std::sync::{Arc, Mutex, OnceLock, RwLock}` and `:216` reads `.expect("the plugin running-list lock is only held briefly")`, plus ten more sites.
- **Remedy**: Switch the two statics to `parking_lot` and drop the `expect`s.
- **Effort**: S

#### [QA-007] Fixed "settle" sleeps in the load-sensitive attach suites
- **Location**: `crates/par-mux/tests/mux_attach/render_sessions.rs:99`, `:157`, `:190`, `:226`, `:256` (31 sleeps over 19 tests). `crates/par-mux/tests/mux_daemon.rs` (34 sleeps). `crates/par-mux/tests/mux_attach/render_layout.rs` (22 sleeps).
- **Description**: These tests wait a fixed 300 to 500 ms for shells to start before attaching rather than waiting on an observable. All 19 tests in `render_sessions.rs` and all 29 in `render_layout.rs` carry `#[ignore = "load-sensitive ..."]`, so they run only in `checkall-ci`, where host load makes fixed sleeps the flake source. The deadline-bounded poll loops on `capture-pane` output in `mux_cli.rs` are the correct pattern.
- **Impact**: Timing flakes in the CI-parity gate that cost reruns and erode trust in the gate.
- **Evidence**: Measured counts per file: `render_sessions.rs` 19 tests, 19 ignored, 31 sleeps. `mux_daemon.rs` 59, 46, 34. `render_layout.rs` 29, 29, 22.
- **Remedy**: Replace each settle sleep with a deadline-bounded poll on an observable.
- **Effort**: M

#### [QA-008] `csi_dispatch_impl` inlines the active-grid selection twice
- **Location**: `crates/par-term-emu-core/src/terminal/sequences/csi/mod.rs` (the `'J' | 'K' | 'X'` arm and the `'y'` arm, lines 62-230)
- **Description**: `let grid = if self.alt_screen_active { &mut self.alt_grid } else { &mut self.grid };` appears in both arms while `self.active_grid_mut()` exists and is used in the `'{'` arm. The `'J'` arm needs the inline form to split borrows with `&mut self.graphics.graphics_store`. The `'y'` arm does not.
- **Impact**: Cosmetic. A reader has to work out why the two differ.
- **Remedy**: Use `self.active_grid_mut()` in the `'y'` arm and leave a one-line constraint comment on the `'J'` arm.
- **Effort**: S

### Documentation

#### [DOC-005] README "What's New" range note is stale
- **Location**: `README.md:51-52`
- **Description**: The note says "This section covers the releases from 0.63.0 through 0.91.0" while entries for 0.92.0 to 0.95.0 sit above it. It also sits mid-list, between the 0.88.0 and 0.87.0 entries.
- **Evidence**: Measured (README lines 37-52, orchestrator re-read lines 51-52).
- **Remedy**: Change the upper bound to 0.95.0 or drop the bound.
- **Effort**: S

#### [DOC-006] Dated documents and hardcoded versions outside any gate
- **Location**: `docs/MATURIN_BEST_PRACTICES.md:148`, `:389`, `:396`, `:479`. `QUICKSTART.md:3` and `:34`. `README.md:270`.
- **Description**: `MATURIN_BEST_PRACTICES.md` says "Rust 1.98+" three times and "Last verified: 2026-10-21 against 0.63.0", while all three manifests say `rust-version = "1.100"`. `docs/README.md` indexes it with no staleness caveat, and its banner sits at the end of the file. The QUICKSTART title names "par-term-emu", and the PyPI name is `par-term-emu-core-rust`. "Rust 1.100+" is hardcoded in `QUICKSTART.md:34` and `README.md:270`. Both match today, so this is not a recurrence of the 2026-11-27 DOC-004 (`CONTRIBUTING.md` now points at `Cargo.toml`), but these two copies are ungated.
- **Impact**: A reader of the Maturin doc sees a toolchain floor two versions old.
- **Evidence**: Measured. The orchestrator confirmed each line and the three `rust-version` values.
- **Remedy**: Refresh the Maturin doc or banner it at the top. Fix the QUICKSTART name. Point the two Rust version mentions at `Cargo.toml`.
- **Effort**: S

#### [DOC-007] `docs/SECURITY.md` still publishes the pre-`b707fda3` CSP with the Google Fonts and jsDelivr origins
- **Found by**: The Security assessment. The Documentation pass did not catch it, so it is filed here as a documentation defect.
- **Location**: `docs/SECURITY.md:1070-1085`, `src/streaming/server/http.rs:516` (doc comment)
- **Description**: The CSP constant in `src/streaming/server/http.rs` no longer lists `https://fonts.googleapis.com`, `fonts.gstatic.com` or `cdn.jsdelivr.net` (`git show b707fda3` removes them). `docs/SECURITY.md:1073-1074` still shows them in the policy block and in the prose that follows, and the doc comment at `http.rs:516` still names the three hosts as "dead font-CDN entries".
- **Impact**: A reader hardening a deployment from the doc gets a wider policy than the server actually sends.
- **Evidence**: Measured. The orchestrator's grep finds the origins in `SECURITY.md:1073-1074` and in the `http.rs:516` comment only.
- **Remedy**: Update the policy block and the prose to the CSP at HEAD and reword the comment. Run `make caps-table` if the table check covers the section.
- **Effort**: S

---

## Detailed Findings

Every High and Medium finding above was re-checked by the orchestrator at HEAD before it was written into this report. Where a check changed what an auditor reported, the finding says so. Issue descriptions live in the severity sections. This part records each domain's method, what was discarded, and the per-domain file and blocking lists the Remediation Plan is built from.

### Architecture & Design

- **Health**: Good. Key concern: the gate that ratchets the frozen Python surface reads a file nothing verifies against the built module (ARC-001).
- **Method**: parsight `survey_repository` and `get_impact` for hubs, bridges and blast radius, then 16 files read in full or in part plus 10 grep-level inspections.
- **Discarded after verification**: The headless `sim` profile pulls no crate beyond the core member's own closure (measured with a `cargo tree` diff). The mux factory's blocking handshake already runs under `spawn_blocking`.
- **Recurrence check**: None of the closed findings the auditor crossed is still present. The 2026-11-17 "no connect-time version negotiation" item is fixed (`handshake.rs`, `negotiate_version`), and so are the re-export parity gate, the `doc(hidden)` field promotions, the feature-combination gate and the packaging-by-exclusion item.
- **Cross-domain pointer, checked and not filed**: `dispatch/agents.rs:743` and `:757` run `std::process::Command::new(bin)` for mesh state. The orchestrator read `mesh_bin()` (`agents.rs:661`): the binary resolves from the daemon's own environment (`PAR_MUX_MESH_BIN`, `~/.bun/bin/par-mesh`, then `PATH`), never from client input, and arguments are passed without a shell.
- **Files Affected**:
  - `Makefile` — ARC-001, ARC-006
  - `.github/workflows/ci.yml` — ARC-001, ARC-006
  - `python/par_term_emu_core_rust/_native.pyi` — ARC-001 (the file the unwired gate would regenerate)
  - `src/streaming/mux_factory/mirror.rs` — ARC-002
  - `src/streaming/mux_factory/lifecycle.rs` — ARC-002, ARC-003
  - `src/streaming/server/sessions.rs` — ARC-003
  - `.github/workflows/deployment.yml`, `.github/workflows/publish-crates.yml` — ARC-004
  - `crates/par-mux/src/mux/tree/`, `crates/par-mux/src/mux/dispatch/` — ARC-005
  - `crates/par-term-emu-core/DESIGN.md`, `crates/par-term-emu-core/src/terminal/sequences/` — ARC-007
  - `crates/par-mux/src/mux/mod.rs` — ARC-008
  - `scripts/check_features.sh` — ARC-006
- **Blocking Notes**:
  - ARC-002 regroups the `MirrorLink` cells in `mirror.rs` and `lifecycle.rs`. Any streaming change that touches the mirror, including the cell-border negotiation at `lifecycle.rs:225-233`, must land first or rebase onto it. No such change is filed this cycle.
  - ARC-006 reorders both gate leg lists in the Makefile. A change that adds a leg must land before it or be re-applied. It is sequenced first instead (Phase 2).

### Security Assessment

- **Posture**: Good. Highest risk area: the par-mux upload staging directory bypasses the per-UID temp-directory hardening the control socket already has (SEC-001).
- **Method**: Static review of 34 files (20 in depth, 14 pattern-scanned), concentrated on the code added since the 2026-11-27 audit: the cell-border DCS parser and streaming side channel, the mux pane and scrape split, the release packaging (TCC shim, self-update) and the upload staging path. All ten workflow files were read and `Cargo.lock` went through `cargo audit` and `cargo deny`.
- **Corrections by the orchestrator**:
  - SEC-002 cited `Cargo.lock:234` for `pin-project-lite`. The entry is at `Cargo.lock:2514`.
  - The auditor left the failing CI leg unverified. The run log shows the 2026-11-09 failure was `bun audit` (8 advisories) with `cargo deny` passing that day. Both legs were then re-run at HEAD and both fail now.
  - SEC-003 targets two workflows. Both are `disabled_manually` on GitHub today, so the exposure is latent.
  - SEC-004 as reported (stale CSP in `docs/SECURITY.md`) is a documentation defect and is filed as [DOC-007](#doc-007-docssecuritymd-still-publishes-the-pre-b707fda3-csp-with-the-google-fonts-and-jsdelivr-origins).
- **Recurrence check**: No prior-audit security finding is present at HEAD. Self-update is fail-closed, OSC 7 acceptance is off by default, the input rate limit defaults on, and failed-auth logging exists.
- **Controls verified as sound**: peer-euid checks on both accept and connect through one shared `accept_connection`, streamer-to-daemon control lines using `send-keys -H` hex and `quote_upload_word`, no HTML sinks in the frontend, link opening restricted to `http(s)` with `noopener,noreferrer`, debug logging that redacts `send-keys`/`set-buffer` payloads and environment values, and a state file created `0600` at open with atomic rename.
- **Files Affected**:
  - `crates/par-mux/src/mux/uploads.rs` — SEC-001
  - `crates/par-mux/src/mux/ipc.rs` — SEC-001 (the guard to generalize, no defect)
  - `Cargo.lock`, `deny.toml`, `Makefile`, `.github/workflows/deps-audit.yml` — SEC-002
  - `.github/workflows/claude.yml`, `.github/workflows/claude-code-review.yml` — SEC-003
  - `docs/SECURITY.md` — SEC-002 (the advisory-gate claim at lines 973-977), SEC-001 if the temp-dir text changes, DOC-007
  - `src/streaming/server/http.rs` — DOC-007 (doc comment only)
- **Blocking Notes**:
  - SEC-001 touches `uploads.rs` and introduces a shared helper in `ipc.rs`. Any code-quality work on either file should run after it. None is filed this cycle.
  - SEC-002 rewrites `Cargo.lock` through `cargo update -p pin-project-lite`. Run it before any other change that touches the lockfile. None is filed this cycle.

### Code Quality

- **Health**: Good. Primary concern: the attach client carries a hand-maintained fork of the core's cell-border encoder in an area with heavy fix churn (QA-001).
- **Method**: parsight `audit_repository` (dead code, hotspots, most complex functions, duplicate code, god objects), then 34 files read in code windows or line-level checks and about 25 more grep-only.
- **Discarded after verification**: The complexity in `csi_dispatch_impl` and `pump_loop` is essential (one arm per VT final byte, a flat event loop), and its churn comes from deliberate extraction series rather than fix churn. The deadline-bounded poll loops in `mux_cli.rs` are the correct test pattern. `reflow_smaller` keeps its intrinsic complexity under the 2026-11-27 decision.
- **Recurrence check**: The earlier check-script duplication is closed by `scripts/_gate_common.py`, and the two agent-state TypeScript extensions are now rendered from one template by `scripts/gen_extensions.py` and gated by `make extensions-check`.
- **Technical debt summary**: 0 TODO, FIXME, HACK or XXX markers in production Rust. 43 `#[allow(...)]` sites in production Rust, every sampled one with a written reason. 23 production files exceed 1,500 lines (largest: `screenshot/renderer.rs` 3,276, `src/ffi.rs` 2,977, `python_bindings/common.rs` 2,950, `streaming/session.rs` 2,544), and no gate enforces a module size limit.
- **Test coverage assessment**: 45 pytest files, roughly 40 Rust test modules, 11 cargo-fuzz targets and golden wire tests for protobuf. Coverage is good by breadth. No coverage tool was run. Key untested areas: parity between the attach border encoder and the core exporter (QA-001), and what a client observes on the `send_output` `Full` path (QA-004).
- **Pointers, not filed**: parsight ranks `screenshot/renderer.rs` (3,276 production lines, 115 functions) and `attach/render/session.rs` (51 functions) as god objects, and `self_update::update_release_with_key` sits at complexity 31 on the minisign path.
- **Files Affected**:
  - `crates/par-mux/src/mux/attach/render/cell_borders.rs`, `crates/par-term-emu-core/src/grid/export.rs`, `crates/par-term-emu-core/src/cell_borders/encode.rs` — QA-001
  - `crates/par-mux/src/mux/dispatch/agents.rs` — QA-002
  - `crates/par-mux/src/mux/persist/tests.rs`, `crates/par-mux/src/mux/dispatch/tests.rs`, `crates/par-mux/src/mux/command/tests.rs` — QA-003
  - `src/streaming/server/send.rs` — QA-004
  - `crates/par-term-emu-core/src/debug.rs`, `crates/par-term-emu-core/src/pty_session/io.rs` — QA-005
  - `crates/par-mux/src/mux/plugins.rs` — QA-006
  - `crates/par-mux/tests/mux_attach/render_sessions.rs`, `crates/par-mux/tests/mux_attach/render_layout.rs`, `crates/par-mux/tests/mux_daemon.rs` — QA-007
  - `crates/par-term-emu-core/src/terminal/sequences/csi/mod.rs` — QA-008
- **Blocking Notes**:
  - QA-001 should land alongside the watch card "Watch: cell border protocol spec drift and adoption", because the wire format is still moving. Publishing the shared encoder first means later format changes touch one place.
  - QA-002 is independent of the other domains.

### Documentation Review

- **Health**: Good. Most impactful gap: the operational documents that no gate reads (backticked paths, `.github/workflows/README.md`, the first-run streaming path) hold both recurrences and both High findings.
- **Inventory**: README present (817 lines, good). API docs present (`docs/API_REFERENCE.md`, 2,661 lines, plus the stub). Architecture docs present (`docs/ARCHITECTURE.md`, `docs/MUX_DECISIONS.md`, `crates/par-term-emu-core/DESIGN.md`). Changelog present (3,131 lines, Keep-a-Changelog structure, gate-enforced by `release-check`). Contributing guide present and accurate on gates, version train and binding sync. Deployment and ops guide partial: `.github/workflows/README.md` is the release runbook and is unreliable (DOC-001), and `docs/TROUBLESHOOTING.md` misses the read-only default (DOC-002). Docstring coverage good.
- **Method**: parsight `doc_links` (broken and list modes) and `find_code` for docstring coverage, then 28 files reviewed (18 documentation files plus 10 code and config files cross-referenced).
- **Recurrence check**: `docs/README.md` is accurate (28 documentation files indexed, the opus range matches the directory), which closes the 2026-11-17 DOC-005. `CONTRIBUTING.md` now points at `Cargo.toml` for the Rust version, which closes the 2026-11-27 DOC-004.
- **Corrections by the orchestrator**: The dispatch prompt for this auditor listed a `check-doc-paths` gate among this repo's gates. The auditor verified that no such target, script or hook exists here, and DOC-004 stands. The auditor also reported 0 matches for read-only wording in `docs/TROUBLESHOOTING.md`. The orchestrator found 1, about `--macro-file` and unrelated to the default.
- **Files Affected**:
  - `.github/workflows/README.md`, `Makefile` (`DOC_LINK_FILES`) — DOC-001
  - `QUICKSTART.md`, `docs/TROUBLESHOOTING.md` — DOC-002
  - `docs/ARCHITECTURE.md` — DOC-003
  - `docs/MUX.md`, `docs/MUX_DECISIONS.md`, `docs/DOCUMENTATION_STYLE_GUIDE.md`, `Makefile` (a path gate) — DOC-004
  - `README.md` — DOC-005, DOC-006
  - `docs/MATURIN_BEST_PRACTICES.md`, `QUICKSTART.md` — DOC-006
  - `docs/SECURITY.md`, `src/streaming/server/http.rs` — DOC-007 (found by the Security assessment)
- **Blocking Notes**:
  - The ARCHITECTURE.md banner refresh (DOC-003) should run after the remaining test moves, because each move changes the module lists the banner re-verifies.
  - The two path fixes in DOC-004 can land now. A path gate should land with or before the next test moves, so later citations are caught rather than hand-fixed.

---

## Remediation Roadmap

### Immediate Actions (Before Next Deployment)

1. [SEC-002](#sec-002-the-dependency-advisory-gate-is-red-at-head-and-nothing-watches-it-while-releases-keep-cutting): turn the dependency gate green and add it to `make release-check` before the next cut. It is red on both legs and has been unwatched since 2026-11-09.
2. [DOC-001](#doc-001-the-release-runbook-contradicts-itself-and-the-workflows-it-documents-recurring): fix the release runbook before the next cut. It is the operator's guide for that cut and is wrong about the approval stop and the signing step.
3. [ARC-001](#arc-001-the-stub-drift-gate-is-wired-to-nothing-and-every-stub-reading-gate-trusts-the-committed-file): wire `stub-drift` into `checkall-ci` before the next binding change ships.
4. [DOC-002](#doc-002-the-quick-starts-streaming-walkthrough-produces-a-read-only-terminal-and-never-says-so): explain the read-only default on the first-run path.
5. [QA-001](#qa-001-the-attach-client-keeps-a-hand-maintained-fork-of-the-cores-cell-border-export-encoder): dedupe the border encoder before the wire format moves again.

### Short-term (Next 1–2 Sprints)

1. [SEC-001](#sec-001-the-par-mux-upload-staging-directory-is-a-fixed-name-in-the-shared-temp-dir-with-no-owner-or-mode-check): harden the upload staging directory with the socket layer's directory guard.
2. [ARC-003](#arc-003-one-global-admission-lock-is-held-across-the-daemon-handshake-with-no-overall-connect-deadline) and [QA-004](#qa-004-streamingserversend_output-reports-success-while-dropping-terminal-output-under-backpressure): bound the admission path and stop reporting success on a dropped chunk.
3. [ARC-004](#arc-004-the-ordered-cratesio-publish-sequence-exists-twice-and-the-copies-have-drifted): publish through one reusable workflow.
4. [QA-002](#qa-002-cmd_agent_prompt-is-a-second-200-line-two-loop-function-and-agent-start-has-repeated-untag-and-return-exits): split `cmd_agent_prompt` and give agent start one cleanup path.
5. [DOC-003](#doc-003-the-architecturemd-verification-banner-is-four-releases-stale-recurring) and [DOC-004](#doc-004-two-live-stale-path-citations-and-no-gate-checks-path-shaped-references): add the two gates that break the recurring documentation classes (banner tied to the version, path citations checked).
6. [QA-003](#qa-003-arc-008-moved-one-in-tree-test-module-three-larger-ones-remain-in-the-src-tree): settle test placement for the three largest in-tree modules.

### Long-term (Backlog)

1. [ARC-002](#arc-002-mirrorlink-is-a-bag-of-17-cells-whose-cross-cell-invariants-hold-by-convention): regroup the `MirrorLink` cells.
2. [ARC-005](#arc-005-the-daemons-session-tree-is-one-global-mutex-with-about-200-hand-scoped-lock-sites): scoped tree-lock handle and ratchet.
3. [ARC-008](#arc-008-the-par-mux-root-mixes-24-flat-files-with-12-themed-subdirectories): group the agent-integration cluster.
4. The remaining Low findings: [ARC-007](#arc-007-the-handlers-take-capabilities-not-terminal-rule-has-no-gate), [SEC-003](#sec-003-the-claude-workflows-grant-id-token-write-and-have-no-author-gate-disabled-today), [QA-005](#qa-005-dead-public-debug-hook-log_pty_write), [QA-006](#qa-006-plugin-global-state-uses-poisoning-std-locks-with-expect-against-the-daemons-parking_lot-convention), [QA-007](#qa-007-fixed-settle-sleeps-in-the-load-sensitive-attach-suites), [QA-008](#qa-008-csi_dispatch_impl-inlines-the-active-grid-selection-twice), [DOC-005](#doc-005-readme-whats-new-range-note-is-stale), [DOC-006](#doc-006-dated-documents-and-hardcoded-versions-outside-any-gate) and [DOC-007](#doc-007-docssecuritymd-still-publishes-the-pre-b707fda3-csp-with-the-google-fonts-and-jsdelivr-origins). SEC-003 applies before either disabled workflow is re-enabled.

---

## Positive Highlights

1. The workspace facade is gated, not just documented: `reexports-check`, the shrink-only `doc-hidden-check` ratchet and `core-version-check` cover the three ways the workspace split could silently break.
2. Streaming message conversions are derived (`ProtoConvert`, `PyDictConvert`), so a new message has one edit site plus a golden wire fixture.
3. The self-update chain is fail-closed end to end: HTTPS-only curl flags, a required checksum sidecar, a required minisign detached signature verified with RustCrypto, staging through `NamedTempFile` and `persist`, and extraction that rejects path traversal, links and devices and caps total bytes.
4. The streaming server is safe by default: loopback bind, non-loopback refuses without auth, read-only clients, the input rate limit on, a per-response CSP nonce, and static routes host-guarded behind `tower-http` `ServeDir`.
5. Mux IPC verifies peer euid on both accept and connect through one shared `accept_connection`, keeps the socket in a per-UID `0700` directory verified fail-closed, and uses an owner-only DACL plus a server-SID check on Windows.
6. The new cell-border DCS parser is strict and bounded: a 256-byte payload cap, `checked_mul`/`checked_add` on every decimal field, and whole-command rejection on any malformed field.
7. Rust public-item documentation is gate-enforced: `#![warn(missing_docs)]` in all three `lib.rs` files and `rustdoc-check` with `-D warnings` on four feature profiles. Python docstrings are gated by `stub-docs-check`.
8. Hygiene holds up under grep: every `uses:` in all ten workflows is pinned to a full commit SHA with no `pull_request_target`, production Rust has zero debt markers, every sampled `#[allow]` carries a written reason, and the agent-state extensions come from one template gated by `extensions-check`.

---

## Audit Confidence

| Area | Files Reviewed | Confidence |
|------|---------------|-----------|
| Architecture | 16 | Medium |
| Security | 34 | Medium |
| Code Quality | 34 | Medium |
| Documentation | 28 | High |

These counts are the auditors' own inspection counts, about 110 distinct files out of 889 indexed. All four passes were static and sample-based: no project build, test suite or CI-parity gate was run. Confidence is High only for Documentation, where the curated set was nearly complete and each claim was re-read. The three code domains are Medium: their High and Medium findings are verified at HEAD, but a six-minute static pass over a 586-file Rust workspace is not exhaustive, and SEC-001's exploit path is inferred from POSIX semantics rather than reproduced. A targeted manual review of the parser attack surface would raise the Security rating.

---

## Remediation Plan

> This section is generated by the audit and consumed directly by `/fix-audit`.
> It pre-computes phase assignments and file conflicts so the fix orchestrator
> can proceed without re-analyzing the codebase.

### Phase Assignments

#### Phase 1 — Critical Security (Sequential, Blocking)

No Critical security findings. The table is empty because none were found, not because the domain was skipped.

| ID | Title | File(s) | Severity |
|----|-------|---------|----------|

#### Phase 2 — Critical Architecture (Sequential, Blocking)

No Critical architecture findings. One Low issue is promoted here because it reorders the gate lists that three other issues edit.

| ID | Title | File(s) | Severity | Blocks |
|----|-------|---------|----------|--------|
| ARC-006 | Gate leg ordering contradicts the stated fail-fast rule, and the D1 denylist is triplicated | `Makefile`, `.github/workflows/ci.yml`, `scripts/check_features.sh` | Low | ARC-001, SEC-002, DOC-001, DOC-004 (their Makefile edits) |

#### Phase 3 — Parallel Execution

The four lanes below run by domain. Six files are edited from more than one lane. Those edits must be serialized in the order given under File Conflict Map and Blocking Relationships.

**3a — Security (remaining)**

| ID | Title | File(s) | Severity |
|----|-------|---------|----------|
| SEC-001 | The par-mux upload staging directory is a fixed name in the shared temp dir with no owner or mode check | `crates/par-mux/src/mux/uploads.rs`, `crates/par-mux/src/mux/ipc.rs` | Medium |
| SEC-002 | The dependency-advisory gate is red at HEAD and nothing watches it, while releases keep cutting | `Cargo.lock`, `web-terminal-frontend/bun.lock`, `Makefile`, `.github/workflows/deps-audit.yml`, `docs/SECURITY.md` | Medium |
| SEC-003 | The Claude workflows grant `id-token: write` and have no author gate (disabled today) | `.github/workflows/claude.yml`, `.github/workflows/claude-code-review.yml` | Low |

**3b — Architecture (remaining)**

| ID | Title | File(s) | Severity |
|----|-------|---------|----------|
| ARC-001 | The stub-drift gate is wired to nothing, and every stub-reading gate trusts the committed file | `Makefile`, `.github/workflows/ci.yml` | High |
| ARC-002 | `MirrorLink` is a bag of 17 cells whose cross-cell invariants hold by convention | `src/streaming/mux_factory/mirror.rs`, `src/streaming/mux_factory/lifecycle.rs` | Medium |
| ARC-003 | One global admission lock is held across the daemon handshake, with no overall connect deadline | `src/streaming/server/sessions.rs`, `src/streaming/mux_factory/lifecycle.rs` | Medium |
| ARC-004 | The ordered crates.io publish sequence exists twice and the copies have drifted | `.github/workflows/deployment.yml`, `.github/workflows/publish-crates.yml` | Medium |
| ARC-005 | The daemon's session tree is one global mutex with about 200 hand-scoped lock sites | `crates/par-mux/src/mux/tree/`, `crates/par-mux/src/mux/dispatch/`, `crates/par-mux/src/mux/server/` | Medium |
| ARC-007 | The "handlers take capabilities, not `Terminal`" rule has no gate | `crates/par-term-emu-core/DESIGN.md`, `crates/par-term-emu-core/src/terminal/sequences/`, `Makefile` | Low |
| ARC-008 | The par-mux root mixes 24 flat files with 12 themed subdirectories | `crates/par-mux/src/mux/mod.rs`, the agent-integration modules | Low |

**3c — Code Quality (all)**

| ID | Title | File(s) | Severity |
|----|-------|---------|----------|
| QA-001 | The attach client keeps a hand-maintained fork of the core's cell-border export encoder | `crates/par-mux/src/mux/attach/render/cell_borders.rs`, `crates/par-term-emu-core/src/grid/export.rs`, `crates/par-term-emu-core/src/cell_borders/encode.rs` | High |
| QA-002 | `cmd_agent_prompt` is a second 200-line two-loop function, and agent start has repeated untag-and-return exits | `crates/par-mux/src/mux/dispatch/agents.rs` | Medium |
| QA-003 | ARC-008 moved one in-tree test module; three larger ones remain in the `src/` tree | `crates/par-mux/src/mux/persist/tests.rs`, `crates/par-mux/src/mux/dispatch/tests.rs`, `crates/par-mux/src/mux/command/tests.rs`, their module declarations | Medium |
| QA-004 | `StreamingServer::send_output` reports success while dropping terminal output under backpressure | `src/streaming/server/send.rs` | Medium |
| QA-005 | Dead public debug hook `log_pty_write` | `crates/par-term-emu-core/src/debug.rs`, `crates/par-term-emu-core/src/pty_session/io.rs` | Low |
| QA-006 | Plugin global state uses poisoning std locks with `expect`, against the daemon's `parking_lot` convention | `crates/par-mux/src/mux/plugins.rs` | Low |
| QA-007 | Fixed "settle" sleeps in the load-sensitive attach suites | `crates/par-mux/tests/mux_attach/render_sessions.rs`, `crates/par-mux/tests/mux_attach/render_layout.rs`, `crates/par-mux/tests/mux_daemon.rs` | Low |
| QA-008 | `csi_dispatch_impl` inlines the active-grid selection twice | `crates/par-term-emu-core/src/terminal/sequences/csi/mod.rs` | Low |

**3d — Documentation (all)**

| ID | Title | File(s) | Severity |
|----|-------|---------|----------|
| DOC-001 | The release runbook contradicts itself and the workflows it documents (RECURRING) | `.github/workflows/README.md`, `Makefile` | High |
| DOC-002 | The quick start's streaming walkthrough produces a read-only terminal and never says so | `QUICKSTART.md`, `docs/TROUBLESHOOTING.md` | High |
| DOC-003 | The ARCHITECTURE.md verification banner is four releases stale (RECURRING) | `docs/ARCHITECTURE.md`, `scripts/check_release_notes.py` | Medium |
| DOC-004 | Two live stale path citations, and no gate checks path-shaped references | `docs/MUX.md`, `docs/MUX_DECISIONS.md`, `docs/DOCUMENTATION_STYLE_GUIDE.md`, `Makefile` | Medium |
| DOC-005 | README "What's New" range note is stale | `README.md` | Low |
| DOC-006 | Dated documents and hardcoded versions outside any gate | `docs/MATURIN_BEST_PRACTICES.md`, `QUICKSTART.md`, `README.md` | Low |
| DOC-007 | `docs/SECURITY.md` still publishes the pre-`b707fda3` CSP with the Google Fonts and jsDelivr origins | `docs/SECURITY.md`, `src/streaming/server/http.rs` | Low |

### File Conflict Map

Files touched by issues in more than one domain. Fix agents must read current file state before editing, because a prior agent may have already changed these.

| File | Domains | Issues | Risk |
|------|---------|--------|------|
| `Makefile` | Architecture + Security + Documentation | ARC-001, ARC-006, SEC-002, DOC-001, DOC-004 | ⚠️ Read before edit. ARC-006 reorders the gate lists first (Phase 2). After it lands, serialize the rest: ARC-001, then SEC-002, then DOC-004 and DOC-001 |
| `docs/SECURITY.md` | Security + Documentation | SEC-002, DOC-007 | ⚠️ Read before edit. SEC-002 corrects the advisory-gate claim, DOC-007 rewrites the CSP block |
| `crates/par-mux/src/mux/dispatch/agents.rs` | Architecture + Code Quality | ARC-005, QA-002 | ⚠️ QA-002 first. It carves the two functions that hold the tree lock ARC-005 then scopes |
| `crates/par-mux/src/mux/plugins.rs` | Architecture + Code Quality | ARC-008, QA-006 | ⚠️ QA-006 first. It rewrites the locks before ARC-008 relocates the file |
| `crates/par-mux/src/mux/dispatch/` module declarations | Architecture + Code Quality | ARC-005, QA-003 | ⚠️ Read before edit. QA-003 adds `#[path]` includes to the module files ARC-005 edits for lock scope |
| `docs/ARCHITECTURE.md`, `docs/MUX.md` | Documentation + Code Quality | DOC-003, DOC-004, QA-003 | ⚠️ QA-003 first. Its test moves change the module lists DOC-003 re-verifies and leave the citations DOC-004 polices |
| `QUICKSTART.md`, `README.md` | Documentation only | DOC-002, DOC-006, DOC-005 | Same lane. One agent should edit each file once |

### Blocking Relationships

Hard ordering. The left issue must finish before the right one starts.

- ARC-006 → ARC-001, SEC-002, DOC-001, DOC-004: ARC-006 reorders both gate leg lists in the Makefile. It runs first, and their Makefile edits then apply to the reordered file.
- QA-002 → ARC-005: QA-002 carves `cmd_agent_start` and `cmd_agent_prompt` in `agents.rs`. ARC-005 then replaces raw tree-lock scopes across `dispatch/`. Done the other way round, the two functions are rewritten twice.
- QA-006 → ARC-008: QA-006 replaces the std locks in `plugins.rs`. ARC-008 then moves the file into the agent-integration directory.
- QA-003 → DOC-003: DOC-003 re-verifies the module lists in `ARCHITECTURE.md`. Each test move QA-003 makes changes those lists, so the refresh must follow the moves (or the card closing as declined).

Soft ordering. Either order is safe if the later agent re-reads the file.

- ARC-004 → DOC-001: DOC-001 rewrites the runbook's publish job. It is best written once, after ARC-004 has settled the publish workflow's shape. The current four-step order does not change under ARC-004, so DOC-001 landing first leaves the runbook accurate.
- DOC-004 → QA-003: a path gate from DOC-004 should land with or before the next test moves, so new stale citations are caught rather than hand-fixed.
- SEC-002 → any lockfile change: `cargo update -p pin-project-lite` rewrites `Cargo.lock`. No other issue this cycle touches the lockfile.
- SEC-001 → any work on `uploads.rs` or `ipc.rs`: the staging path and its error handling change. No other issue this cycle touches either file.
- ARC-002 → any streaming mirror change: `mirror.rs` and `lifecycle.rs` are regrouped, including the cell-border negotiation at `lifecycle.rs:225-233`. No other issue this cycle touches them. The blocked board card "Streaming and web terminal: negotiate and render cell borders" is the next likely one.

### Dependency Diagram

```mermaid
graph TD
    P1["Phase 1: Critical Security"] --> P2["Phase 2: Architecture blockers"]
    P2 --> P3a["Phase 3a: Security"] & P3b["Phase 3b: Architecture"] & P3c["Phase 3c: Code Quality"] & P3d["Phase 3d: Documentation"]
    P3a & P3b & P3c & P3d --> P4["Phase 4: Verification"]

    ARC006["ARC-006"] -->|blocks| ARC001["ARC-001"]
    ARC006 -->|blocks| SEC002["SEC-002"]
    ARC006 -->|blocks| DOC001["DOC-001"]
    ARC006 -->|blocks| DOC004["DOC-004"]
    QA002["QA-002"] -->|blocks| ARC005["ARC-005"]
    QA006["QA-006"] -->|blocks| ARC008["ARC-008"]
    QA003["QA-003"] -->|blocks| DOC003["DOC-003"]
    ARC004["ARC-004"] -.->|soft| DOC001
    DOC004 -.->|soft| QA003
```
