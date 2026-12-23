"""The fish shell integration, driven through fish when it is installed."""

import shutil
import subprocess
import sys
from pathlib import Path

import pytest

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
        timeout=15,
        check=True,
    ).stdout

    assert b"x\\e]52;c;SEk=\\a %s\n> \x1b]133;B\x07" in out, out
    assert b"\x1b]52;" not in out, out
