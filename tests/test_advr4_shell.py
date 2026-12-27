"""Shell integration findings of adversarial round 4, driven through real shells.

A shell that is not installed is skipped.
"""

import glob
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

from test_advr3_shell import (
    BASHES,
    FISH,
    PROMPT_END,
    SCRIPTS,
    SI,
    ZSH,
    Shell,
    _bash_rc,
    _major_minor,
    _write_bash_rc,
    _zsh_rc,
)

pytestmark = pytest.mark.skipif(sys.platform == "win32", reason="needs a Unix PTY")

ALL_BASHES = sorted({*BASHES, *glob.glob("/opt/bashes/*/bin/bash")})
ARRAY_BASHES = [b for b in ALL_BASHES if _major_minor(b) >= (5, 1)]
PS0_BASHES = [b for b in ALL_BASHES if _major_minor(b) >= (4, 4)]
BASH_PREEXEC = os.environ.get("BASH_PREEXEC_SH", "/opt/bash-preexec/bash-preexec.sh")
PROMPT_START = b"\x1b]133;A\x07"


def _run(
    shell: str, home: Path, rc: str, lines: list[str]
) -> tuple[bytes, list[bytes]]:
    """The startup output and what each line, then a closing one, produced."""
    sh = Shell(shell, home, rc)
    try:
        start = sh.read_until(PROMPT_END)
        return start, [sh.run(line) for line in [*lines, "echo EN''D"]]
    finally:
        sh.close()


def _marks(out: bytes, kind: bytes) -> list[bytes]:
    return re.findall(rb"\x1b\]133;" + kind + rb"(?:;([^\x07]*))?\x07", out)


def _one_of_each_per_prompt(out: bytes) -> None:
    prompts = out.split(PROMPT_START)[1:]
    assert prompts, out
    assert [p.count(PROMPT_END) for p in prompts] == [1] * len(prompts), out


# f-18
@pytest.mark.parametrize("bash", ALL_BASHES)
def test_bash_marks_are_whole_under_xtrace(bash: str, tmp_path: Path) -> None:
    sh = Shell(bash, tmp_path, _bash_rc())
    try:
        sh.read_until(PROMPT_END)
        # The trace of PS1 holds the marks, so wait for output instead.
        lines = ["set -x", "false", "(exit 5)", "par_term_emu_set_user_var k v"]
        os.write(sh.fd, "\n".join([*lines, "set +x", "echo EN''D", ""]).encode())
        seen = sh.read_until(b"END\r\n")
    finally:
        sh.close()

    assert {b"1", b"5"} <= set(_marks(seen, b"D")), seen
    assert b"\x1b]1337;SetUserVar=k=dg==\x07" in seen, seen


# f-09
@pytest.mark.parametrize("shell", ALL_BASHES + ([ZSH] if ZSH else []))
def test_user_var_is_not_split_on_ifs(shell: str, tmp_path: Path) -> None:
    if shell.endswith("zsh"):
        rc = _zsh_rc("setopt shwordsplit")
    else:
        rc = _bash_rc()
    _, outs = _run(shell, tmp_path, rc, ["IFS=':='; par_term_emu_set_user_var k abcd"])

    assert b"\x1b]1337;SetUserVar=k=YWJjZA==\x07" in outs[0], outs[0]
