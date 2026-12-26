"""Python-side checks for the adversarial round 3 PTY findings."""

import signal
import sys

import pytest

from par_term_emu_core_rust import PtyTerminal


@pytest.mark.skipif(sys.platform == "win32", reason="SIGCHLD is Unix only")
def test_kill_and_wait_succeed_while_sigchld_is_ignored() -> None:
    """R3-110: the kernel reaps the children of a host that ignores SIGCHLD."""
    previous = signal.signal(signal.SIGCHLD, signal.SIG_IGN)
    try:
        term = PtyTerminal(80, 24)
        term.spawn("/bin/cat")
        term.kill()
        assert not term.is_running()
        assert term.wait() == 0
        assert term.try_wait() == 0
    finally:
        signal.signal(signal.SIGCHLD, previous)
