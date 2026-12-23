#!/usr/bin/env python3
"""ARC-005: a ratchet on the daemon tree's raw lock sites.

The daemon's session tree is one global `parking_lot::Mutex<MuxTree>` with
about 200 hand-scoped raw `tree.lock()` / `state.lock()` sites, each choosing
its own guard extent. The scoped handle (`tree::with_tree` /
`tree::with_tree_mut`, `crates/par-mux/src/mux/tree/lock.rs`) is the shape the
ratchet drives toward: the guard cannot outlive the closure, so a slow call
left under the lock reads as a deliberate, reviewable choice. This gate counts
raw `tree.lock()` / `state.lock()` sites in non-test daemon code under
`crates/par-mux/src/mux/` and fails when the count rises above BASELINE.

Policy: convert sites as they are touched, and lower BASELINE in the same
commit (the gate prints the new count) so the space cannot be refilled. The
only sanctioned raw sites are the two in `tree/lock.rs` (the handle's own
implementation), which the gate excludes by path. Test code (files named
`tests.rs` / `*_tests.rs` / inside `tests/` dirs, and `#[cfg(test)]` inline
regions of production files) never counts.

`--self-test` checks the strip logic and the ratchet on synthetic files, then
requires the real tree to pass.
"""

from __future__ import annotations

import argparse
import re
import tempfile
from pathlib import Path

from _gate_common import ROOT, expect_failure, fail

MUX_REL = "crates/par-mux/src/mux"

# The recorded ceiling. Lower it when sites convert to the scoped handle.
# 132 at e9bc5af8 (pre-ARC-005); 23 sites converted in ARC-005.
# 106 after IMP-004 (the cadence loop's two emptiness reads became one helper).
BASELINE = 105

# Raw tree/state lock sites. Matches `tree.lock()`, `ctx.tree.lock()`,
# `h.tree.lock()`, `self.tree.lock()`, and a future `state.lock()`, but not
# `clients.lock()` / `config.lock()` (different locks).
SITE_RE = re.compile(r"\b(?:tree|state)\.lock\(\)")

# Production files whose raw sites are sanctioned: the scoped handle's own
# implementation, which must take the raw lock to hand out the guard.
SANCTIONED_FILES = {"tree/lock.rs"}

TEST_NAME_RE = re.compile(r"(^|/)tests(/|\.rs$)|_tests\.rs$")


def strip_cfg_test(text: str) -> str:
    """Remove `#[cfg(test)]`-gated inline regions, keeping production lines.

    Handles the repo's three observed forms: a braceless `mod name;`
    declaration, a braced item (the closing brace of a top-level item sits at
    column 0), and a braceless `use` item (strip to its semicolon)."""
    lines = text.splitlines(keepends=True)
    kept: list[str] = []
    i = 0
    n = len(lines)
    while i < n:
        line = lines[i]
        if line.strip().startswith("#[cfg(test)]"):
            j = i + 1
            while j < n and (
                lines[j].strip().startswith("#[")
                or lines[j].strip().startswith("//")
                or not lines[j].strip()
            ):
                j += 1
            skip = lines[j].strip()
            if skip.startswith("mod ") and skip.endswith(";"):
                i = j + 1
                continue
            if skip.startswith("use "):
                k = j
                while k < n and not lines[k].rstrip().endswith(";"):
                    k += 1
                i = k + 1
                continue
            k = j
            while k < n and not lines[k].startswith("}"):
                k += 1
            i = k + 1
            continue
        kept.append(line)
        i += 1
    return "".join(kept)


def is_test_file(path: Path, mux_root: Path) -> bool:
    rel = path.relative_to(mux_root).as_posix()
    return bool(TEST_NAME_RE.search(rel))


def count_file(path: Path) -> int:
    text = path.read_text(encoding="utf-8")
    return len(SITE_RE.findall(strip_cfg_test(text)))


def check(root: Path, baseline: int) -> None:
    mux = root / MUX_REL
    if not mux.is_dir():
        fail(f"parsed nothing: {mux} is missing")
    total = 0
    for path in sorted(mux.rglob("*.rs")):
        rel = path.relative_to(mux).as_posix()
        if rel in SANCTIONED_FILES:
            continue
        if is_test_file(path, mux):
            continue
        total += count_file(path)
    if total > baseline:
        fail(
            f"mux daemon tree lock sites: {total} raw tree.lock()/state.lock() sites, "
            f"above the baseline of {baseline}. Convert sites to the scoped handle "
            f"(`crate::mux::tree::with_tree`/`with_tree_mut`) and lower BASELINE in "
            "scripts/check_mux_lock_sites.py in the same commit (ARC-005)."
        )
    if total < baseline:
        fail(
            f"mux daemon tree lock sites: count dropped to {total} (baseline {baseline}): "
            f"lower BASELINE in scripts/check_mux_lock_sites.py to {total} so the ratchet holds."
        )
    print(f"mux daemon tree lock sites ok: {total} (at baseline)")


def self_test() -> None:
    synthetic = (
        "use parking_lot::Mutex;\n"
        "\n"
        "fn prod_fn(tree: &Mutex<u8>) -> usize {\n"
        "    let g = tree.lock();\n"
        "    0\n"
        "}\n"
        "\n"
        "#[cfg(test)]\n"
        "mod tests;\n"
        "\n"
        "#[cfg(test)]\n"
        "mod inline {\n"
        "    #[test]\n"
        "    fn t() {\n"
        "        let g = tree.lock();\n"
        "        let h = state.lock();\n"
        "    }\n"
        "}\n"
        "\n"
        "#[cfg(test)]\n"
        "use parking_lot::Mutaex;\n"
        "\n"
        "fn prod_fn_2(tree: &Mutex<u8>) {\n"
        "    tree.lock();\n"
        "}\n"
    )
    with tempfile.TemporaryDirectory(prefix="arc005-locks-selftest-") as tmp:
        mux = Path(tmp) / MUX_REL
        (mux / "tree").mkdir(parents=True)
        mod = mux / "tree" / "mod.rs"
        mod.write_text(synthetic, encoding="utf-8")
        # 2 production sites; the inline-test and gated-use regions excluded.
        check(Path(tmp), 2)
        expect_failure(lambda: check(Path(tmp), 1), "above the baseline")
        expect_failure(lambda: check(Path(tmp), 3), "lower BASELINE")

        lock_rs = (
            "pub(crate) fn with_tree(tree: &Mutex<u8>) -> usize {\n"
            "    let g = tree.lock();\n"
            "    g\n"
            "}\n"
        )
        (mux / "tree" / "lock.rs").write_text(lock_rs, encoding="utf-8")
        check(Path(tmp), 2)

        (mux / "tree" / "tests.rs").write_text(
            "fn f(tree: &Mutex<u8>) { tree.lock(); }\n", encoding="utf-8"
        )
        check(Path(tmp), 2)

    check(ROOT, BASELINE)
    print("self-test ok: cfg(test) strip, growth, unratcheted shrink, exclusions")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--root", type=Path, default=ROOT, help="repository root to check"
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="check synthetic files for each failure mode, then the real tree",
    )
    args = parser.parse_args()
    if args.self_test:
        self_test()
    else:
        check(args.root, BASELINE)


if __name__ == "__main__":
    main()
