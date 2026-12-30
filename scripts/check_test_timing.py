#!/usr/bin/env python3
"""A ratchet on fragile timing in Rust and Python test code.

It counts two things per file:

- a literal deadline under 30 s given to a positive wait (use the shared
  ceiling: `test_wait::CEILING` or `common::CEILING`, 90 s);
- an assertion of an upper limit on elapsed time (prove order or state
  instead, or compare with the contract's own timeout with a wide margin).

A count above `scripts/test_timing_baseline.json` fails; a count below it asks
for the baseline to be lowered (`--update`). A deliberate case carries a
`timing: <reason>` comment on its line or the line above. See "Timing in tests"
in CONTRIBUTING.md.

This is a guard, not a parser: it matches the common shapes only. Negative
windows and drains are not counted. `--self-test` checks the shapes on
synthetic files, then the real tree.
"""

from __future__ import annotations

import argparse
import json
import re
import tempfile
from pathlib import Path

from _gate_common import ROOT, expect_failure, fail

BASELINE_REL = "scripts/test_timing_baseline.json"
SCAN_DIRS = ("src", "crates", "tests")
LIMIT_SECONDS = 30

TEST_PATH_RE = re.compile(r"(^|/)tests(/|\.rs$)|_tests?\.rs$|(^|/)test_[^/]*\.py$")
EXEMPT_RE = re.compile(r"(//|#)\s*timing:\s*\S")

DURATION = r"(?:std::time::|tokio::time::)?Duration::from_(secs|millis)\(\s*([\d_]+)"
RUST_WAITS = [
    # let deadline = Instant::now() + Duration::from_secs(5)
    re.compile(
        r"let\s+(?:mut\s+)?\w*(?:deadline|end|until|give_up)\w*\b[^;=]*=\s*"
        r"[\w:]*(?:now\(\)|start\w*)\s*\+\s*" + DURATION
    ),
    # recv_timeout(..).expect(..) and timeout(..).await.unwrap()
    re.compile(
        r"recv_timeout\(\s*" + DURATION + r"[^;{]*?\)\s*\.\s*(?:expect|unwrap)\b"
    ),
    re.compile(
        r"\btimeout\(\s*" + DURATION + r"[^;{]*?\.await\s*\.\s*(?:expect|unwrap)\b"
    ),
]
RUST_UPPER = re.compile(
    r"(?:elapsed(?:\(\))?|\btook|\bwaited)\s*<=?(?![=\s]*(?:crate::mux::test_wait::|common::)CEILING\b)"
)
PY_WAIT = re.compile(
    r"(?:\.wait|\.get|\.join|communicate|subprocess\.run|wait_\w+)\([^#\n]*"
    r"\btimeout\s*=\s*([\d.]+)"
    r"|\b\w*deadline\w*\s*=\s*time\.\w+\(\)\s*\+\s*([\d.]+)"
)
PY_UPPER = re.compile(r"^\s*assert\b[^#\n]*(?:elapsed|took|waited)[^<>#\n]*<=?")


def test_lines(rel: str, lines: list[str]) -> list[bool]:
    """Which lines are test code: a test file, or a `#[cfg(test)]` region."""
    if TEST_PATH_RE.search(rel):
        return [True] * len(lines)
    inside = [False] * len(lines)
    if not rel.endswith(".rs"):
        return inside
    for start, line in enumerate(lines):
        if not line.strip().startswith(("#[cfg(test)]", "#[cfg(all(test")):
            continue
        item = start + 1
        while item < len(lines) and (
            not lines[item].strip() or lines[item].strip().startswith(("#[", "//"))
        ):
            item += 1
        if item >= len(lines) or lines[item].rstrip().endswith(";"):
            continue
        close = " " * (len(line) - len(line.lstrip())) + "}"
        end = item
        while end < len(lines) and not lines[end].startswith(close):
            end += 1
        for index in range(start, min(end + 1, len(lines))):
            inside[index] = True
    return inside


def exempt(lines: list[str], *indexes: int) -> bool:
    return any(
        EXEMPT_RE.search(lines[i])
        for index in indexes
        for i in (index, index - 1)
        if i >= 0
    )


def statement_end(lines: list[str], start: int) -> int:
    """The last line of the call opened on `start`, by parenthesis depth."""
    depth = 0
    for index in range(start, min(start + 30, len(lines))):
        code = re.sub(r'"(?:\\.|[^"\\])*"', '""', lines[index])
        depth += code.count("(") - code.count(")")
        if depth <= 0:
            return index
    return start


def scan_rust(lines: list[str], inside: list[bool]) -> list[tuple[int, str]]:
    found: list[tuple[int, str]] = []
    code = [
        "" if not inside[i] else re.sub(r"(^|\s)//.*", r"\1", line)
        for i, line in enumerate(lines)
    ]
    text = "\n".join(code)
    for pattern in RUST_WAITS:
        for match in pattern.finditer(text):
            unit, amount = match.group(1), int(match.group(2).replace("_", ""))
            if amount / (1 if unit == "secs" else 1000) >= LIMIT_SECONDS:
                continue
            first = text.count("\n", 0, match.start())
            last = text.count("\n", 0, match.start(2))
            if not exempt(lines, first, last):
                found.append((last, "short deadline on a positive wait"))
    for start, line in enumerate(code):
        if not re.search(r"\bassert!\s*\(", line):
            continue
        for index in range(start, statement_end(code, start) + 1):
            # A split comparison: `elapsed()\n < limit`.
            joined = (
                code[index]
                + " "
                + (code[index + 1].strip() if index + 1 < len(code) else "")
            )
            match = RUST_UPPER.search(joined)
            if match and match.start() < len(code[index]):
                if not exempt(lines, start, index):
                    found.append((index, "upper limit on elapsed time"))
                break
    return found


def scan_python(lines: list[str], inside: list[bool]) -> list[tuple[int, str]]:
    found: list[tuple[int, str]] = []
    for index, line in enumerate(lines):
        if not inside[index] or exempt(lines, index):
            continue
        wait = PY_WAIT.search(line)
        # Under 1 s, or asserted false, it is a window that must stay quiet.
        if (
            wait
            and "assert not" not in line
            and 1 <= float(wait.group(1) or wait.group(2)) < LIMIT_SECONDS
        ):
            found.append((index, "short deadline on a positive wait"))
        if PY_UPPER.search(line):
            found.append((index, "upper limit on elapsed time"))
    return found


def scan(root: Path) -> dict[str, list[tuple[int, str]]]:
    results: dict[str, list[tuple[int, str]]] = {}
    for top in SCAN_DIRS:
        for path in sorted((root / top).rglob("*")):
            if path.suffix not in (".rs", ".py") or "target" in path.parts:
                continue
            rel = path.relative_to(root).as_posix()
            lines = path.read_text(encoding="utf-8").split("\n")
            inside = test_lines(rel, lines)
            if not any(inside):
                continue
            scanner = scan_rust if path.suffix == ".rs" else scan_python
            found = sorted(set(scanner(lines, inside)))
            if found:
                results[rel] = found
    return results


def check(root: Path, baseline: dict[str, int]) -> None:
    results = scan(root)
    if not results and baseline:
        fail(f"parsed nothing under {root}")
    over = []
    for rel, found in results.items():
        if len(found) > baseline.get(rel, 0):
            over.append(f"{rel}: {len(found)} (baseline {baseline.get(rel, 0)})")
            over.extend(f"  {rel}:{line + 1}: {what}" for line, what in found)
    if over:
        fail(
            "fragile timing in tests:\n"
            + "\n".join(over)
            + "\nRemedy: a positive wait uses the shared 90 s CEILING; in place of an "
            "upper limit on elapsed time prove order or state. A deliberate case "
            "carries `timing: <reason>` on its line or the line above. See "
            '"Timing in tests" in CONTRIBUTING.md.'
        )
    under = [
        f"{rel}: {len(results.get(rel, []))} (baseline {count})"
        for rel, count in baseline.items()
        if len(results.get(rel, [])) < count
    ]
    if under:
        print(
            "test timing: lower the baseline "
            "(python3 scripts/check_test_timing.py --update):\n  " + "\n  ".join(under)
        )
    total = sum(len(found) for found in results.values())
    print(f"test timing ok: {total} counted in {len(results)} files")


def self_test() -> None:
    rust = """fn product() { let deadline = Instant::now() + Duration::from_secs(1); }
#[cfg(test)]
mod tests {
    fn counted() {
        let deadline = Instant::now() + Duration::from_secs(5);
        rx.recv_timeout(Duration::from_millis(500))
            .expect("reply");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "slow"
        );
    }
    fn not_counted() {
        // timing: paused clock.
        assert!(started.elapsed() < limit);
        let deadline = Instant::now() + Duration::from_secs(1); // timing: a reason
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
        while let Ok(bytes) = rx.recv_timeout(Duration::from_millis(200)) {}
        let deadline = Instant::now() + Duration::from_secs(90);
        assert!(started.elapsed() >= Duration::from_secs(3));
        assert!(started.elapsed() < common::CEILING, "never");
    }
}
"""
    python = """def test_x():
    proc.wait(timeout=5)
    assert elapsed < 2.0
    # timing: the contract
    assert elapsed < 2.0
    thread.join(timeout=90)
    assert not term.wait_for_text("never", timeout=3.0)
    await asyncio.wait_for(socket.recv(), timeout=0.2)
"""
    with tempfile.TemporaryDirectory(prefix="test-timing-selftest-") as tmp:
        root = Path(tmp)
        (root / "src").mkdir()
        (root / "tests").mkdir()
        (root / "src" / "a.rs").write_text(rust, encoding="utf-8")
        (root / "tests" / "test_a.py").write_text(python, encoding="utf-8")
        counts = {rel: len(found) for rel, found in scan(root).items()}
        if counts != {"src/a.rs": 3, "tests/test_a.py": 2}:
            fail(f"self-test counted {counts}")
        check(root, counts)
        check(root, {**counts, "src/a.rs": 4})
        expect_failure(
            lambda: check(root, {**counts, "src/a.rs": 2}), "src/a.rs: 3 (baseline 2)"
        )
        expect_failure(lambda: check(root, {}), "upper limit on elapsed time")
    check(ROOT, load_baseline(ROOT))
    print("self-test ok: counted shapes, exceptions, product code, growth")


def load_baseline(root: Path) -> dict[str, int]:
    return json.loads((root / BASELINE_REL).read_text(encoding="utf-8"))


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=ROOT, help="repository root")
    parser.add_argument("--update", action="store_true", help="rewrite the baseline")
    parser.add_argument("--self-test", action="store_true", help="check the checker")
    args = parser.parse_args()
    if args.self_test:
        self_test()
    elif args.update:
        counts = {rel: len(found) for rel, found in sorted(scan(args.root).items())}
        (args.root / BASELINE_REL).write_text(
            json.dumps(counts, indent=2) + "\n", encoding="utf-8"
        )
        print(f"test timing baseline: {sum(counts.values())} in {len(counts)} files")
    else:
        check(args.root, load_baseline(args.root))


if __name__ == "__main__":
    main()
