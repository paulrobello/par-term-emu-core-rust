#!/usr/bin/env python3
"""DOC-004 — repository-path citation gate for the documentation set.

`doc-links-check` (lychee) resolves markdown links and anchors but never reads
backticked path spans, so a documented file that moves leaves a stale
backticked citation no gate reports. This gate closes that gap: every
backticked span in the documentation set that is shaped like a repository
path and rooted at a real top-level entry must resolve to an existing file
or directory, or the gate fails.

What it scans: the `DOC_LINK_FILES` file set declared in the Makefile (the
script parses the same line so the two gates share one source of truth),
minus `CHANGELOG.md`. The changelog is excluded because its path citations
are the tree as of each historical release — append-only history that must
not be rewritten to satisfy a linter.

What a candidate span is:
  - a single-line inline-code span (`` `...` ``), no whitespace inside,
  - characters limited to word chars, dots, slashes, plus, hyphen (so URLs,
    globs, brace lists, file:line cites, and ``$VERSION`` placeholders are
    out of scope by construction),
  - contains a slash, and
  - its first segment exists at the repository root, which anchors the span
    as a root-relative citation (``r/g/b`` prose, crate-relative shorthand
    like ``command/tests.rs``, and absolute paths outside the tree are
    skipped; they cannot be resolved unambiguously).

Waivers: a line carrying the style guide's ``<!-- doc-path: example -->``
marker is skipped — the marker marks a path the document cites as
deliberately nonexistent (fabricated examples per
docs/DOCUMENTATION_STYLE_GUIDE.md, historical from-paths in migration
records), so the marker is the documented way to keep such a citation.

Fails closed: an unreadable documentation file is reported as a violation,
not skipped silently.
"""

from __future__ import annotations

import argparse
import os
import re
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

MAKEFILE_DOC_LINK_LINE = re.compile(r"^DOC_LINK_FILES\s*:?=\s*(.+)$", re.MULTILINE)
INLINE_SPAN = re.compile(r"`([^`\n]+)`")
PATHISH = re.compile(r"^[.\w][\w./+-]*$")
WAIVER_MARKER = "doc-path: example"
HISTORY_EXCLUDES = {"CHANGELOG.md"}
BUILD_OUTPUT_DIRS = {"target", "node_modules", "dist", ".venv"}


def doc_files(root: Path) -> list[Path]:
    """Resolve DOC_LINK_FILES (from the Makefile) minus the history excludes."""
    makefile = (root / "Makefile").read_text(encoding="utf-8")
    match = MAKEFILE_DOC_LINK_LINE.search(makefile)
    if not match:
        raise SystemExit("ERROR: Makefile has no DOC_LINK_FILES declaration")
    patterns = match.group(1).split()
    files: list[Path] = []
    for pattern in patterns:
        expanded = sorted(root.glob(pattern))
        if not expanded:
            raise SystemExit(
                f"ERROR: DOC_LINK_FILES pattern {pattern!r} matched no files"
            )
        for file in expanded:
            if file.name not in HISTORY_EXCLUDES:
                files.append(file)
    return files


def extract_violations(root: Path, files: list[Path]) -> list[str]:
    """Return file:line strings for backticked repo paths that do not exist."""
    violations: list[str] = []
    for path in files:
        try:
            text = path.read_text(encoding="utf-8")
        except OSError as exc:
            violations.append(f"{path}: unreadable: {exc}")
            continue
        for lineno, line in enumerate(text.splitlines(), start=1):
            if WAIVER_MARKER in line:
                continue
            for span in INLINE_SPAN.findall(line):
                if not PATHISH.match(span) or "/" not in span:
                    continue
                first = span.split("/", 1)[0]
                if first in (".", ".."):
                    continue  # outside-the-tree references; unresolvable from a worktree
                if first in BUILD_OUTPUT_DIRS:
                    continue  # cargo/node build dirs exist only where a build has run
                if not os.path.lexists(root / first):
                    continue
                candidate = span.rstrip("/")
                if not os.path.lexists(root / candidate):
                    violations.append(f"{path}: line {lineno}: `{span}`")
    return violations


def self_test() -> None:
    """Prove pass, fail, waiver, and out-of-scope behavior on a temp tree."""
    root = Path(tempfile.mkdtemp())
    (root / "crates" / "par-mux" / "src" / "mux").mkdir(parents=True)
    (root / "docs").mkdir()
    (root / "Makefile").write_text("DOC_LINK_FILES := docs/*.md\n", encoding="utf-8")
    server = root / "crates/par-mux/src/mux/server_tests.rs"
    server.write_text("test", encoding="utf-8")

    a = root / "docs" / "a.md"
    a.write_text(
        "Real: `crates/par-mux/src/mux/server_tests.rs`.\n"
        "Stale: `crates/par-mux/src/mux/server/tests.rs`.\n"
        "Waived: `docs/nope.md` <!-- doc-path: example -->\n"
        "Prose: `r/g/b` and `--features mux-bin`.\n",
        encoding="utf-8",
    )
    got = extract_violations(root, doc_files(root))
    want = [f"{a}: line 2: `crates/par-mux/src/mux/server/tests.rs`"]
    if got != want:
        sys.exit(f"self-test FAILED case A: expected exactly one violation, got {got}")

    # Later docs must add nothing: shorthand, prose spans, waivers stay out.
    b = root / "docs" / "b.md"
    b.write_text("Shorthand `command/tests.rs` skipped.\n", encoding="utf-8")
    (root / "docs" / "c.md").write_text(
        "Dir: `crates/par-mux/src/mux/` ok and prose `https://x/y` skipped.\n",
        encoding="utf-8",
    )
    got = extract_violations(root, doc_files(root))
    if got != want:
        sys.exit(f"self-test FAILED case B: only the case-A violation, got {got}")

    c = root / "docs" / "c.md"
    c.write_text(
        "Dir: `crates/par-mux/src/mux/` ok and missing `crates/nope/`.\n",
        encoding="utf-8",
    )
    got = extract_violations(root, doc_files(root))
    if len(got) != 2 or "crates/nope/" not in got[1]:
        sys.exit(f"self-test FAILED case C: expected the missing dir added, got {got}")

    d = root / "docs" / "CHANGELOG.md"
    d.write_text("Historical: `crates/gone.rs`\n", encoding="utf-8")
    got = extract_violations(root, doc_files(root))
    expected = want + [f"{c}: line 1: `crates/nope/`"]
    if got != expected:
        sys.exit(f"self-test FAILED case D: CHANGELOG must be excluded, got {got}")

    print("check_doc_paths self-test: OK")


def main() -> None:
    parser = argparse.ArgumentParser(description="DOC-004 doc path-citation gate")
    parser.add_argument(
        "--self-test", action="store_true", help="run the gate's own regression cases"
    )
    args = parser.parse_args()
    if args.self_test:
        self_test()
        return
    problems = extract_violations(ROOT, doc_files(ROOT))
    if problems:
        for problem in problems:
            print(f"ERROR: {problem}", file=sys.stderr)
        sys.exit(1)
    print(f"doc path citations OK ({len(doc_files(ROOT))} files scanned)")


if __name__ == "__main__":
    main()
