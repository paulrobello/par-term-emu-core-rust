"""wait() leaves the child's output on the screen; spawn(env=) is per spawn."""

import sys
import time

import pytest
from conftest import WAIT
from par_term_emu_core_rust import PtyTerminal

pytestmark = pytest.mark.skipif(sys.platform == "win32", reason="needs /bin/sh")


def run(term: PtyTerminal, script: str, env: dict[str, str] | None = None) -> str:
    term.spawn("/bin/sh", args=["-c", script], env=env)
    assert term.wait() == 0
    return term.content()


def test_wait_returns_after_the_final_output_is_on_screen() -> None:
    term = PtyTerminal(80, 24)
    missed = [i for i in range(40) if "FINAL" not in run(term, "echo FINAL")]
    assert missed == [], f"{len(missed)}/40 runs lacked the last line"


def test_wait_returns_after_bulk_output_is_on_screen() -> None:
    term = PtyTerminal(80, 24)
    script = "head -c 100000 /dev/zero | tr '\\0' x; echo; echo FINAL"
    missed = [i for i in range(20) if "FINAL" not in run(term, script)]
    assert missed == [], f"{len(missed)}/20 runs lacked the last line"


def test_wait_is_bounded_when_a_grandchild_keeps_the_pty_open() -> None:
    term = PtyTerminal(80, 24)
    started = time.monotonic()
    # Linux keeps the PTY open for the grandchild, so there this runs into the
    # bound. macOS revokes the tty when the session leader exits.
    out = run(term, "trap '' HUP; sleep 120 & echo FINAL")
    assert "FINAL" in out
    assert time.monotonic() - started < WAIT


def test_spawn_env_does_not_reach_the_next_spawn() -> None:
    term = PtyTerminal(80, 24)
    probe = 'echo "[${PTE_ONE-unset}]"'
    assert "[secret]" in run(term, probe, env={"PTE_ONE": "secret"})
    second = run(term, probe)
    assert "[unset]" in second, second


def test_spawn_shell_env_does_not_reach_the_next_spawn(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("SHELL", "/bin/sh")
    term = PtyTerminal(80, 24)
    term.spawn_shell(env={"PTE_SHELL": "secret"})
    term.kill()
    assert "[unset]" in run(term, 'echo "[${PTE_SHELL-unset}]"')
