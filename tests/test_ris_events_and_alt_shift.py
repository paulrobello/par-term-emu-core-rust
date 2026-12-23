"""A program's RIS is reported."""

from par_term_emu_core_rust import Terminal

def test_ris_in_the_middle_of_a_feed_reports_the_cleared_history() -> None:
    term = Terminal(10, 3)
    term.process(b"a\r\n" * 10 + b"\x1bcafter")
    assert term.poll_screen_cleared_events() == [True]
