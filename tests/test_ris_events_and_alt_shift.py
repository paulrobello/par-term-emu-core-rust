"""A program's RIS is reported, and Alt+Shift+letter differs from Alt+letter."""

from par_term_emu_core_rust import Terminal

SHIFT, ALT = 1, 2
CHAR = 1


def test_ris_in_the_middle_of_a_feed_reports_the_cleared_history() -> None:
    term = Terminal(10, 3)
    term.process(b"a\r\n" * 10 + b"\x1bcafter")
    assert term.poll_screen_cleared_events() == [True]


def test_screen_cleared_event_counts_the_dropped_history() -> None:
    term = Terminal(10, 3, scrollback=5)
    term.process(b"a\r\n" * 20 + b"\x1b[3J\x1b[2J")
    cleared = [e for e in term.poll_events() if e["type"] == "screen_cleared"]
    assert cleared == [
        {
            "type": "screen_cleared",
            "include_scrollback": True,
            "lines_dropped": 5,
            "screen_top_row": 18,
            "alternate": False,
        },
        {
            "type": "screen_cleared",
            "include_scrollback": False,
            "lines_dropped": 0,
            "screen_top_row": 0,
            "alternate": False,
        },
    ]


def test_screen_cleared_events_name_the_screen_in_order() -> None:
    def screens(term: Terminal) -> list[bool]:
        events = term.poll_events()
        return [e["alternate"] for e in events if e["type"] == "screen_cleared"]

    term = Terminal(10, 3)
    term.process(b"\x1b[2J\x1b[?1049h\x1b[2J")
    assert screens(term) == [False, True]
    term.process(b"\x1b[2J\x1b[?1049l\x1b[2J")
    assert screens(term) == [True, False]


def test_alt_shift_letter_sends_the_capital() -> None:
    term = Terminal(10, 3)
    assert term.encode_key(CHAR, ALT, ord("f")) == b"\x1bf"
    assert term.encode_key(CHAR, ALT | SHIFT, ord("f")) == b"\x1bF"
    # A caller that already sends the capital gets the same bytes as before.
    assert term.encode_key(CHAR, ALT | SHIFT, ord("X")) == b"\x1bX"
