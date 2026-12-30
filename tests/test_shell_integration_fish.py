"""The fish shell integration, driven through fish when it is installed."""

import shutil
import subprocess
import sys
from pathlib import Path

import pytest
from conftest import WAIT
from test_advr3_shell import FISH_NATIVE_MARKS, _Fish

FISH = shutil.which("fish")

pytestmark = pytest.mark.skipif(
    sys.platform == "win32" or FISH is None, reason="needs fish"
)

SCRIPT = (
    Path(__file__).resolve().parent.parent
    / "shell_integration"
    / "par_term_emu_core_rust_shell_integration.fish"
)


@pytest.mark.parametrize(
    "mode_prompt",
    ["function fish_mode_prompt; end", "function fish_mode_prompt; echo -n M; end"],
    ids=["no-mode-prompt", "mode-prompt"],
)
def test_prompt_text_is_passed_through(mode_prompt: str, tmp_path: Path) -> None:
    assert FISH is not None
    setup = "; ".join(
        [
            r"function fish_prompt; echo 'x\e]52;c;SEk=\a %s'; echo -n '> '; end",
            mode_prompt,
            f"source '{SCRIPT}'",
            "fish_prompt",
        ]
    )
    out = subprocess.run(
        [FISH, "--no-config", "-i", "-c", setup],
        env={"HOME": str(tmp_path), "TERM": "xterm-256color", "PATH": "/usr/bin:/bin"},
        capture_output=True,
        timeout=WAIT,
        check=True,
    ).stdout

    assert b"x\\e]52;c;SEk=\\a %s\n> \x1b]133;B\x07" in out, out
    assert b"\x1b]52;" not in out, out


ACTIVATE = (
    "functions -c fish_prompt _old_fish_prompt; "
    "function fish_prompt; echo -n '(v) '; _old_fish_prompt; end"
)
DEACTIVATE = (
    "functions -e fish_prompt; functions -c _old_fish_prompt fish_prompt; "
    "functions -e _old_fish_prompt"
)


# r3-embed-07
@pytest.mark.timeout(90)  # CI's --timeout=5 overrides the ini limit
@pytest.mark.parametrize(
    "mode",
    [
        "",
        "function fish_mode_prompt; echo -n M; end",
        "set -g fish_key_bindings fish_vi_key_bindings",
    ],
    ids=["default", "mode-prompt", "vi"],
)
@pytest.mark.parametrize(
    "changes",
    [
        ["source ~/.config/fish/config.fish"],
        ["function fish_prompt; echo -n 'new> '; end"],
        ["function fish_mode_prompt; echo -n N; end"],
        ["function fish_mode_prompt; end"],
        [ACTIVATE, DEACTIVATE],
    ],
    ids=["source-again", "prompt", "mode-new", "mode-empty", "activate"],
)
def test_marks_survive_a_replaced_prompt(
    mode: str, changes: list[str], tmp_path: Path
) -> None:
    if FISH_NATIVE_MARKS:
        pytest.skip("fish sends these marks itself")
    rc = tmp_path / ".config" / "fish" / "config.fish"
    rc.parent.mkdir(parents=True)
    rc.write_text(
        f"{mode}\nfunction fish_prompt; echo -n '> '; end\nsource '{SCRIPT}'\n"
    )
    sh = _Fish(tmp_path)
    try:
        sh.settle(lambda out: b"133;B\x07" in out)
        for change in changes:
            sh.run_line(change)
            # The first prompt after a change can lack its marks.
            sh.run_line("true")
            for _ in range(2):
                seen = sh.send(b"true\r").split(b"133;D", 1)[1]
                assert seen.count(b"\x1b]133;A\x07") == 1, (change, seen)
                assert seen.count(b"\x1b]133;B\x07") == 1, (change, seen)
    finally:
        sh.close()


# r3-embed-07: a wrapper that calls its copy of ours only some of the time.
@pytest.mark.timeout(90)  # CI's --timeout=5 overrides the ini limit
@pytest.mark.parametrize(
    "mode",
    ["", "function fish_mode_prompt; echo -n M; end"],
    ids=["default", "mode-prompt"],
)
def test_rewrapping_a_conditional_wrapper_does_not_recurse(
    mode: str, tmp_path: Path
) -> None:
    if FISH_NATIVE_MARKS:
        pytest.skip("fish sends these marks itself")
    rc = tmp_path / ".config" / "fish" / "config.fish"
    rc.parent.mkdir(parents=True)
    rc.write_text(
        f"{mode}\nfunction fish_prompt; echo -n 'in> '; end\nsource '{SCRIPT}'\n"
    )
    wrapper = (
        "functions -c fish_prompt _old; function fish_prompt; "
        "if set -q SHORT; echo -n 'min> '; else; echo -n '(w) '; _old; end; end; "
        "set -g SHORT 1"
    )
    sh = _Fish(tmp_path)
    try:
        sh.settle(lambda out: b"133;B\x07" in out)
        sh.run_line(wrapper)
        sh.run_line("true")
        sh.run_line("set -e SHORT")
        for _ in range(2):
            seen = sh.send(b"true\r").split(b"133;D", 1)[1]
            assert b"(w) in> " in seen, seen
            assert seen.count(b"\x1b]133;A\x07") == 1, seen
            assert seen.count(b"\x1b]133;B\x07") == 1, seen
    finally:
        sh.close()
