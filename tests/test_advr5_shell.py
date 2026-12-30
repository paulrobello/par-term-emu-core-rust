"""Shell integration findings of adversarial round 5, driven through real shells.

A shell that is not installed is skipped.
"""

import sys
from pathlib import Path

import pytest
from test_advr3_shell import PROMPT_END, ZSH, Shell, _bash_rc, _major_minor, _zsh_rc
from test_advr4_shell import ALL_BASHES, _marks

pytestmark = pytest.mark.skipif(sys.platform == "win32", reason="needs a Unix PTY")


# r5-embed-06
@pytest.mark.parametrize("bash", ALL_BASHES)
@pytest.mark.parametrize("where", ["before", "after"])
def test_bash_marks_under_set_k(bash: str, where: str, tmp_path: Path) -> None:
    hooks = ("set -k", "") if where == "before" else ("", "set -k")
    sh = Shell(bash, tmp_path, _bash_rc(*hooks))
    try:
        sh.read_until(PROMPT_END)
        failed = sh.run("false")
        piped = sh.run('false | true; echo "P=${PIPESTATUS[*]}"')
        var = sh.run("par_term_emu_set_user_var k v")
    finally:
        sh.close()

    assert _marks(failed, b"D") == [b"1"], failed
    assert _marks(failed, b"C") == [b"false"], failed
    # bash 3.2 loses PIPESTATUS under any DEBUG trap.
    if _major_minor(bash) >= (4, 0):
        assert b"P=1 0\r\n" in piped, piped
    assert b"\x1b]1337;SetUserVar=k=dg==\x07" in var, var


# r5-embed-08
NON_ASCII_DIR = "d\u00e9 \u0416"


@pytest.mark.parametrize("shell", ALL_BASHES + ([ZSH] if ZSH else []))
@pytest.mark.parametrize("posix", ["", "set -o posix"], ids=["default", "posix"])
@pytest.mark.parametrize("locale", ["C.UTF-8", "C"])
def test_readonly_lc_all(
    shell: str, locale: str, posix: str, tmp_path: Path
) -> None:
    if shell.endswith("zsh") and posix:
        pytest.skip("a bash option")
    before = f"{posix}\nLC_ALL={locale}; readonly LC_ALL"
    rc = _zsh_rc(before) if shell.endswith("zsh") else _bash_rc(before)
    (tmp_path / NON_ASCII_DIR).mkdir()
    sh = Shell(shell, tmp_path, rc)
    try:
        start = sh.read_until(PROMPT_END)
        # A C locale cannot take the name from the keyboard.
        moved = sh.run("cd d*/")
        var = sh.run("par_term_emu_set_user_var $'a\\001\\tb' v")
    finally:
        sh.close()

    seen = start + moved + var
    assert b"readonly variable" not in seen, seen
    assert b"read-only variable" not in seen, seen
    assert _marks(moved, b"C") == [b"cd d*/"], moved
    assert b"/d%C3%A9%20%D0%96\x07" in moved, moved
    assert b"\x1b]1337;SetUserVar=a b=dg==\x07" in var, var
