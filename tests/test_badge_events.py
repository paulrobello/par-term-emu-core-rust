"""Badge, DEC Special Graphics and hyperlink filter behaviour through Python."""

import base64

from par_term_emu_core_rust import Terminal


def badge_events(term: Terminal) -> list[str | None]:
    return [e["badge"] for e in term.poll_events() if e["type"] == "badge_changed"]


def badged(fmt: str) -> Terminal:
    term = Terminal(80, 24)
    encoded = base64.b64encode(fmt.encode()).decode()
    term.process_str(f"\x1b]1337;SetBadgeFormat={encoded}\x07")
    badge_events(term)
    return term


def test_program_changes_announce_the_badge() -> None:
    term = badged(r"\(title) \(columns)")
    term.process_str("\x1b]2;vim\x07")
    assert badge_events(term) == ["vim 80"]
    term.resize(100, 24)
    assert badge_events(term) == ["vim 100"]


def test_host_set_variable_is_not_announced() -> None:
    term = badged(r"\(v)")
    term.set_badge_session_variable("v", "host")
    term.process_str("\x07")
    assert badge_events(term) == []


def test_insecure_filter_closes_an_open_hyperlink() -> None:
    term = Terminal(20, 2)
    term.process_str("\x1b]8;;http://example.invalid/\x1b\\AB")
    term.set_disable_insecure_sequences(True)
    term.process_str("CD")
    assert term.get_hyperlink(0, 0) == "http://example.invalid/"
    assert term.get_hyperlink(2, 0) is None
