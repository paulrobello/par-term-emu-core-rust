"""Shell integration findings of adversarial round 7, driven through real shells.

A shell that is not installed is skipped.
"""

import base64
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

import pytest
from conftest import WAIT
from test_advr3_shell import (
    FISH,
    PROMPT_END,
    SCRIPTS,
    SI,
    ZSH,
    Shell,
    _bash_rc,
    _major_minor,
    _zsh_rc,
)
from test_advr4_shell import ALL_BASHES, PROMPT_START, _marks, _run

pytestmark = pytest.mark.skipif(sys.platform == "win32", reason="needs a Unix PTY")

NOT_INSTALLED = b"Shell Integration not installed"
ZSHES = [ZSH] if ZSH else []


def _two_commands(shell: str, home: Path, rc: str) -> bytes:
    """Everything a shell that marks no prompt prints around two commands."""
    sh = Shell(shell, home, rc)
    try:
        os.write(sh.fd, b"echo AL''IVE\n")
        seen = sh.read_until(b"ALIVE\r\n")
        os.write(sh.fd, b"echo DO''NE\n")
        return seen + sh.read_until(b"DONE\r\n")
    finally:
        sh.close()


# r7-embed-08
@pytest.mark.parametrize("shell", ALL_BASHES + ZSHES)
def test_readonly_ps1_is_not_installed(shell: str, tmp_path: Path) -> None:
    if shell.endswith("zsh"):
        rc = _zsh_rc("typeset -r PS1='%# '")
    else:
        rc = _bash_rc("readonly PS1")
    seen = _two_commands(shell, tmp_path, rc)

    assert seen.count(NOT_INSTALLED) == 1, seen
    assert b"PS1 is readonly" in seen, seen
    assert b"variable" not in seen and b"\x1b]133;" not in seen, seen


@pytest.mark.parametrize("bash", ALL_BASHES)
@pytest.mark.parametrize("opts", ["", "set -eu"])
def test_bash_readonly_ps0_still_marks_each_command(
    bash: str, opts: str, tmp_path: Path
) -> None:
    rc = _bash_rc(f"{opts}\nPS0=''\nreadonly PS0")
    start, (ran, failed, _) = _run(
        bash, tmp_path, rc, ["echo OUT-$((1+1))", "(exit 7) && :"]
    )

    # Below 4.4 bash does not print PS0, so there is nothing to say
    said = 1 if _major_minor(bash) >= (4, 4) else 0
    assert start.count(b"PS0 is readonly") == said, start
    assert b"readonly variable" not in start + ran + failed, start + ran + failed
    assert b"PS0 is readonly" not in ran + failed, ran + failed
    mark = b"\x1b]133;C;echo OUT-$((1+1))\x07"
    assert ran.index(mark) < ran.index(b"OUT-2\r\n"), ran
    assert _marks(ran, b"D") == [b"0"] and _marks(failed, b"D") == [b"7"]
    assert PROMPT_START in ran and len(_marks(ran, b"C")) == 1, ran


# r7-embed-10
@pytest.mark.parametrize("bash", ALL_BASHES)
@pytest.mark.parametrize(
    "opts",
    [
        "",
        "set -eu",
        "set -E\ntrap 'echo E''RR' ERR",
        "set -T\ntrap 'kept=1' RETURN",
    ],
    ids=["plain", "errexit", "err-trap", "return-trap"],
)
def test_bash_generate_ps1_sees_the_status(
    bash: str, opts: str, tmp_path: Path
) -> None:
    before = f'{opts}\npar_term_emu_generate_ps1() {{ PS1="[$?] $ "; }}'
    _, (failed, ok, trap, _) = _run(
        bash,
        tmp_path,
        _bash_rc(before),
        ["(exit 7) && :", "true", "trap -p RETURN"],
    )

    assert b"[7] $ " in failed and b"[0] $ " in ok, failed + ok
    assert _marks(failed, b"D") == [b"7"], failed
    assert b"ERR\r\n" not in failed + ok, failed + ok
    if "RETURN" in opts:
        assert b"kept=1" in trap, trap


@pytest.mark.parametrize("bash", ALL_BASHES)
def test_bash_generate_ps1_does_not_add_an_err_trap_run(
    bash: str, tmp_path: Path
) -> None:
    before = (
        "set -E\ntrap 'echo E''RR' ERR\n"
        'par_term_emu_generate_ps1() { PS1="[$?] $ "; }'
    )
    _, (failed, _) = _run(bash, tmp_path, _bash_rc(before), ["false"])

    assert failed.count(b"ERR\r\n") == 1 and b"[1] $ " in failed, failed


# r7-embed-07
@pytest.mark.skipif(ZSH is None, reason="needs zsh")
def test_zsh_precmd_hooks_never_see_the_marks(tmp_path: Path) -> None:
    assert ZSH is not None
    hook = (
        "pfx() {\n"
        "  [[ $PS1 == *133\\;* ]] && print -r -- SE''EN\n"
        '  [[ $PS1 == "(env) "* ]] || PS1="(env) $PS1"\n'
        "}\n"
        "precmd_functions+=(pfx)"
    )
    sh = Shell(ZSH, tmp_path, _zsh_rc(hook))
    try:
        outs = [sh.read_until(PROMPT_END)]
        outs += [sh.run(line) for line in ["true", "", ""]]
        for _ in range(2):
            # ^G (send-break) drops the line as ^C does, and runs no preexec
            # either. zsh under load can lose a ^C, with or without the script.
            os.write(sh.fd, b"abc\x07")
            outs.append(sh.read_until(PROMPT_END))
        outs.append(sh.run("true"))
    finally:
        sh.close()

    for out in outs:
        assert b"SEEN" not in out and out.count(b"(env) ") == 1, outs


# r7-embed-05
def _readme_user_vars(language: str) -> str:
    text = (SI / "README.md").read_text()
    blocks = re.findall(rf"```{language}\n(.*?)```", text, re.DOTALL)
    (block,) = [b for b in blocks if "git branch --show-current" in b]
    return block


def _user_vars(out: bytes) -> dict[str, str]:
    """The last value of each user variable in the output."""
    found = re.findall(rb"\x1b\]1337;SetUserVar=([^=]*)=([^\x07]*)\x07", out)
    return {k.decode(): base64.b64decode(v).decode() for k, v in found}


@pytest.mark.parametrize("shell", ["bash", "zsh", "fish"])
def test_readme_user_vars_example(shell: str, tmp_path: Path) -> None:
    exe = {"bash": shutil.which("bash"), "zsh": ZSH, "fish": FISH}[shell]
    git = shutil.which("git", path="/usr/bin:/bin")
    if exe is None or git is None:
        pytest.skip(f"needs {shell} and git")
    repo = tmp_path / "repo"
    subprocess.run([git, "init", "-q", str(repo)], check=True, timeout=WAIT)
    subprocess.run(
        [git, "-C", str(repo), "symbolic-ref", "HEAD", "refs/heads/topic"],
        check=True,
        timeout=WAIT,
    )

    block = _readme_user_vars("fish" if shell == "fish" else "bash")
    script = tmp_path / "vars"
    calls = [
        "cd repo",
        "export VIRTUAL_ENV='/x/a b c/env'",
        "par_term_emu_print_user_vars",
        "cd ..",
        "unset VIRTUAL_ENV",
        "par_term_emu_print_user_vars",
    ]
    if shell == "fish":
        calls[1] = "set -gx VIRTUAL_ENV '/x/a b c/env'"
        calls[4] = "set -e VIRTUAL_ENV"
    # The integration installs in an interactive shell only; its setter is all
    # the example needs
    source = SCRIPTS[shell].read_text()
    if shell == "fish":
        setter = re.search(
            r"^ *function par_term_emu_set_user_var\n.*?^  end$",
            source,
            re.MULTILINE | re.DOTALL,
        )
        strip = "function par_term_emu_strip_controls; echo $argv; end"
    else:
        setter = re.search(
            r"^ *(?:function )?par_term_emu_set_user_var\(\) \{.*?^ *\}$",
            source,
            re.MULTILINE | re.DOTALL,
        )
        name = "__par_term_emu" if shell == "bash" else "par_term_emu"
        out_var = "__par_term_emu_clean" if shell == "bash" else "REPLY"
        strip = f"{name}_strip_controls() {{ {out_var}=$1; }}"
    assert setter, source
    script.write_text("\n".join([strip, setter.group(0), block, *calls]) + "\n")
    flags = {"bash": ["--norc"], "zsh": ["-f"], "fish": ["--no-config"]}[shell]

    def run(upto: int) -> tuple[dict[str, str], bytes]:
        lines = script.read_text().splitlines()
        part = tmp_path / "part"
        part.write_text("\n".join(lines[: len(lines) - len(calls) + upto]) + "\n")
        done = subprocess.run(
            [exe, *flags, str(part)],
            cwd=tmp_path,
            env={"HOME": str(tmp_path), "PATH": "/usr/bin:/bin"},
            capture_output=True,
            timeout=WAIT,
            check=False,
        )
        return _user_vars(done.stdout), done.stderr

    inside, err = run(3)
    assert inside["git_branch"] == "topic" and inside["venv"] == "env", (inside, err)
    assert b"basename" not in err, err
    outside, err = run(len(calls))
    assert outside["git_branch"] == "" and outside["venv"] == "", (outside, err)
