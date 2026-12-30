"""Shell integration findings of adversarial round 5, driven through real shells.

A shell that is not installed is skipped.
"""

import sys
from pathlib import Path

import pytest
from test_advr3_shell import PROMPT_END, Shell, _bash_rc, _major_minor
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
