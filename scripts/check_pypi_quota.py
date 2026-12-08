#!/usr/bin/env python3
"""PyPI project-storage preflight for a release.

PyPI caps the total size of every file a project holds (10 GiB by default)
and enforces it per uploaded file, so a release that crosses the cap
publishes partially: 0.98.0 (deploy run 47938726876, 2026-12-07) stored 4
of its 16 files before "400 Project size too large", after the GitHub
Release and crates.io had already published.

deployment.yml runs this check twice:

- in version-check, before any build and before the release gate, where
  the artifacts do not exist yet: the planned size is the largest of the
  newest releases already on PyPI, plus a margin;
- in the PyPI publish job, after the artifacts download: the exact sizes of
  the files about to be uploaded, skipping the ones PyPI already stores for
  this version (that job uploads with skip-existing).

PyPI's GB is a GiB here: the project was refused at 9.998 GiB.

Exit codes: 0 the release fits, 1 it would exceed the cap, 2 infrastructure
error (unreachable or unparseable PyPI response, unreadable --dist). An
unknown project size fails closed rather than reach an upload.
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
import tempfile
import urllib.error
import urllib.request
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path

GIB = 2**30
DEFAULT_LIMIT_GB = "10"
DEFAULT_MARGIN = "0.10"
NEWEST_RELEASES = 3
UPLOAD_SUFFIXES = (".whl", ".tar.gz")
USER_AGENT = (
    "par-term-emu-core-rust release preflight "
    "(https://github.com/paulrobello/par-term-emu-core-rust)"
)
STORAGE_LIMITS_DOC = "https://docs.pypi.org/project-management/storage-limits/"


class QuotaError(Exception):
    """Infrastructure problem: the project size could not be established."""


@dataclass(frozen=True)
class Verdict:
    """What the project would hold after this release uploads."""

    project: str
    version: str
    limit: int
    after: int
    added: int
    basis: str

    @property
    def fits(self) -> bool:
        return self.after <= self.limit


def version_key(version: str) -> tuple[int, ...]:
    """Numeric ordering key; a non-numeric part sorts as zero."""
    parts = [
        int(p) if p.isdigit() else 0
        for p in version.split("+")[0].split("-")[0].split(".")
    ]
    return tuple(parts) + (0,) * (3 - len(parts))


def release_sizes(data: dict) -> dict[str, dict[str, int]]:
    """Map each release to {filename: size} from the PyPI project JSON."""
    releases = data.get("releases")
    if not isinstance(releases, dict):
        raise QuotaError("PyPI JSON has no releases object")
    out: dict[str, dict[str, int]] = {}
    for version, files in releases.items():
        if not isinstance(files, list):
            raise QuotaError(f"PyPI JSON release {version!r} is not a list")
        out[version] = {}
        for entry in files:
            name, size = entry.get("filename"), entry.get("size")
            if not isinstance(name, str) or not isinstance(size, int):
                raise QuotaError(
                    f"PyPI JSON file entry lacks a filename or size in {version!r}"
                )
            out[version][name] = size
    return out


def project_total(
    releases: dict[str, dict[str, int]], exclude: str | None = None
) -> int:
    return sum(
        sum(files.values()) for version, files in releases.items() if version != exclude
    )


def estimate_added(
    releases: dict[str, dict[str, int]], version: str, margin: float
) -> int:
    """The largest of the newest releases already on PyPI, plus a margin."""
    others = sorted((v for v in releases if v != version), key=version_key)[
        -NEWEST_RELEASES:
    ]
    if not others:
        return 0
    return int(max(sum(releases[v].values()) for v in others) * (1 + margin))


def dist_upload_sizes(dist: Path) -> dict[str, int]:
    """Sizes of the uploadable files in an artifacts directory."""
    if not dist.is_dir():
        raise QuotaError(f"{dist} is not a directory")
    sizes = {
        p.name: p.stat().st_size
        for p in sorted(dist.iterdir())
        if p.is_file() and p.name.endswith(UPLOAD_SUFFIXES)
    }
    if not sizes:
        raise QuotaError(
            f"{dist} holds no uploadable file ({', '.join(UPLOAD_SUFFIXES)})"
        )
    return sizes


def evaluate(
    releases: dict[str, dict[str, int]],
    project: str,
    version: str,
    limit: int,
    upload: dict[str, int] | None,
    margin: float,
) -> Verdict:
    """Decide whether `version` fits under `limit` once uploaded."""
    if upload is None:
        added = estimate_added(releases, version, margin)
        after = project_total(releases, exclude=version) + added
        basis = (
            f"estimate: largest of the {NEWEST_RELEASES} newest releases +{margin:.0%}"
        )
    else:
        stored = releases.get(version, {})
        added = sum(size for name, size in upload.items() if name not in stored)
        after = project_total(releases) + added
        basis = "exact: artifact sizes, files PyPI already stores skipped"
    return Verdict(project, version, limit, after, added, basis)


def limit_bytes(text: str) -> int:
    try:
        gigabytes = float(text)
    except ValueError as error:
        raise QuotaError(f"--limit-gb is not a number: {text!r}") from error
    if not 0 < gigabytes < float("inf"):
        raise QuotaError(f"--limit-gb must be a positive number of GiB: {text!r}")
    return int(gigabytes * GIB)


def fraction(text: str, flag: str) -> float:
    try:
        value = float(text)
    except ValueError as error:
        raise QuotaError(f"{flag} is not a number: {text!r}") from error
    if not 0 <= value < float("inf"):
        raise QuotaError(f"{flag} must be zero or more: {text!r}")
    return value


def fetch_project(project: str, timeout: float = 30.0) -> dict:
    url = f"https://pypi.org/pypi/{project}/json"
    request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            return json.load(response)
    except urllib.error.HTTPError as error:
        raise QuotaError(f"PyPI answered {error.code} for {url}") from error
    except (OSError, ValueError) as error:
        raise QuotaError(f"could not read {url}: {error}") from error


def gib(count: int) -> str:
    return f"{count / GIB:.3f} GiB"


def check(arguments: argparse.Namespace) -> Verdict:
    for flag, value in (
        ("--project", arguments.project),
        ("--version", arguments.version),
    ):
        if not value:
            raise QuotaError(f"{flag} is required")
    limit = limit_bytes(arguments.limit_gb)
    margin = fraction(arguments.margin, "--margin")
    if arguments.json is not None:
        releases = release_sizes(json.loads(arguments.json.read_text(encoding="utf-8")))
    else:
        releases = release_sizes(fetch_project(arguments.project))
    upload = dist_upload_sizes(arguments.dist) if arguments.dist is not None else None
    return evaluate(
        releases, arguments.project, arguments.version, limit, upload, margin
    )


def self_test() -> None:
    """Prove the verdicts and the exit codes on synthetic project data."""
    mib = 2**20
    release = 128 * mib  # one recent release of this project, 16 files
    full = 10 * GIB - 2 * mib  # 9.998 GiB, where PyPI refused the fifth file

    def stored(name: str, size: int) -> dict:
        return {"filename": name, "size": size}

    def full_project(stored_098: list[dict]) -> dict:
        # Eight releases, 0.90.0 through 0.97.0, fill the project to `full`.
        return {
            "releases": {
                f"0.{90 + i}.0": [stored(f"p-0.{90 + i}.0.whl", full // 8)]
                for i in range(8)
            }
            | ({"0.98.0": stored_098} if stored_098 else {})
        }

    wheels = [stored(f"p-0.98.0-{i}.whl", release // 16) for i in range(16)]
    exact = {f"p-0.98.0-{i}.whl": release // 16 for i in range(16)}
    cap = 10 * GIB

    cases: list[tuple[str, object, object]] = [
        (
            "estimate refuses the 0.98.0 shape at a 10 GiB cap",
            evaluate(
                release_sizes(full_project([])), "p", "0.98.0", cap, None, 0.10
            ).fits,
            False,
        ),
        (
            "estimate fits a 20 GiB cap",
            evaluate(
                release_sizes(full_project([])), "p", "0.98.0", 2 * cap, None, 0.10
            ).fits,
            True,
        ),
        (
            "estimate adds the largest newest release plus the margin",
            evaluate(
                release_sizes(full_project([])), "p", "0.98.0", cap, None, 0.10
            ).added,
            int((full // 8) * 1.10),
        ),
        (
            "exact skips the files PyPI already stores",
            evaluate(
                release_sizes(full_project(wheels[:4])),
                "p",
                "0.98.0",
                2 * cap,
                exact,
                0.10,
            ).added,
            release - 4 * (release // 16),
        ),
        (
            "exact refuses the 0.98.0 rerun at a 10 GiB cap",
            evaluate(
                release_sizes(full_project(wheels[:4])), "p", "0.98.0", cap, exact, 0.10
            ).fits,
            False,
        ),
        (
            "first release has nothing to estimate from",
            evaluate({}, "p", "1.0.0", cap, None, 0.10).added,
            0,
        ),
    ]
    for label, got, want in cases:
        if got != want:
            sys.exit(f"self-test FAILED: {label}: got {got!r}, expected {want!r}")

    lopsided = release_sizes(
        {
            "releases": {
                "0.1.0": [stored("old.whl", 5 * GIB)],
                "0.2.0": [stored("b.whl", GIB)],
                "0.3.0": [stored("c.whl", GIB)],
                "0.4.0": [stored("d.whl", GIB)],
            }
        }
    )
    added = evaluate(lopsided, "p", "1.0.0", cap, None, 0.0).added
    if added != GIB:
        sys.exit(
            f"self-test FAILED: a large old release must not drive the estimate: got {added!r}"
        )

    with tempfile.TemporaryDirectory() as tmp:
        empty = Path(tmp) / "empty"
        empty.mkdir()
        refusals: list[tuple[str, Callable[[], object]]] = [
            ("limit text", lambda: limit_bytes("ten")),
            ("limit zero", lambda: limit_bytes("0")),
            ("limit negative", lambda: limit_bytes("-1")),
            ("limit infinite", lambda: limit_bytes("inf")),
            ("margin negative", lambda: fraction("-0.1", "--margin")),
            ("releases not an object", lambda: release_sizes({"releases": []})),
            (
                "file entry without a size",
                lambda: release_sizes({"releases": {"1.0.0": [{"filename": "a.whl"}]}}),
            ),
            (
                "dist is not a directory",
                lambda: dist_upload_sizes(Path("/nonexistent-dir-for-self-test")),
            ),
            ("dist holds nothing uploadable", lambda: dist_upload_sizes(empty)),
        ]
        for label, call in refusals:
            try:
                call()
            except QuotaError:
                continue
            sys.exit(f"self-test FAILED: {label} must raise QuotaError")

    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        data = root / "project.json"
        data.write_text(json.dumps(full_project(wheels[:4])), encoding="utf-8")
        dist = root / "dist"
        dist.mkdir()
        for name, size in exact.items():
            (dist / name).write_bytes(b"x" * size)
        (dist / "notes.txt").write_text("not uploaded", encoding="utf-8")

        def cli(*arguments: str) -> int:
            completed = subprocess.run(
                [
                    sys.executable,
                    str(Path(__file__).resolve()),
                    "--project",
                    "p",
                    "--version",
                    "0.98.0",
                    *arguments,
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            return completed.returncode

        runs: list[tuple[str, int, int]] = [
            (
                "exact over the cap exits 1",
                cli("--json", str(data), "--dist", str(dist)),
                1,
            ),
            (
                "exact under a 20 GiB cap exits 0",
                cli("--json", str(data), "--dist", str(dist), "--limit-gb", "20"),
                0,
            ),
            ("estimate over the cap exits 1", cli("--json", str(data)), 1),
            ("bad limit exits 2", cli("--json", str(data), "--limit-gb", "ten"), 2),
            (
                "missing project JSON exits 2",
                cli("--json", str(root / "missing.json")),
                2,
            ),
            (
                "missing dist exits 2",
                cli("--json", str(data), "--dist", str(root / "no-dist")),
                2,
            ),
        ]
    for label, got, want in runs:
        if got != want:
            sys.exit(f"self-test FAILED: {label}: exit {got}, expected {want}")
    print("check_pypi_quota self-test: OK")


def main() -> None:
    parser = argparse.ArgumentParser(
        description="PyPI project-storage preflight for a release"
    )
    # Required by check(); optional here so --self-test needs no other argument.
    parser.add_argument("--project", help="PyPI project name")
    parser.add_argument("--version", help="the release about to be published")
    parser.add_argument(
        "--limit-gb",
        default=DEFAULT_LIMIT_GB,
        help="project cap in GiB (PyPI's default is 10)",
    )
    parser.add_argument(
        "--dist",
        type=Path,
        help="directory holding the artifacts to upload; replaces the estimate with their exact sizes",
    )
    parser.add_argument(
        "--json",
        type=Path,
        help="read the PyPI project JSON from this file instead of the network",
    )
    parser.add_argument(
        "--margin",
        default=DEFAULT_MARGIN,
        help="headroom added to the estimate, as a fraction",
    )
    parser.add_argument(
        "--self-test", action="store_true", help="run the gate's own regression cases"
    )
    arguments = parser.parse_args()
    if arguments.self_test:
        self_test()
        return
    try:
        verdict = check(arguments)
    except (QuotaError, OSError, ValueError) as error:
        print(f"ERROR: {error}", file=sys.stderr)
        sys.exit(2)
    print(
        f"pypi-quota: {verdict.project} {verdict.version}: the project would hold "
        f"{gib(verdict.after)} of the {gib(verdict.limit)} cap "
        f"({verdict.basis}; this release adds {gib(verdict.added)})"
    )
    if not verdict.fits:
        print(
            "This release would exceed PyPI's project storage cap. Delete old releases "
            "in the PyPI manage UI (yanking frees nothing) or request a higher limit, "
            f"then rerun. Docs: {STORAGE_LIMITS_DOC}",
            file=sys.stderr,
        )
        sys.exit(1)


if __name__ == "__main__":
    main()
