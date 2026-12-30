"""strip_ansi and the clipboard, through the Python package."""

from par_term_emu_core_rust import Terminal


def test_strip_ansi_removes_only_the_sequences() -> None:
    text = "\x1b7he\x1b=llo\x1b8 \x1b[3~\x1bP$qm\x1b\\\x1b_Ga=q\x1b\\world\r\n\t!"
    assert Terminal.strip_ansi(text) == "hello world\r\n\t!"
    assert Terminal.measure_text_width("\x1b7hello\x1b8") == 5
