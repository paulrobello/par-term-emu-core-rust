#!/usr/bin/env python3
"""Release gate: a workspace crate's packaged form must match crates.io.

The release publishes each member only when its version is missing from
crates.io. A member whose dependency versions come from the root
`[workspace.dependencies]` table gets a different packaged manifest when
that table moves, although nothing under its own directory changes and its
version stays put, so the publish step skips it and crates.io keeps the old
requirements. `cargo publish --dry-run` and the workspace build compile the
git checkout, where path dependencies always agree, so neither sees it.

This gate packages every workspace member without building and compares the
files with the crate of the same version on crates.io. Each member is NEW
(version not on crates.io: the release will publish it), IDENTICAL, or
STALE (published, but the packaged files differ: bump the version first).

Python 3.11+ stdlib only. Exit 0 when no member is stale, 1 when one is,
2 when cargo or the network failed (a network failure is never NEW).
`--self-test` runs the offline regression cases.
"""

from __future__ import annotations

import argparse
import difflib
import http.client
import io
import json
import subprocess
import sys
import tarfile
import urllib.error
import urllib.request
from collections.abc import Callable
from pathlib import Path
from typing import NamedTuple

ROOT = Path(__file__).resolve().parent.parent

# Cargo writes these into every package; they describe the packaging, not the
# crate. Cargo.toml is the normalized manifest a consumer builds from.
IGNORED_FILES = frozenset({"Cargo.lock", "Cargo.toml.orig", ".cargo_vcs_info.json"})
CRATE_URL = "https://static.crates.io/crates/{name}/{name}-{version}.crate"
# crates.io rejects a request without a User-Agent.
USER_AGENT = "par-term-emu-core-rust-ci (github.com/paulrobello/par-term-emu-core-rust)"
DOWNLOAD_TIMEOUT_SECONDS = 60


class ToolFailure(RuntimeError):
    """A cargo or network failure that says nothing about the crates."""


class Workspace(NamedTuple):
    members: list[tuple[str, str]]
    target_dir: Path


def crate_files(data: bytes) -> dict[str, bytes]:
    """Relative path -> content for every file in a .crate tarball."""
    files: dict[str, bytes] = {}
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as tar:
        for member in tar.getmembers():
            if not member.isfile():
                continue
            parts = member.name.split("/", 1)
            if len(parts) != 2 or parts[1] in IGNORED_FILES:
                continue
            stream = tar.extractfile(member)
            assert stream is not None  # every isfile() member carries a stream
            files[parts[1]] = stream.read()
    return files


def diff_files(packaged: dict[str, bytes], published: dict[str, bytes]) -> list[str]:
    """Relative paths whose content changed, appeared or disappeared, sorted."""
    return sorted(
        name
        for name in packaged.keys() | published.keys()
        if packaged.get(name) != published.get(name)
    )


def _section(lines: list[str], index: int) -> str:
    """The nearest table header at or above lines[index]."""
    for candidate in range(index, -1, -1):
        if lines[candidate].startswith("["):
            return lines[candidate]
    return ""


def manifest_changes(published: bytes, packaged: bytes) -> list[str]:
    """Changed manifest lines under their table header: `- published`, `+ packaged`.

    Cargo writes each dependency as its own `[dependencies.<name>]` table with
    `version` on the next line, so a bare `- version = "..."` would not say
    which dependency moved.
    """
    before = published.decode("utf-8", errors="replace").splitlines()
    after = packaged.decode("utf-8", errors="replace").splitlines()
    changes: list[str] = []
    section = ""
    matcher = difflib.SequenceMatcher(None, before, after, autojunk=False)
    for tag, i1, i2, j1, j2 in matcher.get_opcodes():
        if tag == "equal":
            continue
        for sign, lines, start, stop in (("-", before, i1, i2), ("+", after, j1, j2)):
            for index in range(start, stop):
                header = _section(lines, index)
                if header != section:
                    changes.append(header)
                    section = header
                changes.append(f"{sign} {lines[index]}")
    return changes


def describe_member(
    name: str, version: str, packaged: dict[str, bytes], published_crate: bytes | None
) -> tuple[str, list[str]]:
    """(class, report lines) for one member: its status line, then its differences."""
    label = f"{name} {version}"
    if published_crate is None:
        return "NEW", [
            f"{label}: NEW (version not on crates.io; the release will publish it)"
        ]
    published = crate_files(published_crate)
    differing = diff_files(packaged, published)
    if not differing:
        return "IDENTICAL", [f"{label}: IDENTICAL to crates.io"]
    lines = [f"{label}: STALE (version is on crates.io and the packaged files differ)"]
    for path in differing:
        if path not in published:
            lines.append(f"  {path} (only in the packaged crate)")
        elif path not in packaged:
            lines.append(f"  {path} (only in the published crate)")
        else:
            lines.append(f"  {path}")
            if path == "Cargo.toml":
                lines.extend(
                    f"    {change}"
                    for change in manifest_changes(published[path], packaged[path])
                )
    return "STALE", lines


def evaluate(
    members: list[tuple[str, str]],
    read_packaged: Callable[[str, str], bytes],
    fetch: Callable[[str, str], bytes | None],
) -> tuple[dict[str, list[str]], list[str]]:
    """({class: [member labels]}, report lines) over every member."""
    classes: dict[str, list[str]] = {"NEW": [], "IDENTICAL": [], "STALE": []}
    report: list[str] = []
    for name, version in members:
        kind, lines = describe_member(
            name,
            version,
            crate_files(read_packaged(name, version)),
            fetch(name, version),
        )
        classes[kind].append(f"{name} {version}")
        report.extend(lines)
    return classes, report


def download(url: str) -> bytes | None:
    """The body at url, or None when it answers 404."""
    request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    try:
        with urllib.request.urlopen(
            request, timeout=DOWNLOAD_TIMEOUT_SECONDS
        ) as response:
            return response.read()
    except urllib.error.HTTPError as error:
        if error.code == 404:
            return None
        raise ToolFailure(f"crates.io answered HTTP {error.code} for {url}") from error
    except (OSError, http.client.HTTPException) as error:
        # URLError, DNS failures and socket timeouts are all OSError subclasses.
        raise ToolFailure(f"could not download {url}: {error}") from error


def fetch_crate(name: str, version: str) -> bytes | None:
    """The .crate crates.io holds at this exact version, or None when there is none."""
    return download(CRATE_URL.format(name=name, version=version))


def run_cargo(args: list[str], cwd: Path = ROOT) -> tuple[int, str]:
    """Run cargo with its output captured: (exit code, stdout + stderr)."""
    try:
        result = subprocess.run(
            ["cargo", *args],
            cwd=cwd,
            capture_output=True,
            encoding="utf-8",
            check=False,
        )
    except FileNotFoundError as error:
        raise ToolFailure("cargo not found on PATH") from error
    return result.returncode, (result.stdout or "") + (result.stderr or "")


def run_cargo_or_fail(args: list[str], cwd: Path = ROOT) -> str:
    """Run cargo and return its output; a failed command raises with the output attached."""
    code, output = run_cargo(args, cwd)
    if code != 0:
        raise ToolFailure(f"`cargo {' '.join(args)}` exited {code}:\n{output}")
    return output


def load_workspace() -> Workspace:
    """Every workspace member's name and version, and the target directory."""
    metadata = json.loads(
        run_cargo_or_fail(["metadata", "--no-deps", "--format-version", "1"])
    )
    members = sorted((pkg["name"], pkg["version"]) for pkg in metadata["packages"])
    return Workspace(members, Path(metadata["target_directory"]))


def package_workspace() -> None:
    """Write every member's .crate under <target dir>/package without building anything."""
    run_cargo_or_fail(["package", "--workspace", "--no-verify", "--allow-dirty"])


def crate_path(target_dir: Path, name: str, version: str) -> Path:
    return target_dir / "package" / f"{name}-{version}.crate"


def _synthetic_crate(name: str, version: str, files: dict[str, str]) -> bytes:
    """An in-memory .crate holding `files`, for the self-test."""
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as tar:
        for path, text in files.items():
            payload = text.encode()
            info = tarfile.TarInfo(f"{name}-{version}/{path}")
            info.size = len(payload)
            tar.addfile(info, io.BytesIO(payload))
    return buffer.getvalue()


def self_test() -> None:
    """Prove NEW, IDENTICAL and each STALE shape classify, and a network failure is no NEW."""
    manifest = '[package]\nname = "x"\nversion = "1.0.0"\n\n[dependencies.core]\nversion = "=1.0.0"\n'
    base = {"Cargo.toml": manifest, "src/lib.rs": "pub fn f() {}\n"}

    def classify(
        published: dict[str, str] | None, packaged: dict[str, str]
    ) -> tuple[str, str]:
        classes, report = evaluate(
            [("x", "1.0.0")],
            lambda name, version: _synthetic_crate(name, version, packaged),
            lambda name, version: (
                None
                if published is None
                else _synthetic_crate(name, version, published)
            ),
        )
        kind = next(kind for kind, labels in classes.items() if labels)
        return kind, "\n".join(report)

    cases: list[tuple[str, dict[str, str] | None, dict[str, str], str, str]] = [
        ("not on crates.io", None, base, "NEW", ""),
        ("same files", base, dict(base), "IDENTICAL", ""),
        (
            "cargo bookkeeping files differ",
            {**base, "Cargo.lock": "a", ".cargo_vcs_info.json": "{}"},
            {**base, "Cargo.lock": "b"},
            "IDENTICAL",
            "",
        ),
        (
            "an inherited dependency moved",
            base,
            {**base, "Cargo.toml": manifest.replace('"=1.0.0"', '"=1.0.1"')},
            "STALE",
            '- version = "=1.0.0"',
        ),
        (
            "source changed",
            base,
            {**base, "src/lib.rs": "pub fn g() {}\n"},
            "STALE",
            "src/lib.rs",
        ),
        (
            "file only in the packaged crate",
            base,
            {**base, "src/new.rs": "\n"},
            "STALE",
            "src/new.rs (only in the packaged crate)",
        ),
        (
            "file only on crates.io",
            {**base, "src/old.rs": "\n"},
            base,
            "STALE",
            "src/old.rs (only in the published crate)",
        ),
    ]
    for label, published, packaged, expected, needle in cases:
        kind, report = classify(published, packaged)
        if kind != expected or needle not in report:
            sys.exit(
                f"self-test FAILED ({label}): got {kind} with report {report!r}, "
                f"expected {expected} mentioning {needle!r}"
            )

    original = urllib.request.urlopen

    def refuse(*args: object, **kwargs: object) -> object:
        del args, kwargs
        raise OSError("network down")

    urllib.request.urlopen = refuse  # type: ignore[assignment]
    try:
        download("https://static.crates.io/crates/x/x-1.0.0.crate")
    except ToolFailure:
        pass
    else:
        sys.exit("self-test FAILED: a network failure was read as a missing crate")
    finally:
        urllib.request.urlopen = original
    print("check_published_crates self-test: OK")


def main() -> int:
    parser = argparse.ArgumentParser(description=(__doc__ or "").splitlines()[0])
    parser.add_argument(
        "--self-test", action="store_true", help="run the gate's own regression cases"
    )
    args = parser.parse_args()
    if args.self_test:
        self_test()
        return 0

    try:
        workspace = load_workspace()
        package_workspace()
        classes, report = evaluate(
            workspace.members,
            lambda name, version: crate_path(
                workspace.target_dir, name, version
            ).read_bytes(),
            fetch_crate,
        )
    except (ToolFailure, OSError, tarfile.TarError) as failure:
        print(f"error: {failure}", file=sys.stderr)
        return 2

    print("\n".join(report))
    if not classes["STALE"]:
        print(
            f"OK: {len(classes['NEW'])} new, {len(classes['IDENTICAL'])} identical to "
            "crates.io, none stale"
        )
        return 0
    print(
        f"FAIL: {len(classes['STALE'])} stale ({len(classes['NEW'])} new, "
        f"{len(classes['IDENTICAL'])} identical); bump each stale member's version "
        "(`make set-version`, or derive/Cargo.toml for the derive crate) before releasing:"
    )
    for entry in classes["STALE"]:
        print(f"  {entry}")
    return 1


if __name__ == "__main__":
    sys.exit(main())
