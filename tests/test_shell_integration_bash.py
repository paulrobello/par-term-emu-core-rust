"""The bash shell integration, driven through a real interactive bash.

Needs only the standard library: the script's output is read straight from
the PTY.
"""

import os
import select
import shutil
import sys
import time
from pathlib import Path

import pytest

pytestmark = pytest.mark.skipif(
    sys.platform == "win32", reason="needs a Unix PTY and bash"
)

SCRIPT = (
    Path(__file__).resolve().parent.parent
    / "shell_integration"
    / "par_term_emu_core_rust_shell_integration.bash"
)
PROMPT_END = b"\x1b]133;B\x07"
BASHES = sorted(
    {p for p in ("/bin/bash", shutil.which("bash")) if p and os.path.exists(p)}
)


def _read_prompt(fd: int) -> bytes:
    """Read until a decorated prompt has been drawn."""
    out = b""
    deadline = time.monotonic() + 15
    while PROMPT_END not in out:
        if time.monotonic() > deadline:
            raise AssertionError(f"no prompt within 15 s: {out!r}")
        if select.select([fd], [], [], 0.05)[0]:
            out += os.read(fd, 65536)
    return out


def _session(bash: str, home: Path, before: str, lines: list[str]) -> list[bytes]:
    """Run each line at its own prompt and return what each one produced."""
    import pty

    rc = home / "rc"
    rc.write_text(f'PS1="$ "\n{before}\nsource "{SCRIPT}"\n')
    pid, fd = pty.fork()
    if pid == 0:
        os.execve(
            bash,
            ["bash", "--noprofile", "--rcfile", str(rc), "-i"],
            {
                "HOME": str(home),
                "TERM": "xterm-256color",
                "PATH": "/usr/bin:/bin",
                "HISTFILE": str(home / "history"),
            },
        )
    try:
        _read_prompt(fd)
        results = []
        for line in lines:
            os.write(fd, line.encode() + b"\n")
            results.append(_read_prompt(fd))
        return results
    finally:
        os.close(fd)
        os.waitpid(pid, 0)


@pytest.mark.parametrize("bash", BASHES)
@pytest.mark.parametrize(
    "before",
    ["", "PROMPT_COMMAND='PS1=\"theme$ \"'"],
    ids=["plain", "existing-prompt-command"],
)
def test_command_executed_precedes_output(
    bash: str, before: str, tmp_path: Path
) -> None:
    ran, failed, empty = _session(
        bash, tmp_path, before, ["echo OUT-$((1+1))", "false", ""]
    )

    marker = b"\x1b]133;C;echo OUT-$((1+1))\x07"
    assert marker in ran, ran
    assert ran.index(marker) < ran.index(b"OUT-2\r\n")
    assert ran.index(b"OUT-2\r\n") < ran.index(b"\x1b]133;D;0\x07")
    assert ran.count(b"\x1b]133;C;") == 1

    assert b"\x1b]133;C;false\x07" in failed, failed
    assert b"\x1b]133;D;1\x07" in failed, failed

    # An empty line has no command to name.
    assert b"\x1b]133;C;\x07" in empty, empty
    assert empty.count(b"\x1b]133;C;") == 1
