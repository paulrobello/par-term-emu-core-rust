"""A program's RIS is reported, and Alt+Shift+letter differs from Alt+letter."""

from par_term_emu_core_rust import Terminal

SHIFT, ALT = 1, 2
CHAR = 1


def test_ris_in_the_middle_of_a_feed_reports_the_cleared_history() -> None:
    term = Terminal(10, 3)
    term.process(b"a\r\n" * 10 + b"\x1bcafter")
    assert term.poll_screen_cleared_events() == [True]


def test_alt_shift_letter_sends_the_capital() -> None:
    term = Terminal(10, 3)
    assert term.encode_key(CHAR, ALT, ord("f")) == b"\x1bf"
    assert term.encode_key(CHAR, ALT | SHIFT, ord("f")) == b"\x1bF"
    # A caller that already sends the capital gets the same bytes as before.
    assert term.encode_key(CHAR, ALT | SHIFT, ord("X")) == b"\x1bX"
