- **Validate published version**: Before any changes, check the currently published version on PyPI (`pip index versions par-term-emu-core-rust 2>/dev/null | head -1` or `curl -s https://pypi.org/pypi/par-term-emu-core-rust/json | jq -r .info.version`) and compare against the version in Cargo.toml/pyproject.toml/__init__.py. If the local version matches the published version, the version MUST be bumped before deploying — otherwise the deploy will publish stale code under the existing version number.
- Ensure the python bindings and streaming server are up to date
- Bump version (all 5 files: root `Cargo.toml`, `pyproject.toml`, `python/par_term_emu_core_rust/__init__.py`, `crates/par-term-emu-core/Cargo.toml`, `crates/par-mux/Cargo.toml`) — the members version in lockstep with the root; `make core-version-check` fails if any pin drifts
- Update CHANGELOG.md, docs/ and README.md (note for downstream: `par_term_emu_core_rust::mux::…` imports move to the `par-mux` crate, and `cargo install par-term-emu-core-rust --bin par-mux` is replaced by `cargo install par-mux --features mux-bin,attach`). After renaming `## [Unreleased]` to the released section: merge any duplicate Keep-a-Changelog subsections (the notes checker allows each at most once), restore an EMPTY `## [Unreleased]` heading above the new section — `mux-docs-check` in `checkall-ci` fails without it — and cite every feat/fix SHA the checker reports MISSING in the matching bullet
- Run `make release-check` (needs `git fetch --tags` first); cite any reported uncited feat/fix commits in the top CHANGELOG section, then `python3 scripts/check_release_notes.py --write` to add the compare links (re-run after restoring the `[Unreleased]` heading — it re-points the `[Unreleased]:` link at the new tag)
- Run `make pre-commit-run` (its `fix end of files` hook may auto-fix trailing newlines in new `fuzz/corpus/*.seed` files on the first run — immediately re-run, the second pass is green; commit the seed fixes)
- **Gate the Windows target before deploying**: if the release range contains any mux/PTY/cfg-gated Rust change, run `make cross-target-check` (or full `make checkall-ci`) before the push — `make checkall` compiles only the host target, and the 0.79.0 cut burned a full deploy run (42298463237) on a Windows-only `PeerCreds` method/width mismatch that only this check catches.
- Commit and push
- Run `make deploy` to trigger the release workflow — it now publishes in dependency order derive → `par-term-emu-core` → `par-mux` → root, each member step polling the crates.io index before the next publish. The `CARGO_REGISTRY_TOKEN` secret carries the needed crates.io scopes and the train has run end to end successfully (0.61.0, 2026-10-16: all 31 jobs green, verified live on both registries) — still watch the run.
- **Approve the `release` environment gate**: once the build jobs are green, the `Create GitHub Release` job (and with it the PyPI and crates.io publishes) waits for a reviewer approval in the `release` environment, so the run sits at status `waiting` indefinitely. An agent approves only with Paul's explicit go-ahead for that cut; his account is the required reviewer. Find the id, then approve, using the environment id — the API rejects the bare deployment id and the `deployment_ids` key:
  ```bash
  R=repos/paulrobello/par-term-emu-core-rust; RUN=<run id>
  gh run view $RUN --json jobs --jq '.jobs[]|select(.status=="waiting")|.name'      # expect "Create GitHub Release"
  ENV_ID=$(gh api $R/environments/release --jq .id)
  gh api -X POST "$R/actions/runs/$RUN/pending_deployments" --input - <<JSON
  {"environment_ids":[$ENV_ID],"state":"approved","comment":"<version> on <sha> approved by Paul via agent"}
  JSON
  gh run view $RUN --json jobs --jq '.jobs[]|select(.name=="Create GitHub Release")|.status'   # queued
  ```
  A second dispatch does not skip the gate: it re-runs every build and waits again.
- After deploy completes run `git pull; make install clean`, then verify both registries serve the new version before any dependent (par-term's core pin) moves: `curl -s https://pypi.org/pypi/par-term-emu-core-rust/json | jq -r .info.version` and the crates.io sparse index for `par-term-emu-core`, `par-mux` and the root crate.

$ARGUMENTS
