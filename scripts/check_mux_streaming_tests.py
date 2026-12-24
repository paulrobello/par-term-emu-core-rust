#!/usr/bin/env python3
"""Mux-backed streaming test list parity: Makefile vs ci.yml.

The Makefile's ``MUX_STREAMING_TESTS`` and the module filters on ci.yml's
mux-backed streaming step name the same src/streaming modules. A module
missing from one side is never run there, and nothing reports it.

Fails closed: each side must hold exactly one list, and neither may be
empty. ``--self-test`` injects each drift and requires a failure naming it,
then requires the real files to pass.
"""

from __future__ import annotations

import argparse
import re

from _gate_common import ROOT, expect_failure, fail

MAKEFILE = "Makefile"
WORKFLOW = ".github/workflows/ci.yml"
MAKE_RE = re.compile(r"^MUX_STREAMING_TESTS\s*:?=(.*)$", re.MULTILINE)
CI_RE = re.compile(
    r"^\s*(?:run:\s*)?cargo nextest run .*--features rust-only,streaming,mux,serde\b(.*)$",
    re.MULTILINE,
)


def modules(name: str, text: str, pattern: re.Pattern[str]) -> set[str]:
    """The `streaming::` filters of the single line `pattern` matches."""
    lines = pattern.findall(text)
    if len(lines) != 1:
        fail(f"{name}: expected one mux-backed streaming test list, found {len(lines)}")
    found = {word for word in lines[0].split() if word.startswith("streaming::")}
    if not found:
        fail(f"{name}: the mux-backed streaming test list is empty")
    return found


def check(makefile: str, workflow: str) -> None:
    make = modules(MAKEFILE, makefile, MAKE_RE)
    ci = modules(WORKFLOW, workflow, CI_RE)
    problems = [
        f"{name} lacks {sorted(missing)}, which {other} runs"
        for name, other, missing in (
            (MAKEFILE, WORKFLOW, ci - make),
            (WORKFLOW, MAKEFILE, make - ci),
        )
        if missing
    ]
    if problems:
        fail("\n".join(problems))
    print(f"mux-backed streaming test lists ok: {len(make)} modules on both sides")


def self_test(makefile: str, workflow: str) -> None:
    module = " streaming::roster_watcher"
    make_line = MAKE_RE.search(makefile)
    ci_line = CI_RE.search(workflow)
    if make_line is None or ci_line is None:
        fail("self-test: a mux-backed streaming test list is missing")
    make_text, ci_text = make_line.group(0), ci_line.group(0)

    def drop(text: str, line: str) -> str:
        return text.replace(line, line.replace(module, ""))

    cases = [
        (drop(makefile, make_text), workflow, "Makefile lacks"),
        (makefile, drop(workflow, ci_text), "ci.yml lacks"),
        (makefile.replace(make_text, ""), workflow, "found 0"),
        (makefile, workflow.replace(ci_text, ""), "found 0"),
        (makefile, workflow.replace(ci_text, f"{ci_text}\n{ci_text}"), "found 2"),
        (makefile.replace(make_text, "MUX_STREAMING_TESTS :="), workflow, "is empty"),
    ]
    for make_case, ci_case, needle in cases:
        expect_failure(lambda m=make_case, c=ci_case: check(m, c), needle)
    check(makefile, workflow)
    print("self-test ok: one-sided, missing, duplicate and empty lists all reported")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--self-test", action="store_true", help="run the gate's own regression cases"
    )
    args = parser.parse_args()
    makefile = (ROOT / MAKEFILE).read_text(encoding="utf-8")
    workflow = (ROOT / WORKFLOW).read_text(encoding="utf-8")
    (self_test if args.self_test else check)(makefile, workflow)


if __name__ == "__main__":
    main()
