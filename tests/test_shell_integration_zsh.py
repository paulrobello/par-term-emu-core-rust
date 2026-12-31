"""The zsh shell integration, driven through a real interactive zsh."""

import os
import re
import select
import shutil
import sys
import time
from pathlib import Path
from urllib.parse import unquote_to_bytes

import pytest
from conftest import WAIT, needs_en_us_utf8

ZSH = shutil.which("zsh")

pytestmark = pytest.mark.skipif(
    sys.platform == "win32" or ZSH is None, reason="needs a Unix PTY and zsh"
)

SCRIPT = (
    Path(__file__).resolve().parent.parent
    / "shell_integration"
    / "par_term_emu_core_rust_shell_integration.zsh"
)
PROMPT_END = b"\x1b]133;B\x07"


def _read_prompt(fd: int) -> bytes:
    """Read until a decorated prompt has been drawn."""
    out = b""
    deadline = time.monotonic() + WAIT
    while PROMPT_END not in out:
        if time.monotonic() > deadline:
            raise AssertionError(f"no prompt within {WAIT:.0f} s: {out!r}")
        if select.select([fd], [], [], 0.05)[0]:
            out += os.read(fd, 65536)
    return out


def _session(
    home: Path,
    before: str,
    lines: list[str],
    locale: str = "en_US.UTF-8",
    after: str = "",
) -> list[bytes]:
    """Return what the first prompt and then each line produced."""
    import pty

    assert ZSH is not None
    (home / ".zshrc").write_text(f'PS1="$ "\n{before}\nsource "{SCRIPT}"\n{after}\n')
    pid, fd = pty.fork()
    if pid == 0:
        os.execve(
            ZSH,
            ["zsh", "-d", "-i"],
            {
                "HOME": str(home),
                "ZDOTDIR": str(home),
                "TERM": "xterm-256color",
                "PATH": "/usr/bin:/bin",
                "LC_ALL": locale,
            },
        )
    try:
        results = [_read_prompt(fd)]
        for line in lines:
            os.write(fd, line.encode() + b"\n")
            results.append(_read_prompt(fd))
        return results
    finally:
        os.close(fd)
        os.waitpid(pid, 0)


HOSTILE_DIRS = [
    "a\x1b]52;c;SEk=\x07b",
    "c#1",
    "q?x",
    "a%20b",
    "with space",
    "caf\u00e9 \u65e5\u672c",
    "c1\u009d52;c;SEk=\u009c",
]


@pytest.mark.parametrize("locale", ["C", "en_US.UTF-8"])
@pytest.mark.parametrize("options", ["", "setopt ksharrays"])
@pytest.mark.parametrize("name", HOSTILE_DIRS)
def test_working_directory_is_percent_encoded(
    locale: str, options: str, name: str, tmp_path: Path
) -> None:
    home = Path(os.path.realpath(tmp_path))
    target = home / name
    target.mkdir()
    (home / "link").symlink_to(target)
    before = f'{options}\ncd "$HOME/link" && cd -P .'
    (seen,) = _session(home, before, [], locale)

    assert b"\x1b]52;" not in seen, seen
    url = seen.rsplit(b"\x1b]7;file://", 1)[1].split(b"\x07", 1)[0]
    assert all(0x20 < byte < 0x7F for byte in url), url
    assert b"#" not in url and b"?" not in url, url
    assert unquote_to_bytes(url[url.index(b"/") :]).decode() == str(target)


@needs_en_us_utf8
def test_command_text_cannot_end_its_marker(tmp_path: Path) -> None:
    _, ran, user_var = _session(
        tmp_path,
        "",
        [
            "echo 'w\x16\tx\x16\x07\x16\x1b]52;c;SEk=\x16\x07y\u009dz\u00e9\u65e5\u672c' >/dev/null",
            "par_term_emu_set_user_var $'k\\a\\e]52;c;SEk=\\a' v",
        ],
    )
    marker = ran.split(b"\x1b]133;C;", 1)[1].split(b"\x07", 1)[0]
    assert marker == "echo 'w x]52;c;SEk=yz\u00e9\u65e5\u672c' >/dev/null".encode(), ran
    assert b"\x1b]1337;SetUserVar=k]52;c;SEk==dg==\x07" in user_var, user_var


@pytest.mark.parametrize("options", ["", "setopt ksharrays"])
def test_existing_hooks_are_kept(options: str, tmp_path: Path) -> None:
    hooks = f"""{options}
a() {{ :; }}; b() {{ print ran-b; }}; c() {{ :; }}; d() {{ print ran-d; }}
precmd_functions=(a b)
preexec_functions=(c d)"""
    first, ran = _session(tmp_path, hooks, ["true"])

    assert b"ran-b\r\n" in first, first
    assert b"ran-b\r\n" in ran and b"ran-d\r\n" in ran, ran
    assert b"\x1b]133;C;true\x07" in ran, ran


@needs_en_us_utf8
@pytest.mark.parametrize("variable", ["LANG", "LC_CTYPE"])
def test_encoding_leaves_an_unset_locale_alone(variable: str, tmp_path: Path) -> None:
    import pty

    (tmp_path / ".zshrc").write_text(f'PS1="$ "\nsource "{SCRIPT}"\n')
    pid, fd = pty.fork()
    if pid == 0:
        assert ZSH is not None
        os.execve(
            ZSH,
            ["zsh", "-d", "-i"],
            {
                "HOME": str(tmp_path),
                "TERM": "xterm-256color",
                "PATH": "/usr/bin:/bin",
                variable: "en_US.UTF-8",
            },
        )
    try:
        _read_prompt(fd)
        os.write(fd, b"true\n")
        _read_prompt(fd)
        os.write(fd, b"x=$'\\xc3\\xa9'; echo \"LEN=${#x}\"\n")
        seen = _read_prompt(fd)
    finally:
        os.close(fd)
        os.waitpid(pid, 0)
    assert b"LEN=1\r\n" in seen, seen


# Stand-in that wraps PS1 the way WezTerm's and iTerm2's zsh scripts do: a
# precmd hook wraps it, a preexec hook puts the saved one back if unchanged. Its
# marks end with ST, not BEL: PROMPT_END must be the integration's own mark only.
_WRAPPER = r"""
w_run=
w_pre() { if [[ "$w_run" != 0 ]]; then w_save="$PS1"; PS1=$'%{\e]133;P;k=i\e\\%}'$PS1$'%{\e]133;B\e\\%}'; w_check="$PS1"; fi; w_run=0 }
w_exec() { if [[ -n "${w_save+1}" && "${w_check-}" == "$PS1" ]]; then PS1="$w_save"; unset w_save; fi; w_run=1 }
precmd_functions+=(w_pre)
preexec_functions+=(w_exec)
"""


@pytest.mark.parametrize("options", ["", "setopt ksharrays nounset"])
@pytest.mark.parametrize("where", ["before", "after"])
def test_prompt_keeps_its_size_beside_another_marking_script(
    where: str, options: str, tmp_path: Path
) -> None:
    # nounset would stop the stand-in itself on its unset variables
    other = "w_save= w_check=\n" + _WRAPPER if options else _WRAPPER
    rc = f"{options}\n{other if where == 'before' else ''}"
    lines = ["true"] * 4 + [""] * 4 + ["echo SIZE-DONE"]
    after = other if where == "after" else ""
    results = _session(tmp_path, rc, lines, after=after)

    # One result per prompt, the first one included
    assert [r.count(PROMPT_END) for r in results] == [1] * (len(lines) + 1), results
    stream = b"".join(results)
    drawn = re.findall(rb"\x1b\]7;file://[^\x07]*\x07(.*?)\n", stream, re.DOTALL)
    sizes = [len(p) for p in drawn]
    # The last prompt has no input line yet
    assert len(sizes) == len(lines), stream
    assert len(set(sizes[2:4])) == 1, sizes
    assert len(set(sizes[5:8])) == 1, sizes
