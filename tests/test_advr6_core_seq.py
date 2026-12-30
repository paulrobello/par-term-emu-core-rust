"""Escape-sequence behaviour seen through the Python bindings."""

from par_term_emu_core_rust import Terminal


def _events(term: Terminal, data: str) -> list[dict]:
    term.process_str(data)
    return term.poll_events()


def test_title_keeps_semicolons() -> None:
    term = Terminal(40, 5)
    term.process_str("\x1b]2;make clean; make test\x07")
    assert term.title() == "make clean; make test"


def test_osc99_control_message_is_not_a_notification() -> None:
    term = Terminal(40, 5)
    term.process_str("\x1b]99;i=a:p=?;\x1b\\")
    assert not term.has_notifications()


def test_keyboard_protocol_changes_raise_mode_changed() -> None:
    term = Terminal(40, 5)
    for data, enabled in (("\x1b[=3u", True), ("\x1b[<u", False)):
        changes = [e for e in _events(term, data) if e["type"] == "mode_changed"]
        assert [(e["mode"], e["enabled"]) for e in changes] == [
            ("keyboard_protocol", enabled)
        ]
    assert term.keyboard_flags() == 0


def test_full_reset_announces_title_and_pointer() -> None:
    term = Terminal(40, 5)
    _events(term, "\x1b]2;t\x07\x1b]22;text\x07")
    kinds = [e["type"] for e in _events(term, "\x1bc")]
    assert kinds == ["title_changed", "pointer_shape_changed", "screen_cleared"]
