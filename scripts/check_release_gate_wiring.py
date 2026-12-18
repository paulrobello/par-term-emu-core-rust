#!/usr/bin/env python3
"""Release gate wiring gate.

deployment.yml must not be able to publish on a red Rust test. The job
that creates the GitHub Release, and through it the PyPI and crates.io
publish jobs, has to name the release-gate test job in its ``needs``
list. 8055b9c2 added that test job as a leaf: it ran in parallel and
happened to finish first, which is an order seen in one run and not a
dependency, so nothing kept a red test from publishing (card
01a2777b3cbc75cba3a237ff689ef5e2).

The same gate pins the publish-time checks of card 01a28736: the release
run's version-check job runs the version-train and packaged-form gates, and
publish-crates.yml runs the packaged-form check before its first
``cargo publish`` and the registry-graph check between the par-mux publish
and the root's dry run.

Reads the workflow as text (no YAML dependency, like
check_workflow_toolchains.py). Fails closed: a missing job, a ``needs``
list this cannot read (it has to stay on one line), or a gate job that
does not run the suites publish-crates.yml gates on is a broken gate
rather than a pass.
"""

from __future__ import annotations

import argparse
import re
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WORKFLOWS = Path(".github") / "workflows"
DEPLOYMENT = WORKFLOWS / "deployment.yml"
PUBLISH_CRATES = WORKFLOWS / "publish-crates.yml"

GATE_JOB = "rust-tests"
RELEASE_JOB = "github-release"
#: Jobs that publish, and so have to sit behind RELEASE_JOB.
PUBLISH_JOBS = ("publish", "publish-crates")
JOB_KEY_RE = re.compile(r"^  ([A-Za-z0-9_-]+):\s*$")
NEEDS_RE = re.compile(r"^    needs:\s*(.+?)\s*$")
TEST_COMMAND_RE = re.compile(r"^\s*(cargo test --locked \S.*)$")

VERSION_JOB = "version-check"
#: Scripts the release run's version-check job runs before any build starts.
VERSION_JOB_SCRIPTS = (
    "check_derive_version.py",
    "check_core_version.py",
    "check_package_exclude.py",
    "check_published_crates.py",
)
STALE_GATE = "check_published_crates.py"
GRAPH_GATE = "check_publish_graph.py"


def job_block(text: str, job: str) -> str | None:
    """The lines of one entry of the ``jobs`` map, or None when absent."""
    lines = text.splitlines()
    start = next(
        (index for index, line in enumerate(lines) if line.rstrip() == f"  {job}:"),
        None,
    )
    if start is None:
        return None
    end = len(lines)
    for offset in range(start + 1, len(lines)):
        line = lines[offset]
        if JOB_KEY_RE.match(line) or (line and not line[0].isspace()):
            end = offset
            break
    return "\n".join(lines[start:end])


def needs_of(block: str) -> list[str] | None:
    """The job's ``needs`` list, or None when it has none this can read."""
    for line in block.splitlines():
        match = NEEDS_RE.match(line)
        if not match:
            continue
        value = match.group(1)
        if value.startswith("[") and value.endswith("]"):
            inner = value[1:-1].strip()
            return (
                [name.strip().strip("'\"") for name in inner.split(",")]
                if inner
                else []
            )
        if "[" in value or "]" in value:
            return None
        return [value.strip().strip("'\"")]
    return None


def gated_commands(root: Path) -> list[str]:
    """The test commands publish-crates.yml gates its publish on."""
    path = root / PUBLISH_CRATES
    if not path.is_file():
        return []
    return [
        match.group(1).strip()
        for line in path.read_text(encoding="utf-8").splitlines()
        if (match := TEST_COMMAND_RE.match(line))
    ]


def code_lines(text: str) -> list[str]:
    """The workflow's lines minus whole-line comments."""
    return [line for line in text.splitlines() if not line.lstrip().startswith("#")]


def first_line(lines: list[str], needle: str) -> int | None:
    """Index of the first line containing `needle`, or None."""
    return next((i for i, line in enumerate(lines) if needle in line), None)


def check_publish_gates(root: Path, deployment: str) -> list[str]:
    """The version-train and packaged-form gates sit where the release needs them."""
    problems: list[str] = []
    version = job_block(deployment, VERSION_JOB)
    if version is None:
        problems.append(f"{DEPLOYMENT}: job {VERSION_JOB!r} is missing")
    else:
        code = "\n".join(code_lines(version))
        for script in VERSION_JOB_SCRIPTS:
            if script not in code:
                problems.append(
                    f"{DEPLOYMENT}: job {VERSION_JOB!r} does not run {script}, so a "
                    "release cut from a push to main skips that gate"
                )
    path = root / PUBLISH_CRATES
    if not path.is_file():
        return problems
    lines = code_lines(path.read_text(encoding="utf-8"))
    stale = first_line(lines, STALE_GATE)
    first_publish = first_line(lines, "cargo publish")
    if stale is None:
        problems.append(f"{PUBLISH_CRATES}: never runs {STALE_GATE}")
    elif first_publish is None:
        problems.append(f"{PUBLISH_CRATES}: has no `cargo publish` step")
    elif stale > first_publish:
        problems.append(
            f"{PUBLISH_CRATES}: {STALE_GATE} runs after the first `cargo publish`, "
            "so a stale member publishes before it is caught"
        )
    graph = first_line(lines, GRAPH_GATE)
    mux_publish = first_line(lines, "CRATE=par-mux")
    dry_run = first_line(lines, "cargo publish --dry-run")
    if graph is None:
        problems.append(f"{PUBLISH_CRATES}: never runs {GRAPH_GATE}")
    elif mux_publish is None or dry_run is None:
        problems.append(
            f"{PUBLISH_CRATES}: the par-mux publish step or the root dry run is "
            f"missing, so the placement of {GRAPH_GATE} cannot be checked"
        )
    elif not mux_publish < graph < dry_run:
        problems.append(
            f"{PUBLISH_CRATES}: {GRAPH_GATE} has to run after the par-mux publish and "
            "before the root's dry run, where the registry holds every pinned member"
        )
    return problems


def check(root: Path) -> list[str]:
    """Return the list of problems found under `root` (empty when wired)."""
    path = root / DEPLOYMENT
    if not path.is_file():
        return [f"{DEPLOYMENT}: missing"]
    text = path.read_text(encoding="utf-8")
    problems: list[str] = []

    gate = job_block(text, GATE_JOB)
    release = job_block(text, RELEASE_JOB)
    for job, block in ((GATE_JOB, gate), (RELEASE_JOB, release)):
        if block is None:
            problems.append(f"{DEPLOYMENT}: job {job!r} is missing")

    commands = gated_commands(root)
    if not commands:
        problems.append(
            f"{PUBLISH_CRATES}: no `cargo test --locked` command found for the gate to mirror"
        )
    elif gate is not None:
        for command in commands:
            if command not in gate:
                problems.append(
                    f"{DEPLOYMENT}: job {GATE_JOB!r} does not run `{command}`, "
                    f"which {PUBLISH_CRATES} gates its publish on"
                )

    if release is not None:
        needs = needs_of(release)
        if needs is None:
            problems.append(
                f"{DEPLOYMENT}: job {RELEASE_JOB!r} has no needs list this check can "
                "read (keep it on one line)"
            )
        elif GATE_JOB not in needs:
            problems.append(
                f"{DEPLOYMENT}: job {RELEASE_JOB!r} needs {needs}, which does not name "
                f"{GATE_JOB!r}: a red test job would not stop the release"
            )

    for job in PUBLISH_JOBS:
        block = job_block(text, job)
        if block is None:
            problems.append(
                f"{DEPLOYMENT}: publish job {job!r} is missing (update PUBLISH_JOBS in "
                "check_release_gate_wiring.py if it was renamed)"
            )
            continue
        needs = needs_of(block)
        if needs is None:
            problems.append(
                f"{DEPLOYMENT}: publish job {job!r} has no needs list this check can "
                "read (keep it on one line)"
            )
        elif RELEASE_JOB not in needs:
            problems.append(
                f"{DEPLOYMENT}: publish job {job!r} needs {needs}, which does not name "
                f"{RELEASE_JOB!r}"
            )

    if gate is not None:
        needs = needs_of(gate)
        if needs is None:
            problems.append(
                f"{DEPLOYMENT}: job {GATE_JOB!r} has no needs list this check can read"
            )
        elif RELEASE_JOB in needs:
            problems.append(
                f"{DEPLOYMENT}: job {GATE_JOB!r} needs {RELEASE_JOB!r}: the gate would "
                "wait for what it is meant to gate"
            )
    problems += check_publish_gates(root, text)
    return problems


DEPLOYMENT_FIXTURE = """\
on:
  workflow_dispatch:

jobs:
  version-check:
    runs-on: ubuntu-latest
    steps:
      - name: Check workspace version train
        run: |
          python3 scripts/check_derive_version.py
          python3 scripts/check_core_version.py
          python3 scripts/check_package_exclude.py
      - name: Check packaged crates against crates.io
        run: python3 scripts/check_published_crates.py
  rust-tests:
    name: Rust tests (release gate)
    runs-on: ubuntu-latest
    needs: [version-check]
    steps:
      - name: Run release-gate Rust tests
        run: |
          cargo test --locked --lib --no-default-features
          cargo test --locked -p par-term-emu-core --lib --no-default-features
          cargo test --locked -p par-mux --lib --no-default-features --features mux
  build:
    runs-on: ubuntu-latest
    needs: [version-check]
  github-release:
    name: Create GitHub Release
    runs-on: ubuntu-latest
    needs: [build, rust-tests]
  publish:
    name: Publish to PyPI
    needs: [github-release]
    runs-on: ubuntu-latest
  publish-crates:
    name: Publish to crates.io
    needs: [github-release]
    uses: ./.github/workflows/publish-crates.yml
"""

PUBLISH_CRATES_FIXTURE = """\
on:
  workflow_call:
jobs:
  publish:
    runs-on: ubuntu-latest
    steps:
      # A comment naming cargo publish must not count as the first publish.
      - name: Check packaged crates
        run: python3 scripts/check_published_crates.py
      - name: Run Rust tests
        run: |
          cargo test --locked --lib --no-default-features
          cargo test --locked -p par-term-emu-core --lib --no-default-features
          cargo test --locked -p par-mux --lib --no-default-features --features mux
      - name: Publish derive
        run: cargo publish --manifest-path derive/Cargo.toml
      - name: Publish par-mux
        run: |
          CRATE=par-mux
          cargo publish -p "$CRATE"
      - name: Type-check the registry graph
        run: python3 scripts/check_publish_graph.py
      - name: Dry run publish
        run: cargo publish --dry-run --no-verify
      - name: Publish to crates.io
        run: cargo publish --no-verify
"""

#: (name, old, new) applied to the fixture deployment.
MUTATIONS = (
    (
        "rust-tests removed from github-release's needs list",
        "needs: [build, rust-tests]",
        "needs: [build]",
    ),
    (
        "github-release's needs list removed",
        "    needs: [build, rust-tests]\n",
        "",
    ),
    (
        "github-release's needs list split across lines",
        "needs: [build, rust-tests]",
        "needs: [build,\n      rust-tests]",
    ),
    ("the rust-tests job renamed", "  rust-tests:\n", "  rust-tests-renamed:\n"),
    (
        "the gate stops running a suite publish-crates gates on",
        (
            "          cargo test --locked -p par-mux --lib --no-default-features "
            "--features mux\n"
        ),
        "",
    ),
    (
        "publish stops needing github-release",
        "    needs: [github-release]\n    runs-on",
        "    runs-on",
    ),
    (
        "publish-crates stops needing github-release",
        "    needs: [github-release]\n    uses:",
        "    uses:",
    ),
    (
        "the gate waits on the job it gates",
        "    needs: [version-check]\n    steps:",
        "    needs: [github-release]\n    steps:",
    ),
    (
        "version-check stops running the derive version gate",
        "          python3 scripts/check_derive_version.py\n",
        "",
    ),
    (
        "version-check stops running the packaged-form check",
        "        run: python3 scripts/check_published_crates.py\n",
        "        run: echo skipped\n",
    ),
)

#: (name, old, new) applied to the fixture publish-crates workflow.
PUBLISH_MUTATIONS = (
    (
        "the packaged-form check removed from the publish workflow",
        "        run: python3 scripts/check_published_crates.py\n",
        "        run: echo skipped\n",
    ),
    (
        "the packaged-form check moved after the first cargo publish",
        (
            "      - name: Check packaged crates\n"
            "        run: python3 scripts/check_published_crates.py\n"
        ),
        "",
    ),
    (
        "the registry graph check removed",
        "        run: python3 scripts/check_publish_graph.py\n",
        "        run: echo skipped\n",
    ),
    (
        "the registry graph check moved ahead of the par-mux publish",
        "      - name: Publish par-mux\n",
        (
            "      - name: Type-check the registry graph\n"
            "        run: python3 scripts/check_publish_graph.py\n"
            "      - name: Publish par-mux\n"
        ),
    ),
    (
        "the registry graph check moved after the root dry run",
        "      - name: Dry run publish\n",
        (
            "      - name: Dry run publish\n"
            "        run: cargo publish --dry-run --no-verify\n"
            "      - name: Late graph check\n"
            "        run: python3 scripts/check_publish_graph.py\n"
            "      - name: Stray\n"
        ),
    ),
)


def _write(
    root: Path, deployment: str, publish_crates: str = PUBLISH_CRATES_FIXTURE
) -> None:
    (root / WORKFLOWS).mkdir(parents=True)
    (root / DEPLOYMENT).write_text(deployment, encoding="utf-8")
    (root / PUBLISH_CRATES).write_text(publish_crates, encoding="utf-8")


def self_test() -> None:
    """Prove the gate is green when wired and red, by name, for each mutation."""
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        _write(root, DEPLOYMENT_FIXTURE)
        problems = check(root)
        if problems:
            sys.exit(f"self-test FAILED: the wired fixture reported {problems}")
    print("wired fixture: no problem")
    for name, old, new in MUTATIONS:
        if old not in DEPLOYMENT_FIXTURE:
            sys.exit(f"self-test is stale: mutation {name!r} no longer applies")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write(root, DEPLOYMENT_FIXTURE.replace(old, new))
            problems = check(root)
            if not problems:
                sys.exit(f"self-test FAILED: mutation {name!r} was not reported")
            print(f'mutation "{name}": {problems[0]}')
    for name, old, new in PUBLISH_MUTATIONS:
        mutated = PUBLISH_CRATES_FIXTURE.replace(old, new)
        if old not in PUBLISH_CRATES_FIXTURE or mutated == PUBLISH_CRATES_FIXTURE:
            sys.exit(f"self-test is stale: mutation {name!r} no longer applies")
        if "moved after the first cargo publish" in name:
            mutated += (
                "      - name: Late check\n"
                "        run: python3 scripts/check_published_crates.py\n"
            )
        if "moved after the root dry run" in name:
            mutated = mutated.replace(
                "      - name: Type-check the registry graph\n"
                "        run: python3 scripts/check_publish_graph.py\n",
                "",
                1,
            )
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write(root, DEPLOYMENT_FIXTURE, mutated)
            problems = check(root)
            if not problems:
                sys.exit(f"self-test FAILED: mutation {name!r} was not reported")
            print(f'mutation "{name}": {problems[0]}')
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        _write(root, DEPLOYMENT_FIXTURE, "on:\n  workflow_call:\njobs: {}\n")
        if not check(root):
            sys.exit(
                "self-test FAILED: a publish workflow with no tests must fail closed"
            )
        print("publish-crates without test commands: reported")
    print("check_release_gate_wiring self-test: OK")


def main() -> None:
    parser = argparse.ArgumentParser(description="Release gate wiring gate")
    parser.add_argument(
        "--self-test", action="store_true", help="run the gate's own regression cases"
    )
    args = parser.parse_args()
    if args.self_test:
        self_test()
        return
    problems = check(ROOT)
    if problems:
        for problem in problems:
            print(f"ERROR: {problem}", file=sys.stderr)
        sys.exit(1)
    print(
        f"deployment.yml: {RELEASE_JOB} needs {GATE_JOB}, the publish jobs need "
        f"{RELEASE_JOB}, and {GATE_JOB} runs the suites {PUBLISH_CRATES} gates on"
    )


if __name__ == "__main__":
    main()
