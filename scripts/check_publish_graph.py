#!/usr/bin/env python3
"""Release gate: type-check what a crates.io consumer resolves for the root crate.

`cargo publish --dry-run`, CI and the workspace build compile the git
checkout, where every `path` dependency agrees. A consumer gets none of
that: crates.io strips `path`, so the root crate's `=X.Y.Z` pins on
`par-term-emu-core` and `par-mux` and its derive requirement resolve against
the registry. A pin on a version that was never published, or a requirement
that no published crate satisfies, only shows up there.

This gate packages the root crate (no build), unpacks it, and makes it the
only local crate in a scratch consumer: the workspace members resolve from
crates.io. The lockfile must hold exactly one version of each member and
`cargo check` must pass. The consumer enables `streaming` (pulls derive) and
`mux` (pulls par-mux) with Python off, so every workspace edge is exercised
without linking libpython.

Run it between the member publishes and the root publish. For a local run
before the members are on crates.io, `--patch-missing` also patches the
members crates.io lacks from their packages.

Python 3.11+ stdlib only. Exit 0 when the graph holds, 1 when it does not,
2 when cargo or the network failed. `--keep` leaves the scratch project.
`--self-test` runs the offline regression cases.
"""

from __future__ import annotations

import argparse
import shutil
import sys
import tarfile
import tempfile
import tomllib
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from check_published_crates import (
    ToolFailure,
    Workspace,
    _synthetic_crate,
    crate_files,
    crate_path,
    fetch_crate,
    load_workspace,
    package_workspace,
    run_cargo,
)

ROOT_CRATE = "par-term-emu-core-rust"
#: Features that reach every workspace edge with Python off: streaming enables
#: par-term-emu-derive, mux enables par-mux, serde reaches the core's.
CONSUMER_FEATURES = ("streaming", "mux", "serde")


def unpack_crate(crate: bytes, dest: Path) -> None:
    """Write a .crate's files into dest, minus cargo's packaging bookkeeping."""
    for relative, content in crate_files(crate).items():
        target = dest / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(content)


def write_probe(
    probe: Path, root: tuple[str, str], root_dir: Path, patched: list[tuple[str, Path]]
) -> None:
    """A lib crate depending on the unpacked root crate; `patched` members come from paths."""
    (probe / "src").mkdir(parents=True)
    (probe / "src" / "lib.rs").write_text("", encoding="utf-8")
    features = ", ".join(f'"{feature}"' for feature in CONSUMER_FEATURES)
    lines = [
        "[package]",
        'name = "published-graph-probe"',
        'version = "0.0.0"',
        'edition = "2021"',
        "",
        "[dependencies]",
        (
            f'{root[0]} = {{ path = "{root_dir.as_posix()}", version = "={root[1]}", '
            f"default-features = false, features = [{features}] }}"
        ),
    ]
    if patched:
        lines += ["", "[patch.crates-io]"]
        lines += [
            f'{name} = {{ path = "{path.as_posix()}" }}' for name, path in patched
        ]
    (probe / "Cargo.toml").write_text("\n".join(lines) + "\n", encoding="utf-8")


def member_versions(
    lockfile_text: str, member_names: set[str]
) -> dict[str, dict[str, str]]:
    """member name -> {version: source} for the workspace members a Cargo.lock resolves."""
    resolved: dict[str, dict[str, str]] = {}
    for package in tomllib.loads(lockfile_text)["package"]:
        if package["name"] in member_names:
            source = "crates.io" if "source" in package else "local"
            resolved.setdefault(package["name"], {})[package["version"]] = source
    return resolved


def duplicate_members(resolved: dict[str, dict[str, str]]) -> dict[str, dict[str, str]]:
    """The members the lockfile holds in more than one version."""
    return {name: versions for name, versions in resolved.items() if len(versions) > 1}


def check_graph(scratch: Path, workspace: Workspace, patch_missing: bool) -> int:
    root = next(
        (name, version) for name, version in workspace.members if name == ROOT_CRATE
    )
    names = {name for name, _ in workspace.members}
    root_dir = scratch / "root"
    unpack_crate(crate_path(workspace.target_dir, *root).read_bytes(), root_dir)

    patched: list[tuple[str, Path]] = []
    if patch_missing:
        for name, version in workspace.members:
            if name != ROOT_CRATE and fetch_crate(name, version) is None:
                dest = scratch / "overlay" / name
                unpack_crate(
                    crate_path(workspace.target_dir, name, version).read_bytes(), dest
                )
                patched.append((name, dest))
        print(f"Patched from the packages: {' '.join(n for n, _ in patched) or 'none'}")
    probe = scratch / "probe"
    write_probe(probe, root, root_dir, patched)

    code, output = run_cargo(["generate-lockfile"], cwd=probe)
    if code != 0:
        print(
            f"FAIL: `cargo generate-lockfile` for a consumer of {root[0]} {root[1]} exited "
            f"{code}; a pinned workspace crate is not on crates.io or no published version "
            f"satisfies a requirement:\n{output}"
        )
        return 1
    resolved = member_versions(
        (probe / "Cargo.lock").read_text(encoding="utf-8"), names
    )
    duplicates = duplicate_members(resolved)
    if duplicates:
        print(
            "FAIL: the consumer's graph resolves more than one version of a workspace crate:"
        )
        for name, versions in sorted(duplicates.items()):
            offered = ", ".join(f"{v} ({s})" for v, s in sorted(versions.items()))
            print(f"  {name}: {offered}")
        return 1

    print("Type-checking the consumer's graph (a cold compile)...")
    code, output = run_cargo(["check"], cwd=probe)
    if code != 0:
        print(f"FAIL: `cargo check` in the consumer's graph exited {code}:\n{output}")
        return 1
    print(
        f"OK: a consumer of {root[0]} {root[1]} resolves one version of each workspace "
        "crate from the registry and type-checks"
    )
    return 0


def self_test() -> None:
    """Prove the probe manifest, the lockfile reading and the duplicate rule offline."""
    with tempfile.TemporaryDirectory() as tmp:
        scratch = Path(tmp)
        crate = _synthetic_crate(
            ROOT_CRATE,
            "1.2.3",
            {"Cargo.toml": "x", "Cargo.lock": "y", "src/lib.rs": ""},
        )
        unpack_crate(crate, scratch / "root")
        if not (scratch / "root" / "src" / "lib.rs").is_file():
            sys.exit("self-test FAILED: unpack_crate dropped a source file")
        if (scratch / "root" / "Cargo.lock").exists():
            sys.exit("self-test FAILED: unpack_crate kept cargo's Cargo.lock")

        write_probe(scratch / "plain", (ROOT_CRATE, "1.2.3"), scratch / "root", [])
        plain = tomllib.loads(
            (scratch / "plain" / "Cargo.toml").read_text(encoding="utf-8")
        )
        spec = plain["dependencies"][ROOT_CRATE]
        if (
            spec["version"] != "=1.2.3"
            or spec["default-features"] is not False
            or spec["features"] != list(CONSUMER_FEATURES)
        ):
            sys.exit(f"self-test FAILED: the probe dependency is {spec!r}")
        if "patch" in plain:
            sys.exit(
                "self-test FAILED: the registry-only probe carries a [patch] table"
            )

        write_probe(
            scratch / "patched",
            (ROOT_CRATE, "1.2.3"),
            scratch / "root",
            [("par-mux", scratch / "overlay" / "par-mux")],
        )
        patched = tomllib.loads(
            (scratch / "patched" / "Cargo.toml").read_text(encoding="utf-8")
        )
        if list(patched["patch"]["crates-io"]) != ["par-mux"]:
            sys.exit("self-test FAILED: --patch-missing did not patch par-mux")

    names = {"par-mux", "par-term-emu-core"}
    lock = (
        '[[package]]\nname = "par-mux"\nversion = "1.0.0"\nsource = "registry+x"\n\n'
        '[[package]]\nname = "par-term-emu-core"\nversion = "1.0.0"\nsource = "registry+x"\n\n'
        '[[package]]\nname = "par-term-emu-core"\nversion = "1.0.1"\n\n'
        '[[package]]\nname = "serde"\nversion = "1.0.0"\n'
    )
    resolved = member_versions(lock, names)
    if "serde" in resolved:
        sys.exit("self-test FAILED: a non-member counted as a workspace crate")
    if duplicate_members(resolved) != {
        "par-term-emu-core": {"1.0.0": "crates.io", "1.0.1": "local"}
    }:
        sys.exit(
            f"self-test FAILED: duplicate detection returned {duplicate_members(resolved)!r}"
        )
    if duplicate_members(member_versions(lock.split("\n\n")[0], names)):
        sys.exit("self-test FAILED: one version of each member read as a duplicate")
    print("check_publish_graph self-test: OK")


def main() -> int:
    parser = argparse.ArgumentParser(description=(__doc__ or "").splitlines()[0])
    parser.add_argument(
        "--patch-missing",
        action="store_true",
        help="patch members missing from crates.io from their packages (local pre-release run)",
    )
    parser.add_argument(
        "--keep",
        action="store_true",
        help="leave the scratch project and print its path",
    )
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
    except ToolFailure as failure:
        print(f"error: {failure}", file=sys.stderr)
        return 2

    scratch = Path(tempfile.mkdtemp(prefix="par-term-emu-publish-graph-"))
    try:
        try:
            return check_graph(scratch, workspace, args.patch_missing)
        except (ToolFailure, OSError, tarfile.TarError) as failure:
            print(f"error: {failure}", file=sys.stderr)
            return 2
    finally:
        if args.keep:
            print(f"Scratch project kept at {scratch}")
        else:
            shutil.rmtree(scratch, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
