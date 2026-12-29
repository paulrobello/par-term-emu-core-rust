"""
Integration tests for PTY functionality
"""

import contextlib
import faulthandler
import itertools
import os
import signal
import subprocess
import sys
import threading
import time

import pytest
from conftest import wait_for
from par_term_emu_core_rust import PtyTerminal


def test_import_pty_terminal():
    """Test that PtyTerminal can be imported"""
    from par_term_emu_core_rust import PtyTerminal

    assert PtyTerminal is not None


def test_create_pty_terminal():
    """Test creating a PtyTerminal instance"""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    assert term is not None
    assert term.size() == (80, 24)
    assert not term.is_running()


def test_create_pty_terminal_with_scrollback():
    """Test creating a PtyTerminal with custom scrollback"""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24, scrollback=5000)
    assert term.size() == (80, 24)


def test_invalid_dimensions():
    """Test that zero dimensions raise an error"""
    from par_term_emu_core_rust import PtyTerminal

    with pytest.raises(ValueError):
        PtyTerminal(0, 24)

    with pytest.raises(ValueError):
        PtyTerminal(80, 0)


def test_get_default_shell():
    """Test getting the default shell"""
    from par_term_emu_core_rust import PtyTerminal

    shell = PtyTerminal.get_default_shell()
    assert isinstance(shell, str)
    assert len(shell) > 0


def test_kitty_file_media_gate_round_trip():
    """PtyTerminal exposes the Kitty file-media gate (SEC-114) — no spawn needed"""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    assert term.get_allow_file_media() == "temp_only"
    term.set_allow_file_media("all")
    assert term.get_allow_file_media() == "all"
    term.set_allow_file_media("off")
    assert term.get_allow_file_media() == "off"
    term.set_allow_file_media("temp_only")

    with pytest.raises(ValueError):
        term.set_allow_file_media("yes")


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_spawn_simple_command_unix():
    """Test spawning a simple command that exits immediately (Unix)"""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    term.spawn("/bin/echo", args=["hello", "world"])

    # Check that content was captured
    assert wait_for(lambda: "hello" in term.content() or "world" in term.content())

    # Process should have exited
    exit_code = term.try_wait()
    assert exit_code is not None
    assert exit_code == 0


@pytest.mark.skipif(sys.platform != "win32", reason="Windows-specific test")
def test_spawn_simple_command_windows():
    """Test spawning a simple command that exits immediately (Windows)"""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    term.spawn("cmd.exe", args=["/C", "echo hello world"])

    # Check that content was captured
    assert wait_for(lambda: "hello" in term.content())

    # Process should have exited
    exit_code = term.try_wait()
    assert exit_code is not None
    assert exit_code == 0


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_write_to_process_unix():
    """Test writing to a running process (Unix)"""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    term.spawn("/bin/cat")

    assert term.is_running()

    # Write to cat
    term.write_str("hello\n")

    # cat should echo it back
    assert wait_for(lambda: "hello" in term.content())

    # Kill the process
    term.kill()
    assert wait_for(lambda: not term.is_running())


@pytest.mark.skipif(sys.platform == "win32", reason="Unix PTY write-blocking semantics")
@pytest.mark.timeout(30)
def test_write_releases_gil_while_pty_write_blocks():
    """QA-224: write() must not hold the GIL while blocked on a PTY write.

    The 50 MB write is machine-dependent (~1.4 s when written; 5+ s on a
    loaded machine) but the assertion is about WHEN the probe thread runs,
    not the duration — hence the dedicated 30 s timeout over the 5 s
    global default.

    PtyTerminal is unsendable, so the write runs on the main thread while a
    probe thread records when it could next take the GIL. The child never
    reads: Linux parks the write until the child exits (~2s), macOS absorbs
    the overflow but still needs ~1.4s for 50 MB — either way a GIL-holding
    write stalls the probe past the 1.0s gate.
    """
    import threading
    import time

    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    term.spawn("sleep", args=["2"])

    probe_ran_at = []
    writer_note = []
    started = time.monotonic()

    def probe():
        # Each poll tick returns by reacquiring the GIL, so the timestamp
        # below is the measurement: a GIL-holding write delays the tick that
        # observes the 0.2 s mark.
        probe_began = time.monotonic()
        wait_for(lambda: time.monotonic() - probe_began >= 0.2, timeout=5.0)
        probe_ran_at.append(time.monotonic() - started)

    thread = threading.Thread(target=probe, daemon=True)
    thread.start()

    # Long enough to be stalled by a full PTY buffer on either platform.
    try:
        term.write(b"x" * 50_000_000)
    except Exception as exc:  # noqa: BLE001 — the child's exit EIOs the blocked write
        writer_note.append(exc)

    thread.join(timeout=4.0)
    assert probe_ran_at, "probe thread never ran"
    assert probe_ran_at[0] < 1.0, (
        "write() held the GIL while blocked on a PTY write "
        f"(probe thread stalled {probe_ran_at[0]:.2f}s)"
    )


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_spawn_with_env_vars():
    """Test spawning with custom environment variables"""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    term.spawn(
        "/bin/sh",
        args=["-c", "echo $TEST_VAR"],
        env={"TEST_VAR": "test_value"},
    )

    assert wait_for(lambda: "test_value" in term.content())


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_spawn_with_cwd():
    """Test spawning with custom working directory"""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    term.spawn("/bin/pwd", cwd="/tmp")

    assert wait_for(lambda: "/tmp" in term.content())


def test_resize():
    """Test resizing the PTY"""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    assert term.size() == (80, 24)

    term.resize(100, 30)
    assert term.size() == (100, 30)


def test_resize_invalid():
    """Test that zero dimensions in resize raise an error"""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)

    with pytest.raises(ValueError):
        term.resize(0, 24)

    with pytest.raises(ValueError):
        term.resize(80, 0)


def test_resize_rejects_dimensions_over_u16():
    """QA-182: sizes past u16 raise ValueError instead of truncating."""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)

    with pytest.raises(ValueError):
        term.resize(70000, 24)

    with pytest.raises(ValueError):
        term.resize_pixels(80, 24, 70000, 480)


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_wait_for_process():
    """Test waiting for a process to exit"""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    term.spawn("/bin/sh", args=["-c", "exit 42"])

    # Wait for process to exit
    exit_code = term.wait()
    assert exit_code == 42
    assert not term.is_running()


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_kill_process():
    """Test killing a running process"""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    term.spawn("/bin/sleep", args=["10"])

    assert term.is_running()

    term.kill()
    assert wait_for(lambda: not term.is_running())


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_child_pid_none_after_exit():
    """A reaped child's PID is released to the OS, so it is not served (SEC-125)."""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    term.spawn("/bin/sh", args=["-c", "exit 0"])
    assert wait_for(lambda: term.try_wait() is not None)
    assert term.child_pid() is None


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_kill_after_exit_is_noop():
    """kill() after the exit was observed signals nothing and does not raise (SEC-125)."""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    term.spawn("/bin/sh", args=["-c", "exit 0"])
    assert wait_for(lambda: term.try_wait() is not None)
    term.kill()
    assert not term.is_running()


def test_terminal_query_methods():
    """Test terminal query methods"""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)

    # Test basic queries without spawning
    assert term.size() == (80, 24)
    assert term.cursor_position() == (0, 0)
    # Empty terminal contains spaces/newlines (initialized cells)
    assert len(term.content()) > 0  # Has content (spaces)
    assert term.content().strip() == ""  # But all whitespace
    assert term.scrollback() == []
    assert term.scrollback_len() == 0


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_get_line():
    """Test getting specific lines from the terminal"""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    term.spawn("/bin/echo", args=["test"])

    assert wait_for(lambda: "test" in (term.get_line(0) or ""))

    # Get the first line
    line = term.get_line(0)
    assert line is not None
    assert "test" in line or line == ""


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_get_char_and_colors():
    """Test getting character and color information"""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    term.spawn("/bin/echo", args=["test"])

    assert wait_for(lambda: "test" in term.content())

    # Try to get a character (might be None if position is empty)
    term.get_char(0, 0)
    # Character might be None or a character

    # Get colors (should work even if empty)
    term.get_fg_color(0, 0)
    term.get_bg_color(0, 0)

    # Get attributes
    term.get_attributes(0, 0)


def test_pty_terminal_title():
    """Test getting terminal title from PtyTerminal"""
    from par_term_emu_core_rust import PtyTerminal, Terminal

    # Test with regular Terminal first (as reference)
    term_regular = Terminal(80, 24)
    term_regular.process_str("\x1b]0;Regular Title\x07")
    assert term_regular.title() == "Regular Title"

    # Now test PtyTerminal has the same API
    pty_term = PtyTerminal(80, 24)

    # Check initial title is empty
    assert hasattr(pty_term, "title"), "PtyTerminal should have title() method"
    assert pty_term.title() == ""

    # Note: Since PTY tests are skipped in CI and we can't actually send
    # sequences through a running PTY process here, we've verified:
    # 1. The method exists
    # 2. It returns a string (empty initially)
    # 3. It matches the Terminal API contract


def test_update_generation_initial():
    """Test that generation counter starts at 0"""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    assert term.update_generation() == 0


def test_has_updates_since_no_changes():
    """Test that has_updates_since returns False when no changes occurred"""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    gen = term.update_generation()
    assert not term.has_updates_since(gen)


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_generation_counter_increments_on_output():
    """Regression test for issue #60: generation counter must increment on PTY output."""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    term.spawn("/bin/echo", args=["hello"])

    gen_before = term.update_generation()
    assert wait_for(lambda: term.update_generation() > gen_before)

    gen_after = term.update_generation()
    assert gen_after > gen_before, (
        f"generation counter should increment after PTY output: was {gen_before}, now {gen_after}"
    )
    assert term.has_updates_since(gen_before), (
        "has_updates_since() should return True after PTY output"
    )


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_generation_counter_after_ctrl_c():
    """Regression test for issue #60: generation counter must still work after Ctrl+C."""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    term.spawn_shell()
    assert wait_for(lambda: term.content().strip())

    # Send Ctrl+C
    term.write(b"\x03")

    # Send a normal command after Ctrl+C
    gen_before = term.update_generation()
    term.write_str("echo GENERATION_TEST\n")
    assert wait_for(lambda: term.update_generation() > gen_before)

    gen_after = term.update_generation()
    assert gen_after > gen_before, (
        f"generation counter should increment for output after Ctrl+C: was {gen_before}, now {gen_after}"
    )
    assert term.has_updates_since(gen_before), (
        "has_updates_since() must detect changes after Ctrl+C"
    )


def test_pty_terminal_hyperlink():
    """Test getting hyperlink from PtyTerminal"""
    from par_term_emu_core_rust import PtyTerminal, Terminal

    # Test with regular Terminal first (as reference)
    term_regular = Terminal(80, 24)
    term_regular.process_str("\x1b]8;;https://example.com\x07Click\x1b]8;;\x07")
    assert term_regular.get_hyperlink(0, 0) == "https://example.com"

    # Verify PtyTerminal has the same API
    pty_term = PtyTerminal(80, 24)
    assert hasattr(pty_term, "get_hyperlink"), (
        "PtyTerminal should have get_hyperlink() method"
    )
    assert pty_term.get_hyperlink(0, 0) is None  # Empty initially

    # Note: Since PTY tests are skipped in CI and we can't actually send
    # sequences through a running PTY process here, we've verified:
    # 1. The method exists
    # 2. It returns None for positions without hyperlinks
    # 3. It matches the Terminal API contract


def test_pty_terminal_flush_synchronized_updates():
    """Test flush_synchronized_updates from PtyTerminal"""
    from par_term_emu_core_rust import PtyTerminal, Terminal

    # Test with regular Terminal first (as reference)
    term_regular = Terminal(80, 24)
    term_regular.flush_synchronized_updates()  # Should not raise

    # Verify PtyTerminal has the same API
    pty_term = PtyTerminal(80, 24)
    assert hasattr(pty_term, "flush_synchronized_updates"), (
        "PtyTerminal should have flush_synchronized_updates() method"
    )
    pty_term.flush_synchronized_updates()  # Should not raise

    # Note: Since PTY tests are skipped in CI, we've verified:
    # 1. The method exists
    # 2. It can be called without errors
    # 3. It matches the Terminal API contract


def test_pty_terminal_focus_events():
    """Test focus event methods from PtyTerminal"""
    import sys

    from par_term_emu_core_rust import PtyTerminal, Terminal

    # Test with regular Terminal first (as reference). Focus reporting
    # follows xterm DEC 1004 semantics: no events until the application
    # opts in with CSI ? 1004 h.
    term_regular = Terminal(80, 24)
    assert term_regular.get_focus_in_event() == b""
    assert term_regular.get_focus_out_event() == b""

    term_regular.process_str("\x1b[?1004h")
    assert term_regular.get_focus_in_event() == b"\x1b[I"
    assert term_regular.get_focus_out_event() == b"\x1b[O"

    # PtyTerminal: the mode can only be enabled by the child writing the
    # sequence through the PTY (there is no process_str on PtyTerminal).
    if sys.platform != "win32":
        pty_term = PtyTerminal(80, 24)
        assert pty_term.get_focus_in_event() == b""
        pty_term.spawn("/bin/sh", args=["-c", "printf '\x1b[?1004h'"])
        assert wait_for(lambda: pty_term.get_focus_in_event() == b"\x1b[I")
        assert pty_term.get_focus_out_event() == b"\x1b[O"


def test_context_manager():
    """Test using PtyTerminal as a context manager"""
    from par_term_emu_core_rust import PtyTerminal

    with PtyTerminal(80, 24) as term:
        assert term.size() == (80, 24)

    # After context exit, cleanup should have happened


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_context_manager_with_process():
    """Test context manager cleanup with running process"""
    from par_term_emu_core_rust import PtyTerminal

    with PtyTerminal(80, 24) as term:
        term.spawn("/bin/sleep", args=["10"])
        assert term.is_running()

    # Process should be killed after context exit
    # (we can't check term.is_running() here as term is out of scope)


def test_repr_and_str():
    """Test __repr__ and __str__ methods"""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)

    repr_str = repr(term)
    assert "PtyTerminal" in repr_str
    assert "80" in repr_str
    assert "24" in repr_str

    str_str = str(term)
    assert isinstance(str_str, str)


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_multiple_writes():
    """Test multiple writes to a process"""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    term.spawn("/bin/cat")

    # Writes to the same PTY are ordered, so no pacing between them is needed.
    term.write_str("line1\n")
    term.write_str("line2\n")
    term.write_str("line3\n")

    # All three lines should be echoed back
    assert wait_for(lambda: all(f"line{i}" in term.content() for i in (1, 2, 3)))

    term.kill()


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_spawn_shell():
    """Test spawning the default shell"""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    term.spawn_shell()

    assert term.is_running()

    # Write a simple command
    term.write_str("echo test\n")
    assert wait_for(lambda: "test" in term.content())

    term.kill()


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_write_without_spawn_fails():
    """Test that writing without spawning a process fails"""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)

    # Should raise an error since no process is running
    with pytest.raises(RuntimeError):
        term.write_str("test")


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_spawn_shell_with_env():
    """Test spawning shell with environment variables passed directly"""
    import os

    from par_term_emu_core_rust import PtyTerminal

    # Use a unique var name to avoid conflicts
    unique_var = "PTY_TEST_SHELL_ENV_VAR_12345"

    # Verify it doesn't exist in current process
    assert unique_var not in os.environ, "Test var should not exist before spawn"

    term = PtyTerminal(80, 24)
    term.spawn_shell(env={unique_var: "hello_from_shell"})

    assert term.is_running()

    # Echo the var to verify it was passed
    term.write_str(f"echo ${unique_var}\n")
    assert wait_for(lambda: "hello_from_shell" in term.content()), (
        f"Expected env var value in output, got: {term.content()}"
    )

    # Verify the var was NOT leaked to parent process
    assert unique_var not in os.environ, (
        "Test var should NOT exist in parent after spawn"
    )

    term.kill()


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_spawn_shell_with_cwd():
    """Test spawning shell with working directory set"""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    term.spawn_shell(cwd="/tmp")

    assert term.is_running()

    # Print current directory
    term.write_str("pwd\n")
    assert wait_for(
        lambda: "/tmp" in term.content() or "/private/tmp" in term.content()
    ), f"Expected /tmp in output, got: {term.content()}"

    term.kill()


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_spawn_shell_backward_compatible():
    """Test that spawn_shell() with no args still works (backward compatibility)"""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    # Call without any arguments - should work like before
    term.spawn_shell()

    assert term.is_running()

    term.write_str("echo backward_compat_test\n")
    assert wait_for(lambda: "backward_compat_test" in term.content())

    term.kill()


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_spawn_shell_with_env_and_cwd():
    """Test spawning shell with both env and cwd"""
    import os

    from par_term_emu_core_rust import PtyTerminal

    unique_var = "PTY_TEST_COMBINED_VAR_67890"
    assert unique_var not in os.environ

    term = PtyTerminal(80, 24)
    term.spawn_shell(env={unique_var: "combined_test"}, cwd="/tmp")

    assert term.is_running()

    # Verify both env var and cwd
    term.write_str(f"echo ${unique_var} && pwd\n")

    def _combined_output() -> str:
        content = term.content()
        return content if ("combined_test" in content and "/tmp" in content) else ""

    assert wait_for(_combined_output), (
        f"Expected env var value and /tmp in output, got: {term.content()}"
    )

    # Verify parent env unchanged
    assert unique_var not in os.environ

    term.kill()


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_spawn_with_env_dict():
    """Test spawn() with env dict parameter"""
    import os

    from par_term_emu_core_rust import PtyTerminal

    unique_var = "PTY_TEST_SPAWN_ENV_VAR"
    assert unique_var not in os.environ

    term = PtyTerminal(80, 24)
    # spawn() already supports env parameter
    term.spawn(
        "/bin/sh", ["-c", f"echo ${unique_var}"], env={unique_var: "spawn_env_value"}
    )

    assert wait_for(lambda: "spawn_env_value" in term.content()), (
        f"Expected env var value in output, got: {term.content()}"
    )

    # Verify parent env unchanged
    assert unique_var not in os.environ


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_wait_for_update_advances_on_output():
    """wait_for_update blocks until the reader applies new output (ENH-011)"""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    gen = term.update_generation()
    term.spawn("/bin/echo", args=["wait-marker"])
    assert term.wait_for_update(gen, timeout=3.0) is not None


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_wait_for_text_finds_and_times_out():
    """wait_for_text wakes on the content and honors the timeout (ENH-011)"""
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    term.spawn("/bin/echo", args=["wait-text-marker"])
    assert term.wait_for_text("wait-text-marker", timeout=3.0)

    # A LIVE child that stays silent: the timeout path takes the full
    # window. (An exited child returns early by design — the child-gone
    # fast path skips waiting out the deadline.)
    import time as _time

    term2 = PtyTerminal(80, 24)
    term2.spawn("/bin/cat", [])
    start = _time.monotonic()
    assert not term2.wait_for_text("never-appears", timeout=0.3)
    assert 0.25 <= _time.monotonic() - start < 2.0


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_wait_for_text_releases_the_gil():
    """A blocking wait must not starve other Python threads (ENH-011).

    The wait times out on absent text, so the whole window is spent blocked:
    if the GIL were held, the spinner thread would be starved for the full
    0.5 s instead of ticking every ~1 ms.
    """
    import threading
    import time as _time

    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    term.spawn("/bin/cat", [])
    ticks = {"n": 0}
    stop = threading.Event()

    def spin():
        while not stop.is_set():
            ticks["n"] += 1
            _time.sleep(0.001)

    spinner = threading.Thread(target=spin)
    spinner.start()
    try:
        start = _time.monotonic()
        assert not term.wait_for_text("never-appears", timeout=0.5)
        assert _time.monotonic() - start >= 0.45
    finally:
        stop.set()
        spinner.join()

    assert ticks["n"] > 50, (
        f"wait_for_text starved a concurrent thread ({ticks['n']} ticks in 0.5 s); "
        "the GIL must be released while blocking"
    )


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_paste_large_content_output_processing_continues():
    """QA-221: paste() must not hold the terminal lock while writing to the PTY.

    paste() read the bracketed-paste sequences under terminal.read() and kept
    that guard across PtySession::write, which takes terminal.write() for
    input recording — a read-to-write request on the same parking_lot RwLock,
    i.e. an unconditional self-deadlock on every paste. Even after the lock
    fix, a large paste only completes if the reader thread keeps processing
    the child's echo while the write is in flight. The faulthandler bound is
    C-level because a regressed paste parks with the GIL held, which starves
    pytest-timeout's thread-method watchdog.
    """
    from par_term_emu_core_rust import PtyTerminal

    term = PtyTerminal(80, 24)
    term.spawn("/bin/cat")

    marker = "PASTE_MARK_QA221_END"
    # Canonical-mode cat drops un-newlined input past the tty line buffer, so
    # the payload is newline-terminated lines; the final line carries the
    # marker.
    payload = "x" * 128 + "\n"
    faulthandler.dump_traceback_later(15, exit=True)
    try:
        term.paste(payload * 2048 + marker + "\n")
    finally:
        faulthandler.cancel_dump_traceback_later()

    # The tail marker can only surface if output processing kept running
    # while the paste write was in flight.
    assert wait_for(lambda: marker in term.content(), timeout=3.5)


if __name__ == "__main__":
    pytest.main([__file__, "-v"])


@pytest.mark.skipif(sys.platform == "win32", reason="uses /bin/sh")
def test_wait_releases_the_gil(tmp_path):
    """RC-017: a child that needs another Python thread does not deadlock wait()."""
    flag = tmp_path / "go"
    term = PtyTerminal(80, 24)
    term.spawn(
        "/bin/sh",
        args=["-c", 'while [ ! -e "$1" ]; do sleep .05; done; exit 7', "x", str(flag)],
    )
    timer = threading.Timer(0.3, flag.touch)
    timer.start()
    try:
        assert term.wait() == 7
    finally:
        timer.cancel()


@pytest.mark.parametrize("timeout", [-1.0, float("inf")])
def test_wait_for_text_accepts_any_timeout(timeout):
    """RC-089: no PanicException for a negative or infinite timeout."""
    term = PtyTerminal(80, 24)
    term.spawn("/bin/sh", args=["-c", "printf ready"])
    term.wait()
    assert wait_for(lambda: "ready" in term.content())
    assert term.wait_for_text("ready", timeout=timeout)


def test_wait_for_update_rejects_nan():
    """RC-089."""
    with pytest.raises(ValueError):
        PtyTerminal(80, 24).wait_for_update(0, timeout=float("nan"))


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_usable_from_another_thread():
    """RC-093: any thread may read and kill the terminal while one waits."""
    term = PtyTerminal(80, 24)
    term.spawn("/bin/sh", args=["-c", "sleep 30"])
    errors = []

    def stop():
        try:
            assert term.is_running()
            term.kill()
        except BaseException as exc:  # noqa: BLE001 - PanicException is no Exception
            errors.append(exc)

    worker = threading.Thread(target=stop)
    worker.start()
    term.wait()
    worker.join()
    assert errors == []


def test_unknown_coprocess_id_is_a_value_error():
    """RC-164."""
    term = PtyTerminal(80, 24)
    for call in (
        lambda: term.stop_coprocess(9),
        lambda: term.write_to_coprocess(9, b""),
        lambda: term.read_from_coprocess(9),
        lambda: term.read_coprocess_errors(9),
    ):
        with pytest.raises(ValueError):
            call()


@pytest.mark.parametrize("policy", ["zz", "Always", ""])
def test_coprocess_config_rejects_unknown_restart_policy(policy):
    """RC-086."""
    from par_term_emu_core_rust import CoprocessConfig

    with pytest.raises(ValueError):
        CoprocessConfig("cat", restart_policy=policy)
    config = CoprocessConfig("cat", restart_policy="always")
    with pytest.raises(ValueError):
        config.restart_policy = policy
    assert config.restart_policy == "always"


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_exit_in_a_forked_child_leaves_the_shell_running():
    term = PtyTerminal(80, 24)
    term.spawn("/bin/sh", args=["-c", "sleep 30"])
    pid = os.fork()
    if pid == 0:
        term.__exit__(None, None, None)
        os._exit(0)
    os.waitpid(pid, 0)
    assert term.is_running()
    term.kill()


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_write_while_another_thread_waits():
    """RC-093."""
    term = PtyTerminal(80, 24)
    term.spawn("/bin/sh", args=["-c", "read x; exit 3"])
    codes = []
    worker = threading.Thread(target=lambda: codes.append(term.wait()))
    worker.start()
    worker.join(0.3)
    term.resize(90, 30)
    assert term.try_wait() is None
    term.write_str("go\n")
    worker.join(10)
    assert codes == [3]


@pytest.mark.skipif(sys.platform == "win32", reason="Unix-specific test")
def test_coprocess_call_does_not_freeze_behind_a_blocked_write():
    """RC-093: a call waiting on a blocked write() leaves the GIL free."""
    term = PtyTerminal(80, 24)
    term.spawn("/bin/sh", args=["-c", "stty raw -echo; printf ready; exec sleep 4"])
    assert wait_for(lambda: "ready" in term.content())
    sent = [0]
    ticks = []
    stop = threading.Event()

    def writer():
        try:
            for _ in range(200):
                term.write(b"x" * 65536)
                sent[0] += 1
        except (OSError, RuntimeError):
            pass  # the child exited

    def ticker():
        while not stop.wait(0.02):
            ticks.append(time.monotonic())

    write_thread = threading.Thread(target=writer, daemon=True)
    write_thread.start()
    seen = -1
    for _ in range(10):
        if seen == sent[0]:
            break
        seen = sent[0]
        time.sleep(0.3)
    assert seen == sent[0] and write_thread.is_alive(), "write never blocked"

    def caller():
        with contextlib.suppress(OSError, RuntimeError, ValueError):
            term.read_from_coprocess(9)

    others = [threading.Thread(target=f, daemon=True) for f in (ticker, caller)]
    for thread in others:
        thread.start()
    time.sleep(1.0)
    stop.set()
    for thread in [write_thread, *others]:
        thread.join(15)
        assert not thread.is_alive()
    term.kill()
    assert max(b - a for a, b in itertools.pairwise(ticks)) < 1.0


@pytest.mark.skipif(sys.platform == "win32", reason="needs /bin/sh and stty")
def test_kill_ends_a_blocked_write_from_another_thread():
    """RC-093: kill() returns, and the blocked write() raises."""
    term = PtyTerminal(80, 24)
    term.spawn("/bin/sh", args=["-c", "stty raw -echo; printf ready; exec sleep 20"])
    assert term.wait_for_text("ready", timeout=5.0)
    sent = [0]
    raised = []

    def writer():
        try:
            for _ in range(200):
                term.write(b"x" * 65536)
                sent[0] += 1
        except (OSError, RuntimeError) as error:
            raised.append(error)

    thread = threading.Thread(target=writer, daemon=True)
    thread.start()
    seen = -1
    for _ in range(10):
        if seen == sent[0]:
            break
        seen = sent[0]
        time.sleep(0.3)
    assert seen == sent[0] and thread.is_alive(), "write never blocked"

    start = time.monotonic()
    term.kill()
    assert time.monotonic() - start < 5.0
    thread.join(5.0)
    assert not thread.is_alive()
    assert raised


@pytest.mark.skipif(sys.platform == "win32", reason="needs /bin/sh")
def test_no_method_is_already_borrowed_during_wait():
    """RC-093: setters and spawn work while another thread is in wait()."""
    term = PtyTerminal(80, 24)
    term.spawn("/bin/sh", args=["-c", "exec sleep 20"])

    def waiter():
        with contextlib.suppress(OSError, RuntimeError):
            term.wait()

    thread = threading.Thread(target=waiter, daemon=True)
    thread.start()
    time.sleep(0.3)
    try:
        term.set_link_color(1, 2, 3)
        term.resize_pixels(90, 30, 900, 600)
        assert term.tick_macro() is False
        with pytest.raises(ValueError):
            term.write_to_coprocess(9, b"x")
        # The child is still running, so both spawns are refused for that.
        with pytest.raises(RuntimeError, match="Process is already running"):
            term.spawn("/bin/sh", args=["-c", "exec sleep 20"])
        with pytest.raises(RuntimeError, match="Process is already running"):
            term.spawn_shell()
        assert thread.is_alive()
    finally:
        term.kill()
        thread.join(10.0)
    assert not thread.is_alive()


@pytest.mark.skipif(sys.platform == "win32", reason="uses /bin/sh")
def test_wait_for_text_with_scrollback_finds_visible_text():
    """scrollback=True searches the screen as well as the history."""
    with PtyTerminal(80, 24) as term:
        term.spawn("/bin/sh", ["-c", "echo VISIBLE; sleep 5"])
        assert term.wait_for_text("VISIBLE", 2.0, scrollback=True)


@pytest.mark.skipif(sys.platform == "win32", reason="uses SIGINT and /bin/sh")
@pytest.mark.parametrize("method", ["wait_for_text", "wait_for_update"])
def test_sigint_interrupts_a_wait(method):
    """Ctrl-C ends the wait long before its timeout."""
    with PtyTerminal(80, 24) as term:
        term.spawn("/bin/sh", ["-c", "sleep 30"])
        previous = signal.signal(signal.SIGINT, signal.default_int_handler)
        timer = threading.Timer(0.3, os.kill, (os.getpid(), signal.SIGINT))
        started = time.monotonic()
        try:
            timer.start()
            with pytest.raises(KeyboardInterrupt):
                if method == "wait_for_text":
                    term.wait_for_text("never", timeout=8.0)
                else:
                    term.wait_for_update(term.update_generation() + 1000, timeout=8.0)
        finally:
            timer.cancel()
            signal.signal(signal.SIGINT, previous)
        assert time.monotonic() - started < 3.0


@pytest.mark.skipif(sys.platform == "win32", reason="uses waitpid and /bin/sh")
def test_leaving_the_with_block_reaps_a_child_that_exited():
    """A child that exited by itself does not stay a zombie."""
    with PtyTerminal(80, 24) as term:
        term.spawn("/bin/sh", ["-c", "exit 0"])
        pid = term.child_pid()
        assert wait_for(lambda: not term.is_running(), timeout=5.0)
    with pytest.raises(ChildProcessError):
        os.waitpid(pid, os.WNOHANG)


@pytest.mark.skipif(sys.platform == "win32", reason="uses /bin/sh")
def test_debug_info_and_resizes_from_two_threads_do_not_deadlock():
    """debug_info() takes the session lock before the terminal lock."""
    # A deadlock holds the GIL, which only a C-level watchdog survives.
    faulthandler.dump_traceback_later(30, exit=True)
    try:
        with PtyTerminal(80, 24) as term:
            term.spawn("/bin/sh", ["-c", "sleep 30"])
            stop = time.monotonic() + 1.0

            def resize():
                while time.monotonic() < stop:
                    term.resize_pixels(80, 24, 800, 480)
                    term.resize(80, 24)

            resizer = threading.Thread(target=resize, daemon=True)
            resizer.start()
            while time.monotonic() < stop:
                term.debug_info()
            resizer.join(5.0)
            assert not resizer.is_alive()
    finally:
        faulthandler.cancel_dump_traceback_later()


# Writes "ready", then records every byte of its input up to the end of a paste.
RECORD_PASTE = """
import os, sys, tty
tty.setraw(0)
os.write(1, (b"\\x1b[?2004h" if sys.argv[2] == "on" else b"") + b"ready")
data = b""
while b"END" not in data or (sys.argv[2] == "on" and not data.endswith(b"END\\x1b[201~")):
    data += os.read(0, 4096)
open(sys.argv[1] + ".tmp", "wb").write(data)
os.replace(sys.argv[1] + ".tmp", sys.argv[1])
"""


@pytest.mark.skipif(sys.platform == "win32", reason="uses a raw tty")
@pytest.mark.parametrize("bracketed", ["on", "off"])
def test_paste_removes_end_markers_only_when_bracketed(tmp_path, bracketed):
    out = tmp_path / "got"
    term = PtyTerminal(80, 24)
    term.spawn(sys.executable, args=["-c", RECORD_PASTE, str(out), bracketed])
    # A nested marker (one removal would build a new one) and the U+009B form.
    text = "a\x1b[20\x1b[201~1~b\x9b201~cEND"
    try:
        assert wait_for(lambda: "ready" in term.content(), timeout=10)
        term.paste(text)
        assert wait_for(out.exists, timeout=10)
    finally:
        term.kill()
    if bracketed == "on":
        assert out.read_bytes() == b"\x1b[200~abcEND\x1b[201~"
    else:
        assert out.read_bytes() == text.encode()


def _interrupted(script: str, deadline: float) -> None:
    """Run a script that must end in KeyboardInterrupt, in its own interpreter
    so that no SIGINT can reach pytest."""
    result = subprocess.run(
        [sys.executable, "-c", script],
        capture_output=True,
        check=False,
        text=True,
        timeout=deadline,
    )
    assert result.returncode == 0, f"{result.returncode}: {result.stderr}"


@pytest.mark.skipif(sys.platform == "win32", reason="sends SIGINT to itself")
@pytest.mark.timeout(25)  # above the script's deadline, which reports better
@pytest.mark.parametrize(
    "wait",
    [
        "term.wait_for_text('never', 8.0)",
        "term.wait_for_update(term.update_generation() + 1000, 8.0)",
    ],
    ids=["wait_for_text", "wait_for_update"],
)
def test_a_signal_interrupts_the_waits(wait):
    """BINDINGS-11: SIGINT ends a wait long before its timeout."""
    _interrupted(
        f"""
import os, signal, sys, threading, time
from par_term_emu_core_rust import PtyTerminal

term = PtyTerminal(80, 24)
term.spawn('/bin/sh', ['-c', 'sleep 30'])
signal.signal(signal.SIGINT, signal.default_int_handler)
code = 1
try:
    threading.Timer(0.3, os.kill, (os.getpid(), signal.SIGINT)).start()
    started = time.monotonic()
    try:
        {wait}
    except KeyboardInterrupt:
        code = 0 if time.monotonic() - started < 3 else 2
finally:
    term.kill()
sys.exit(code)
""",
        20,
    )


@pytest.mark.skipif(sys.platform == "win32", reason="sends SIGINT to itself")
@pytest.mark.timeout(50)
def test_a_signal_interrupts_a_blocked_write():
    """R3-113: SIGINT ends a `write()` that waits for a child which is not
    reading."""
    _interrupted(
        """
import os, signal, sys, threading, time
from par_term_emu_core_rust import PtyTerminal

term = PtyTerminal(80, 24)
term.spawn('/bin/sh', ['-c', 'stty raw -echo; printf ready; exec sleep 30'])
assert term.wait_for_text('ready', 30.0)
signal.signal(signal.SIGINT, signal.default_int_handler)
code = 1
try:
    threading.Timer(0.5, os.kill, (os.getpid(), signal.SIGINT)).start()
    started = time.monotonic()
    try:
        for _ in range(200):
            term.write(b'x' * 65536)
    except KeyboardInterrupt:
        code = 0 if time.monotonic() - started < 4 else 2
finally:
    term.kill()
sys.exit(code)
""",
        45,
    )
