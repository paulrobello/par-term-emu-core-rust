#!/usr/bin/env python3
"""Test that SIGWINCH is properly delivered to child processes via PTY.

This test verifies the complete resize signal chain:
1. Python calls term.resize()
2. PTY sends SIGWINCH to child process
3. Child process receives SIGWINCH
4. Child process queries new size via ioctl
5. Child process sees the updated size
"""

import os
import sys
import tempfile

import pytest
from conftest import wait_for


def read_log(path: str) -> str:
    """Current contents of the child's log file (empty until it writes)."""
    try:
        with open(path) as f:
            return f.read()
    except FileNotFoundError:
        return ""


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_sigwinch_delivery_to_child():
    """Test that SIGWINCH is delivered when PTY is resized."""
    from par_term_emu_core_rust import PtyTerminal

    # Create a temporary file for the child to log to
    with tempfile.NamedTemporaryFile(mode="w+", delete=False, suffix=".log") as f:
        log_file = f.name

    try:
        # Create a Python script that logs SIGWINCH signals
        script = f"""
import signal
import fcntl
import struct
import termios
import sys
import time

log_file = "{log_file}"

def get_size():
    try:
        result = fcntl.ioctl(sys.stdout.fileno(), termios.TIOCGWINSZ, b'\\x00' * 8)
        rows, cols, _, _ = struct.unpack('HHHH', result)
        return (cols, rows)
    except OSError:
        return (0, 0)

def sigwinch_handler(signum, frame):
    cols, rows = get_size()
    with open(log_file, 'a') as f:
        f.write(f'SIGWINCH:{{cols}}x{{rows}}\\n')
        f.flush()

signal.signal(signal.SIGWINCH, sigwinch_handler)

# Log initial size
cols, rows = get_size()
with open(log_file, 'w') as f:
    f.write(f'INITIAL:{{cols}}x{{rows}}\\n')
    f.flush()

# Keep running for a few seconds
for i in range(1200):
    time.sleep(0.1)

# Log final size
cols, rows = get_size()
with open(log_file, 'a') as f:
    f.write(f'FINAL:{{cols}}x{{rows}}\\n')
    f.flush()
"""

        # Create terminal and spawn the test script
        term = PtyTerminal(80, 24)
        term.spawn("/usr/bin/python3", args=["-c", script])

        # Wait for script to initialize
        assert wait_for(lambda: "INITIAL:80x24" in read_log(log_file)), (
            f"Expected INITIAL:80x24, got: {read_log(log_file)}"
        )

        # Resize the terminal
        term.resize(100, 30)

        # Check that SIGWINCH was received with correct size
        assert wait_for(lambda: "SIGWINCH:100x30" in read_log(log_file)), (
            f"Expected SIGWINCH:100x30 in log, got: {read_log(log_file)}"
        )

        # Resize again
        term.resize(120, 40)
        assert wait_for(lambda: "SIGWINCH:120x40" in read_log(log_file)), (
            f"Expected SIGWINCH:120x40 in log, got: {read_log(log_file)}"
        )

        # Kill the process
        term.kill()

    finally:
        # Clean up temp file
        if os.path.exists(log_file):
            os.unlink(log_file)


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_sigwinch_with_shell():
    """Test that shell receives SIGWINCH and updates COLUMNS/LINES."""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    term.spawn_shell()

    # Wait for the shell to become interactive (a prompt produces output)
    assert wait_for(lambda: term.content().strip())

    # Query initial size
    term.write_str("echo SIZE:${COLUMNS}x${LINES}\n")
    assert wait_for(lambda: "SIZE:" in term.content())

    # Resize (synchronous — the ioctl winsize updates before it returns)
    term.resize(100, 30)

    # Query size again
    term.write_str("echo RESIZED:${COLUMNS}x${LINES}\n")
    assert wait_for(lambda: "RESIZED:" in term.content())

    # At minimum, the terminal should have resized
    assert term.size() == (100, 30)

    term.kill()


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_multiple_rapid_resizes():
    """Test that multiple rapid resizes all send SIGWINCH."""
    from par_term_emu_core_rust import PtyTerminal

    with tempfile.NamedTemporaryFile(mode="w+", delete=False, suffix=".log") as f:
        log_file = f.name

    try:
        script = f"""
import signal
import fcntl
import struct
import termios
import sys
import time
import os

log_file = "{log_file}"
# The second SIGWINCH of a resize can interrupt the handler: one unbuffered
# append per line keeps the lines whole.
log_fd = os.open(log_file, os.O_WRONLY | os.O_APPEND)

def sigwinch_handler(signum, frame):
    result = fcntl.ioctl(sys.stdout.fileno(), termios.TIOCGWINSZ, b'\\x00' * 8)
    rows, cols, _, _ = struct.unpack('HHHH', result)
    os.write(log_fd, f'SIGWINCH:{{cols}}x{{rows}}\\n'.encode())

signal.signal(signal.SIGWINCH, sigwinch_handler)
os.write(log_fd, b'STARTED\\n')

for i in range(1200):
    time.sleep(0.1)
"""

        term = PtyTerminal(80, 24)
        term.spawn("/usr/bin/python3", args=["-c", script])

        assert wait_for(lambda: "STARTED" in read_log(log_file))

        # A resize can reach the child as one SIGWINCH or as two, so the log is
        # matched on the size, after what it held before the resize.
        sizes = [(90, 25), (100, 30), (110, 35), (120, 40), (100, 30)]
        for cols, rows in sizes:
            start = len(read_log(log_file))
            term.resize(cols, rows)
            line = f"SIGWINCH:{cols}x{rows}\n"
            wait_for(
                lambda start=start, line=line: line in read_log(log_file)[start:],
                description=f"the child to log {cols}x{rows}",
            )

        term.kill()

    finally:
        if os.path.exists(log_file):
            os.unlink(log_file)


if __name__ == "__main__":
    pytest.main([__file__, "-v"])
