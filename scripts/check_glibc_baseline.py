#!/usr/bin/env python3
"""Release gate: fail when a Linux ELF binary references glibc above the baseline.

The release binaries are built with cargo-zigbuild against the
``<triple>.2.17`` targets (card 01a27774), so nothing in a shipped Linux
binary may reference a glibc version above 2.17. This check reads each
binary's ELF version-reference table (``objdump -p``) and fails the cut when
a GLIBC_2.x reference exceeds ``--max``.

Usage:
    python3 scripts/check_glibc_baseline.py BIN [BIN ...] [--max 2.17]
"""

from __future__ import annotations

import argparse
import re
import shutil
import subprocess
import sys

GLIBC_REF_RE = re.compile(r"GLIBC_(\d+)\.(\d+)(?:\.(\d+))?")


def version_tuple(text: str) -> tuple[int, int, int]:
    parts = text.split(".")
    while len(parts) < 3:
        parts.append("0")
    return tuple(int(p) for p in parts)  # type: ignore[return-value]


def glibc_refs(binary: str) -> set[tuple[int, int, int]]:
    """Return the set of GLIBC_x.y[.z] versions the binary's .gnu.version_r requires."""
    objdump = shutil.which("objdump")
    if objdump is None:
        raise RuntimeError("objdump not found on PATH")
    proc = subprocess.run(
        [objdump, "-p", binary],
        check=False,
        capture_output=True,
        text=True,
        timeout=60,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"objdump -p {binary} failed (exit {proc.returncode}): {proc.stderr.strip()}"
        )
    refs: set[tuple[int, int, int]] = set()
    in_table = False
    for line in proc.stdout.splitlines():
        if "Version References" in line:
            in_table = True
            continue
        if in_table:
            for match in GLIBC_REF_RE.finditer(line):
                major, minor, patch = match.groups()
                refs.add((int(major), int(minor), int(patch or 0)))
    return refs


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binaries", nargs="+", help="ELF binaries to check")
    parser.add_argument(
        "--max",
        default="2.17",
        help="highest allowed glibc version reference (default: 2.17)",
    )
    args = parser.parse_args()

    baseline = version_tuple(args.max)
    failed = False
    for binary in args.binaries:
        try:
            refs = glibc_refs(binary)
        except RuntimeError as exc:
            print(f"FAIL {binary}: {exc}")
            failed = True
            continue
        if not refs:
            print(
                f"OK   {binary}: no version references found (static or stripped table)"
            )
            continue
        highest = max(refs)
        verdict = "OK  " if highest <= baseline else "FAIL"
        if highest > baseline:
            failed = True
        over = sorted(r for r in refs if r > baseline)
        detail = ""
        if over:
            detail = "; above baseline: " + ", ".join(
                ".".join(str(p) for p in r) for r in over
            )
        print(
            f"{verdict} {binary}: highest GLIBC reference "
            f"{'.'.join(str(p) for p in highest)} (baseline {args.max}){detail}"
        )
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
