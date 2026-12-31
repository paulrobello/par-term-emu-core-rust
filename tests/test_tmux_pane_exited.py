"""TmuxNotification.exit_code for par-mux's %pane-exited (QA-190)."""

import pytest

from par_term_emu_core_rust import Terminal
from par_term_emu_core_rust._native import TmuxNotification


def _drain(line: str) -> list[TmuxNotification]:
    term = Terminal(80, 24)
    term.set_tmux_control_mode(True)
    term.process_str(line)
    return term.drain_tmux_notifications()


def test_pane_exited_carries_exit_code() -> None:
    notifications = _drain("%pane-exited %3 7\n")
    assert len(notifications) == 1
    n = notifications[0]
    assert n.notification_type == "pane-exited"
    assert n.pane_id == "%3"
    assert n.exit_code == 7
    # Deprecated duplicate, kept for one release.
    assert n.name == "7"


def test_pane_exited_without_code_is_none() -> None:
    notifications = _drain("%pane-exited %3\n")
    assert len(notifications) == 1
    n = notifications[0]
    assert n.notification_type == "pane-exited"
    assert n.pane_id == "%3"
    assert n.exit_code is None
    assert n.name is None


def test_other_notification_types_have_no_exit_code() -> None:
    notifications = _drain("%pane-respawned %3\n")
    assert len(notifications) == 1
    n = notifications[0]
    assert n.notification_type == "pane-respawned"
    assert n.pane_id == "%3"
    assert n.exit_code is None


def test_reply_block_text_is_not_a_notification() -> None:
    notifications = _drain("%begin 1 5 1\n%exit\n  text\n%end 1 5 1\n")
    assert [n.notification_type for n in notifications] == [
        "begin",
        "reply-body",
        "reply-body",
        "end",
    ]
    assert [n.data for n in notifications[1:3]] == [b"%exit", b"  text"]
    assert notifications[1].command_number == 5


@pytest.mark.parametrize(
    ("line", "reason"),
    [(b"%exit\r\n", None), (b"%exit too far behind\r\n", "too far behind")],
)
def test_exit_reports_its_reason(line: bytes, reason: str | None) -> None:
    term = Terminal(80, 24)
    term.set_tmux_control_mode(True)
    term.process(line)
    (notification,) = term.drain_tmux_notifications()
    assert notification.notification_type == "exit"
    assert notification.message == reason
