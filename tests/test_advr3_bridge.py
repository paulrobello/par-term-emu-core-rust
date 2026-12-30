"""Regressions for the bridge findings of adversarial round 3."""

import asyncio
import sys
import time

import pytest
from conftest import WAIT
from par_term_emu_core_rust import PtyTerminal, Terminal

try:
    import websockets
    from par_term_emu_core_rust import StreamingServer, decode_server_message
except ImportError:  # pragma: no cover
    pytest.skip("streaming support or websockets missing", allow_module_level=True)

pytestmark = pytest.mark.skipif(sys.platform == "win32", reason="needs /bin/sh")


def _wait(ready, what: str) -> None:
    deadline = time.monotonic() + WAIT
    while not ready():
        assert time.monotonic() < deadline, f"never saw {what}"
        time.sleep(0.001)


async def _read_until(client, screen: Terminal, marker: str) -> None:
    async def read() -> None:
        while marker not in screen.content():
            message = decode_server_message(await client.recv())
            if message["type"] == "connected":
                screen.process_str(message["initial_screen"])
            elif message["type"] == "output":
                screen.process_str(message["data"])

    await asyncio.wait_for(read(), WAIT)


def _joins(cases: list[tuple[bytes, bytes]]) -> list[tuple[str, str]]:
    """Join between the two halves of each case; return (server, viewer) screens."""
    pty = PtyTerminal(40, 5)
    server = StreamingServer(pty, "127.0.0.1:0")
    server.start()
    pty.spawn("/bin/sh", ["-c", "stty raw -echo; printf ready; exec cat"])

    async def run() -> list[tuple[str, str]]:
        screens = []
        for i, (before, after) in enumerate(cases):
            pty.write(b"\x1b[H\x1b[2J#%d " % i + before)
            _wait(lambda tag=f"#{i}": tag in pty.content(), "the first half")
            async with websockets.connect(
                f"ws://{server.addr}", open_timeout=WAIT
            ) as client:
                viewer = Terminal(40, 5)
                # The snapshot is taken before the second half is written.
                greeting = decode_server_message(await client.recv())
                viewer.process_str(greeting["initial_screen"])
                pty.write(after + b"|END%d" % i)
                await _read_until(client, viewer, f"END{i}")
                _wait(lambda tag=f"END{i}": tag in pty.content(), "the second half")
                screens.append((pty.content(), viewer.content()))
        return screens

    try:
        _wait(lambda: "ready" in pty.content(), "the child")
        return asyncio.run(run())
    finally:
        server.shutdown("done")
        pty.kill()


def test_a_joining_viewer_resumes_where_its_snapshot_ends() -> None:
    cases = [(b"ab\x1b[3", b"1mRED!")] + [(b"line:", b"end")] * 5
    for server_screen, viewer_screen in _joins(cases):
        assert viewer_screen.rstrip() == server_screen.rstrip()


def test_invalid_utf8_draws_as_on_the_server() -> None:
    cases = [(b"A", bad) for bad in (b"\x80", b"\xed\xa0\x80", b"\xf5\x80\x80\x80")]
    for server_screen, viewer_screen in _joins(cases):
        assert viewer_screen.rstrip() == server_screen.rstrip()
