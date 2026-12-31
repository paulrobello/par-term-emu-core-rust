"""strip_ansi and the clipboard, through the Python package."""

from par_term_emu_core_rust import Terminal


def test_strip_ansi_removes_only_the_sequences() -> None:
    text = "\x1b7he\x1b=llo\x1b8 \x1b[3~\x1bP$qm\x1b\\\x1b_Ga=q\x1b\\world\r\n\t!"
    assert Terminal.strip_ansi(text) == "hello world\r\n\t!"
    assert Terminal.measure_text_width("\x1b7hello\x1b8") == 5


def test_oversized_clipboard_is_cut_at_a_character() -> None:
    cap = 10 * 1024 * 1024
    term = Terminal(20, 2)
    text = "x" + "\u65e5" * (cap // 3 + 100)
    term.set_clipboard(text)
    kept = term.get_latest_clipboard("clipboard")
    assert kept is not None
    assert cap - 3 < len(kept.content.encode()) <= cap
    assert text.startswith(kept.content)
