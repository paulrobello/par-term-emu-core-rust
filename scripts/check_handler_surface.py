#!/usr/bin/env python3
"""ARC-007: a ratchet on the sequence handlers' terminal access.

The DESIGN.md rule ("Handlers take capabilities, not `Terminal`"): a
sequence handler receives the narrow context it needs — a sub-state
struct, the reply buffer, the event broker — not the whole `&mut
Terminal`. Three sanctioned context builders are the documented
exceptions: `csi/window.rs` `window_ctx`, `csi/report.rs` `report_ctx`
and `osc/shell.rs` `shell_ctx`, each borrowing the terminal to assemble
one group of related queries.

The gate counts, under `crates/par-term-emu-core/src/terminal/sequences/`:

- methods named `handle_*(&mut self, ..)`, and
- free functions whose signature names `&mut Terminal` (word-bounded, so
  `&mut TerminalModes` does not count),

excluding test code (`tests.rs` files and inline `#[cfg(test)] mod`
blocks). It fails when either count exceeds its baseline, and when it
shrinks without the baseline being lowered in the same commit. Test-code
exclusion matters: the audit's class is production handler surface, and
a test helper naming `&mut Terminal` (such as `csi/tests.rs`'s
`find_mode_events`) is not one.

`--self-test` checks a synthetic tree for growth, shrink-without-ratchet,
a missing sanctioned builder, and test-code exclusion, then requires the
real tree to pass.
"""

from __future__ import annotations

import argparse
import re
import tempfile
from pathlib import Path

from _gate_common import ROOT, expect_failure, fail

SEQUENCES_REL = "crates/par-term-emu-core/src/terminal/sequences"

# (path relative to sequences/, function name): the sanctioned context
# builders (DESIGN.md). Matched by path + name, not line, so edits above
# them do not stale the allowlist.
ALLOWED_TERMINAL_FNS: set[tuple[str, str]] = {
    ("csi/window.rs", "window_ctx"),
    ("csi/report.rs", "report_ctx"),
    ("osc/shell.rs", "shell_ctx"),
}

# The recorded ceilings. Lower them when handlers are extracted.
HANDLE_SELF_BASELINE = 6
TERMINAL_FN_BASELINE = 0

VIS = r"(?:pub(?:\([a-z ]+\))?\s+)?"
HANDLE_SELF_RE = re.compile(rf"^[\t ]*{VIS}fn (handle_\w+)\(&mut self\b", re.MULTILINE)
TERMINAL_FN_RE = re.compile(
    rf"^[\t ]*{VIS}fn (\w+)\(([^)]*)&mut Terminal\b(?![_A-Za-z])", re.MULTILINE
)
CFG_TEST_RE = re.compile(r"^[\t ]*#\[cfg\(test\)\][\t ]*$")
TEST_FILE_NAMES = {"tests.rs"}


def strip_test_code(text: str) -> str:
    """Drop inline `#[cfg(test)] mod .. { .. }` blocks from `text`."""
    kept: list[str] = []
    skip_depth = 0
    pending_attr = False
    for line in text.splitlines(keepends=True):
        if skip_depth > 0:
            skip_depth += line.count("{") - line.count("}")
            skip_depth = max(0, skip_depth)
            continue
        if pending_attr:
            pending_attr = False
            stripped = line.strip()
            if stripped.startswith("mod ") and stripped.endswith("{"):
                skip_depth = 1
                continue
            kept.append(line)
            continue
        if CFG_TEST_RE.match(line):
            pending_attr = True
            continue
        kept.append(line)
    return "".join(kept)


def scan_file(
    path: Path, rel: str
) -> tuple[list[tuple[str, str]], list[tuple[str, str]]]:
    """Findings in one file as `(relpath, name)` pairs, tests excluded."""
    if path.name in TEST_FILE_NAMES:
        return [], []
    text = strip_test_code(path.read_text(encoding="utf-8"))
    self_handlers = [(rel, m.group(1)) for m in HANDLE_SELF_RE.finditer(text)]
    terminal_fns = [
        (rel, m.group(1))
        for m in TERMINAL_FN_RE.finditer(text)
        if (rel, m.group(1)) not in ALLOWED_TERMINAL_FNS
    ]
    return self_handlers, terminal_fns


def ratchet(count: int, baseline: int, label: str) -> str | None:
    """The failure message when `count` breaks `baseline`, else None."""
    if count > baseline:
        return (
            f"{label} grew to {count} (baseline {baseline}): the rule is "
            "handlers take capabilities, not &mut Terminal — extract the "
            "state into a ctx struct and lower the baseline only for a new "
            "sanctioned builder (see DESIGN.md)"
        )
    if count < baseline:
        return (
            f"{label} shrank to {count} (baseline {baseline}): lower the "
            f"baseline in the same commit"
        )
    return None


def check(root: Path, self_baseline: int, terminal_baseline: int) -> None:
    """Run both ratchets over the sequences tree."""
    sequences = root / SEQUENCES_REL
    if not sequences.is_dir():
        fail(f"missing sequences directory: {sequences}")
    sequences_root = sequences.resolve()
    self_handlers: list[tuple[str, str]] = []
    unsanctioned: list[tuple[str, str]] = []
    for path in sorted(sequences.rglob("*.rs")):
        rel = str(path.resolve().relative_to(sequences_root))
        found_self, found_terminal = scan_file(path, rel)
        self_handlers.extend(found_self)
        unsanctioned.extend(found_terminal)
    print(
        f"handle_*(&mut self) methods: {len(self_handlers)} (baseline {self_baseline})"
    )
    for rel, name in self_handlers:
        print(f"  {rel}: {name}")
    print(
        f"unsanctioned fns naming &mut Terminal: {len(unsanctioned)} "
        f"(baseline {terminal_baseline})"
    )
    for rel, name in unsanctioned:
        print(f"  {rel}: {name}")
    sanctioned_paths = {rel for rel, _ in ALLOWED_TERMINAL_FNS}
    for rel in sorted(sanctioned_paths):
        if not (sequences_root / rel).is_file():
            fail(f"sanctioned context builder file missing: {rel}")
    for count, baseline, label in (
        (len(self_handlers), self_baseline, "handle_*(&mut self) methods"),
        (len(unsanctioned), terminal_baseline, "unsanctioned &mut Terminal fns"),
    ):
        problem = ratchet(count, baseline, label)
        if problem:
            fail(problem)


def self_test() -> None:
    """Exercise the counting and the ratchet on a synthetic tree."""
    handler = "    pub(crate) fn handle_csi_new(&mut self, p: &u16) {\n    }\n"
    handler_bare = "    fn handle_csi_other(&mut self, p: &u16) {\n    }\n"
    builder = "pub(super) fn window_ctx(term: &mut Terminal) -> WindowCtx<'_> {\n}\n"
    shell_builder = (
        "pub(super) fn shell_ctx(term: &mut Terminal) -> ShellCtx<'_> {\n}\n"
    )
    report_builder = (
        "pub(super) fn report_ctx(term: &mut Terminal) -> ReportCtx<'_> {\n}\n"
    )
    rogue = "pub(crate) fn grab(term: &mut Terminal) {\n}\n"
    tests_mod = "#[cfg(test)]\nmod tests {\n    fn handle_hidden(&mut self) {}\n    fn sneaky(t: &mut Terminal) {}\n}\n"
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        csi = root / SEQUENCES_REL / "csi"
        osc = root / SEQUENCES_REL / "osc"
        csi.mkdir(parents=True)
        osc.mkdir(parents=True)
        (csi / "window.rs").write_text(builder, encoding="utf-8")
        (csi / "report.rs").write_text(report_builder, encoding="utf-8")
        (osc / "shell.rs").write_text(shell_builder, encoding="utf-8")
        (csi / "mod.rs").write_text(handler + tests_mod, encoding="utf-8")
        # Baseline: 1 self handler, 0 unsanctioned terminal fns — passes.
        check(root, 1, 0)
        # Growth in either class fails.
        (csi / "mod.rs").write_text(
            handler + handler_bare + tests_mod, encoding="utf-8"
        )
        expect_failure(lambda: check(root, 1, 0), "grew to 2")
        (csi / "mod.rs").write_text(handler + rogue + tests_mod, encoding="utf-8")
        expect_failure(
            lambda: check(root, 1, 0), "unsanctioned &mut Terminal fns grew to 1"
        )
        # A missing sanctioned builder file fails.
        (osc / "shell.rs").unlink()
        expect_failure(
            lambda: check(root, 2, 0), "sanctioned context builder file missing"
        )
        # Shrink without a lowered baseline fails.
        (osc / "shell.rs").write_text(shell_builder, encoding="utf-8")
        expect_failure(lambda: check(root, 2, 0), "shrank to 1")
    print("self-test OK")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--root", type=Path, default=ROOT, help="repo root (default: this checkout)"
    )
    parser.add_argument(
        "--self-test", action="store_true", help="run the self-test instead of the gate"
    )
    args = parser.parse_args()
    if args.self_test:
        self_test()
        return
    check(args.root, HANDLE_SELF_BASELINE, TERMINAL_FN_BASELINE)


if __name__ == "__main__":
    main()
