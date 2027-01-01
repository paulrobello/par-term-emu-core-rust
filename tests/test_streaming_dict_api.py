"""Characterization tests for the streaming Python dict API (ARC-003).

These tests pin the exact dict shape produced by
``decode_server_message`` / ``decode_client_message`` for every message
variant reachable through the public ``encode_*`` string API, plus the
``encode_*`` quirks that shape those dicts (default values, silently
ignored kwargs, silently dropped values).

The dict keys ARE the public Python API of the streaming codec: they are
consumed by tests, examples, and downstream clients, and must not change
when the codec implementation is refactored (e.g. the ARC-003
macro-generated conversion). Run against a streaming build:

    make dev-streaming && uv run pytest tests/test_streaming_dict_api.py -v

Not every ServerMessage variant has a case here; the decode arms of the
others are generated from the same enum fields as the covered variants.
"""

from __future__ import annotations

import re
from pathlib import Path

import pytest
from par_term_emu_core_rust import (
    StreamingConfig,
    decode_client_message,
    decode_server_message,
    encode_client_message,
    encode_server_message,
)

# Streaming is optional; par_term_emu_core_rust always exposes these classes
# but they raise RuntimeError at construction if the `streaming` feature
# wasn't enabled at build time, so skip cleanly when it wasn't.
try:
    StreamingConfig()
except (RuntimeError, TypeError):
    pytest.skip("Streaming feature not built", allow_module_level=True)

SERVER_VALID_TYPES = (
    "output, resize, title, bell, pong, connected, error, shutdown, cursor, "
    "refresh, action_notify, action_mark_line, mode_changed, graphics_added, "
    "hyperlink_added, badge_changed, selection_changed, clipboard_sync, "
    "shell_integration, cwd_changed, trigger_matched, user_var_changed, "
    "progress_bar_changed, system_stats, file_transfer_started, "
    "file_transfer_progress, file_transfer_completed, file_transfer_failed, "
    "upload_requested, screen_cleared, pointer_shape_changed"
)

CLIENT_VALID_TYPES = (
    "input, resize, ping, refresh, subscribe, snapshot_request, mouse, "
    "focus_change, paste, selection_request, clipboard_request"
)

THEME = {
    "name": "iterm2-dark",
    "background": (10, 11, 12),
    "foreground": (200, 201, 202),
    "normal": [(i, i, i) for i in range(8)],
    "bright": [(i + 1, i + 1, i + 1) for i in range(8)],
}

# (id, kwargs passed to encode_server_message, expected decoded dict).
# `type` is filled in from the id. These pin keys AND values, including the
# encode defaults and the deliberately-preserved quirks.
SERVER_CASES = [
    # `damage` takes no keyword: the decoded dict omits the key while empty.
    (
        "output",
        {"data": "hello", "timestamp": 999, "damage_generation": 4},
        {"data": "hello", "timestamp": 999, "damage_generation": 4},
    ),
    (
        "output",
        {"data": "esc\x1b[31m"},
        {"data": "esc\x1b[31m", "timestamp": None, "damage_generation": None},
    ),
    ("resize", {}, {"cols": 80, "rows": 24}),
    ("resize", {"cols": 132, "rows": 43}, {"cols": 132, "rows": 43}),
    ("title", {"title": "My Title"}, {"title": "My Title"}),
    ("title", {}, {"title": ""}),
    (
        "inline_image",
        {
            "image_id": 7,
            "pane_id": 3,
            "format": "rgba",
            "width": 4,
            "height": 2,
            "data": b"\x01\x02\x03\x04",
            "col": 12,
            "row": 34,
        },
        {
            "image_id": 7,
            "pane_id": 3,
            "format": "rgba",
            "width": 4,
            "height": 2,
            # kwargs bytes decode to the payload; the dict emits bytes.
            "data": b"\x01\x02\x03\x04",
            "col": 12,
            "row": 34,
            "pane": None,
            "cols": None,
            "rows": None,
        },
    ),
    (
        "inline_image",
        {
            "image_id": 8,
            "pane_id": 3,
            "format": "rgba",
            "width": 4,
            "height": 2,
            "data": b"\x01\x02\x03\x04",
            "col": 12,
            "row": 34,
            "pane": "pane-3",
        },
        {
            "image_id": 8,
            "pane_id": 3,
            "format": "rgba",
            "width": 4,
            "height": 2,
            "data": b"\x01\x02\x03\x04",
            "col": 12,
            "row": 34,
            "pane": "pane-3",
            "cols": None,
            "rows": None,
        },
    ),
    # A frame of an image shown at a cell size names the size.
    (
        "inline_image",
        {
            "image_id": 9,
            "format": "rgba",
            "width": 1,
            "height": 1,
            "data": b"\x01\x02\x03\x04",
            "col": 0,
            "row": 2,
            "cols": 20,
            "rows": 3,
        },
        {
            "image_id": 9,
            "pane_id": None,
            "format": "rgba",
            "width": 1,
            "height": 1,
            "data": b"\x01\x02\x03\x04",
            "col": 0,
            "row": 2,
            "pane": None,
            "cols": 20,
            "rows": 3,
        },
    ),
    ("bell", {}, {}),
    ("pong", {}, {}),
    (
        "connected",
        {
            "cols": 100,
            "rows": 30,
            "initial_screen": "screen\x1b[m",
            "session_id": "sess-1",
            "theme": THEME,
            "badge": "main",
            "faint_text_alpha": 0.7,
            "cwd": "/tmp",
            "modify_other_keys": 2,
            "client_id": "c-7",
            "readonly": True,
        },
        {
            "cols": 100,
            "rows": 30,
            "initial_screen": "screen\x1b[m",
            "session_id": "sess-1",
            "theme": THEME,
            "badge": "main",
            "faint_text_alpha": pytest.approx(0.7),
            "cwd": "/tmp",
            "modify_other_keys": 2,
            "client_id": "c-7",
            "readonly": True,
            "pointer_shape": None,
            "pane_create_allowed": None,
            "cwd_hostname": None,
            "cwd_is_local": None,
            "pane_resize_reflow": None,
            "drop_cell_supported": None,
        },
    ),
    (
        "connected",
        {"cols": 80, "rows": 24, "session_id": "s2"},
        {
            "cols": 80,
            "rows": 24,
            "initial_screen": None,
            "session_id": "s2",
            "theme": None,
            "badge": None,
            "faint_text_alpha": None,
            "cwd": None,
            "modify_other_keys": None,
            "client_id": None,
            "readonly": None,
            "pointer_shape": None,
            "pane_create_allowed": None,
            "cwd_hostname": None,
            "cwd_is_local": None,
            "pane_resize_reflow": None,
            "drop_cell_supported": None,
        },
    ),
    ("error", {"message": "boom", "code": "E42"}, {"message": "boom", "code": "E42"}),
    ("error", {}, {"message": "Unknown error", "code": None}),
    ("shutdown", {"reason": "bye"}, {"reason": "bye"}),
    ("shutdown", {}, {"reason": "Server shutdown"}),
    (
        "cursor",
        {"col": 3, "row": 4, "visible": False},
        {"col": 3, "row": 4, "visible": False},
    ),
    ("cursor", {}, {"col": 0, "row": 0, "visible": True}),
    (
        "refresh",
        {"cols": 9, "rows": 8, "screen_content": "abc"},
        {"cols": 9, "rows": 8, "screen_content": "abc"},
    ),
    ("refresh", {}, {"cols": 80, "rows": 24, "screen_content": ""}),
    (
        "action_notify",
        {"trigger_id": 5, "title": "T", "message": "M"},
        {"trigger_id": 5, "title": "T", "message": "M"},
    ),
    (
        "action_mark_line",
        {"trigger_id": 6, "row": 7, "label": "L", "color": (1, 2, 3)},
        {"trigger_id": 6, "row": 7, "label": "L", "color": (1, 2, 3)},
    ),
    (
        "mode_changed",
        {"mode": "mouse_tracking", "enabled": True},
        {"mode": "mouse_tracking", "enabled": True},
    ),
    (
        "graphics_added",
        {"row": 2, "format": "sixel"},
        {"row": 2, "format": "sixel", "pane": None},
    ),
    (
        "graphics_added",
        {"row": 3},
        {"row": 3, "format": None, "pane": None},
    ),
    (
        "graphics_added",
        {"row": 4, "pane": "pane-9"},
        {"row": 4, "format": None, "pane": "pane-9"},
    ),
    (
        "hyperlink_added",
        {"url": "https://x", "row": 1, "col": 2, "id": "i9"},
        {"url": "https://x", "row": 1, "col": 2, "id": "i9"},
    ),
    ("hyperlink_added", {"url": "u"}, {"url": "u", "row": 0, "col": 0, "id": None}),
    ("badge_changed", {"badge": "b"}, {"badge": "b"}),
    ("badge_changed", {}, {"badge": None}),
    ("pointer_shape_changed", {"shape": "ew-resize"}, {"shape": "ew-resize"}),
    ("pointer_shape_changed", {}, {"shape": None}),
    (
        "selection_changed",
        {
            "start_col": 1,
            "start_row": 2,
            "end_col": 3,
            "end_row": 4,
            "text": "sel",
            "mode": "line",
            "cleared": False,
        },
        {
            "start_col": 1,
            "start_row": 2,
            "end_col": 3,
            "end_row": 4,
            "text": "sel",
            "mode": "line",
            "cleared": False,
        },
    ),
    (
        "selection_changed",
        {},
        {
            "start_col": None,
            "start_row": None,
            "end_col": None,
            "end_row": None,
            "text": None,
            "mode": "chars",
            "cleared": False,
        },
    ),
    (
        "clipboard_sync",
        {"operation": "set", "content": "c", "target": "primary"},
        {"operation": "set", "content": "c", "target": "primary"},
    ),
    (
        "shell_integration",
        {
            "event_type": "command_finished",
            "command": "ls",
            "exit_code": 0,
            "timestamp": 12345,
            "cursor_line": 67,
        },
        {
            "event_type": "command_finished",
            "command": "ls",
            "exit_code": 0,
            "timestamp": 12345,
            "cursor_line": 67,
        },
    ),
    # With a timestamp the full constructor runs and optional fields flow.
    (
        "cwd_changed",
        {
            "new_cwd": "/new",
            "old_cwd": "/old",
            "hostname": "h",
            "username": "u",
            "timestamp": 99,
        },
        {
            "old_cwd": "/old",
            "new_cwd": "/new",
            "hostname": "h",
            "username": "u",
            "timestamp": 99,
            "is_local": True,
        },
    ),
    # Without a timestamp the fields still flow; is_local stays as passed.
    (
        "cwd_changed",
        {"new_cwd": "/n2", "old_cwd": "/o2", "hostname": "h2", "username": "u2"},
        {
            "old_cwd": "/o2",
            "new_cwd": "/n2",
            "hostname": "h2",
            "username": "u2",
            "timestamp": None,
            "is_local": None,
        },
    ),
    (
        "cwd_changed",
        {"new_cwd": "/n3", "is_local": False},
        {
            "old_cwd": None,
            "new_cwd": "/n3",
            "hostname": None,
            "username": None,
            "timestamp": None,
            "is_local": False,
        },
    ),
    (
        "trigger_matched",
        {
            "trigger_id": 1,
            "row": 2,
            "col": 3,
            "end_col": 5,
            "text": "hit",
            "captures": ["a", "b"],
            "timestamp": 77,
        },
        {
            "trigger_id": 1,
            "row": 2,
            "col": 3,
            "end_col": 5,
            "text": "hit",
            "captures": ["a", "b"],
            "timestamp": 77,
        },
    ),
    (
        "user_var_changed",
        {"name": "n", "value": "v", "old_value": "o"},
        {"name": "n", "value": "v", "old_value": "o"},
    ),
    (
        "user_var_changed",
        {"name": "n", "value": "v"},
        {"name": "n", "value": "v", "old_value": None},
    ),
    (
        "progress_bar_changed",
        {"action": "set", "id": "p1", "state": "error", "percent": 50, "label": "L"},
        {"action": "set", "id": "p1", "state": "error", "percent": 50, "label": "L"},
    ),
    (
        "progress_bar_changed",
        {"id": "p2"},
        {"action": "set", "id": "p2", "state": None, "percent": None, "label": None},
    ),
    # system_stats encode ignores all kwargs and emits the empty variant;
    # decode then omits the cpu/memory/disks/networks/load_average keys.
    (
        "system_stats",
        {"hostname": "ignored"},
        {
            "hostname": None,
            "os_name": None,
            "os_version": None,
            "kernel_version": None,
            "uptime_secs": None,
            "timestamp": None,
        },
    ),
    (
        "file_transfer_started",
        {"id": 9, "direction": "upload", "filename": "f.bin", "total_bytes": 10},
        {"id": 9, "direction": "upload", "filename": "f.bin", "total_bytes": 10},
    ),
    (
        "file_transfer_progress",
        {"id": 9, "bytes_transferred": 4, "total_bytes": 10},
        {"id": 9, "bytes_transferred": 4, "total_bytes": 10},
    ),
    (
        "file_transfer_completed",
        {"id": 9, "filename": "f.bin", "size": 10},
        {"id": 9, "filename": "f.bin", "size": 10},
    ),
    ("file_transfer_failed", {"id": 9, "reason": "io"}, {"id": 9, "reason": "io"}),
    ("file_transfer_failed", {"id": 1}, {"id": 1, "reason": "unknown"}),
    ("upload_requested", {"format": "base64"}, {"format": "base64"}),
    ("upload_requested", {}, {"format": "base64"}),
    # Upload replies (sent only to the uploading session).
    ("upload_started", {"upload_id": 7}, {"upload_id": 7}),
    ("upload_started", {}, {"upload_id": 0}),
    (
        "upload_finished",
        {"upload_id": 7, "path": "/tmp/f.bin", "error": "boom"},
        {"upload_id": 7, "path": "/tmp/f.bin", "error": "boom"},
    ),
    (
        "upload_finished",
        {"upload_id": 7, "path": "/tmp/f.bin"},
        {"upload_id": 7, "path": "/tmp/f.bin", "error": None},
    ),
    ("upload_finished", {}, {"upload_id": 0, "path": None, "error": None}),
    (
        "screen_cleared",
        {
            "include_scrollback": True,
            "lines_dropped": 5,
            "screen_top_row": 17,
            "alternate": True,
        },
        {
            "include_scrollback": True,
            "lines_dropped": 5,
            "screen_top_row": 17,
            "alternate": True,
        },
    ),
    (
        "screen_cleared",
        {},
        {
            "include_scrollback": False,
            "lines_dropped": 0,
            "screen_top_row": 0,
            "alternate": False,
        },
    ),
    # Pane creation (opt-in server-side; the reply echoes the client's
    # correlation id so a late reply can be matched).
    (
        "pane_created",
        {
            "correlation_id": "c1",
            "session_id": "$0",
            "window_id": "@3",
            "pane_id": "%6",
        },
        {
            "correlation_id": "c1",
            "session_id": "$0",
            "window_id": "@3",
            "pane_id": "%6",
        },
    ),
    (
        "pane_created",
        {},
        {"correlation_id": "", "session_id": "", "window_id": "", "pane_id": ""},
    ),
]

CLIENT_CASES = [
    ("input", {"data": "ls\r"}, {"data": "ls\r"}),
    ("input", {}, {"data": ""}),
    ("resize", {}, {"cols": 80, "rows": 24}),
    ("resize", {"cols": 20, "rows": 10}, {"cols": 20, "rows": 10}),
    ("ping", {}, {}),
    ("refresh", {}, {}),
    (
        "subscribe",
        {"events": ["output", "bell", "screen_cleared"]},
        {"events": ["output", "bell", "screen_cleared"]},
    ),
    # Unknown event names are silently dropped (filter_map).
    ("subscribe", {"events": ["output", "nope", "cwd"]}, {"events": ["output", "cwd"]}),
    ("subscribe", {}, {"events": []}),
    (
        "snapshot_request",
        {"scope": "recent", "max_commands": 5},
        {"scope": "recent", "max_commands": 5},
    ),
    ("snapshot_request", {}, {"scope": "visible", "max_commands": None}),
    (
        "mouse",
        {
            "col": 1,
            "row": 2,
            "button": 0,
            "shift": True,
            "ctrl": False,
            "alt": True,
            "event_type": "press",
        },
        {
            "col": 1,
            "row": 2,
            "button": 0,
            "shift": True,
            "ctrl": False,
            "alt": True,
            "event_type": "press",
        },
    ),
    (
        "mouse",
        {},
        {
            "col": 0,
            "row": 0,
            "button": 0,
            "shift": False,
            "ctrl": False,
            "alt": False,
            "event_type": "press",
        },
    ),
    ("focus_change", {"focused": False}, {"focused": False}),
    ("focus_change", {}, {"focused": True}),
    ("paste", {"content": "p"}, {"content": "p"}),
    (
        "selection_request",
        {"start_col": 1, "start_row": 2, "end_col": 3, "end_row": 4, "mode": "block"},
        {"start_col": 1, "start_row": 2, "end_col": 3, "end_row": 4, "mode": "block"},
    ),
    (
        "selection_request",
        {},
        {"start_col": 0, "start_row": 0, "end_col": 0, "end_row": 0, "mode": "chars"},
    ),
    (
        "clipboard_request",
        {"operation": "set", "content": "c", "target": "select"},
        {"operation": "set", "content": "c", "target": "select"},
    ),
    (
        "clipboard_request",
        {"operation": "get"},
        {"operation": "get", "content": None, "target": None},
    ),
    # Client uploads (mux-backed staging; the chunk payload rides kwargs
    # as bytes and the decoded dict emits bytes, like inline_image).
    (
        "upload_begin",
        {"filename": "f.bin", "total_bytes": 10},
        {"filename": "f.bin", "total_bytes": 10},
    ),
    ("upload_begin", {}, {"filename": "", "total_bytes": 0}),
    ("upload_chunk", {"data": b"\x01\x02\x03"}, {"data": b"\x01\x02\x03"}),
    ("upload_chunk", {}, {"data": b""}),
    ("upload_commit", {}, {"drop_col": None, "drop_row": None}),
    (
        "upload_commit",
        {"drop_col": 3, "drop_row": 4},
        {"drop_col": 3, "drop_row": 4},
    ),
    ("upload_abort", {}, {}),
    (
        "pane_create_request",
        {"correlation_id": "c1", "session_id": "$0"},
        {"correlation_id": "c1", "session_id": "$0", "name": None},
    ),
    (
        "pane_create_request",
        {"correlation_id": "c2", "session_id": "$0", "name": "agent-bench"},
        {"correlation_id": "c2", "session_id": "$0", "name": "agent-bench"},
    ),
    ("pane_create_request", {}, {"correlation_id": "", "session_id": "", "name": None}),
]


def roundtrip_server(message_type: str, kwargs: dict) -> dict:
    encoded = encode_server_message(message_type, **kwargs)
    return decode_server_message(bytes(encoded))


def roundtrip_client(message_type: str, kwargs: dict) -> dict:
    encoded = encode_client_message(message_type, **kwargs)
    return decode_client_message(bytes(encoded))


@pytest.mark.parametrize(
    ("message_type", "kwargs", "expected_fields"),
    SERVER_CASES,
    ids=[f"server-{t}-{i}" for i, (t, _, _) in enumerate(SERVER_CASES)],
)
def test_server_message_dict_shape(
    message_type: str, kwargs: dict, expected_fields: dict
) -> None:
    result = roundtrip_server(message_type, kwargs)
    assert result == {"type": message_type, **expected_fields}


@pytest.mark.parametrize(
    ("message_type", "kwargs", "expected_fields"),
    CLIENT_CASES,
    ids=[f"client-{t}-{i}" for i, (t, _, _) in enumerate(CLIENT_CASES)],
)
def test_client_message_dict_shape(
    message_type: str, kwargs: dict, expected_fields: dict
) -> None:
    result = roundtrip_client(message_type, kwargs)
    assert result == {"type": message_type, **expected_fields}


def test_connected_generates_uuid_session_id_by_default() -> None:
    result = roundtrip_server("connected", {"cols": 80, "rows": 24})
    session_id = result["session_id"]
    assert isinstance(session_id, str)
    assert re.fullmatch(
        r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", session_id
    )
    # Two encodes produce distinct session ids.
    other = roundtrip_server("connected", {"cols": 80, "rows": 24})
    assert other["session_id"] != session_id


def test_connected_theme_roundtrip_keeps_extra_keys_out() -> None:
    """Decode emits exactly the ThemeInfo fields for the theme."""
    theme = dict(THEME)
    theme["unexpected"] = "dropped-by-encode"
    result = roundtrip_server(
        "connected", {"cols": 1, "rows": 1, "session_id": "s", "theme": theme}
    )
    assert set(result["theme"].keys()) == set(THEME)


def test_connected_bad_theme_falls_back_to_none() -> None:
    result = roundtrip_server(
        "connected",
        {"cols": 1, "rows": 1, "session_id": "s", "theme": {"name": "partial"}},
    )
    assert result["theme"] is None


def test_encode_ignores_wrong_typed_values() -> None:
    # Wrong-typed kwargs silently fall back to defaults (extract().ok()).
    result = roundtrip_server("resize", {"cols": "not-a-number", "rows": 5})
    assert result == {"type": "resize", "cols": 80, "rows": 5}


def test_encode_server_unknown_type_lists_valid_types() -> None:
    with pytest.raises(RuntimeError, match="Unknown message type: nope"):
        encode_server_message("nope")


def test_api_reference_lists_every_server_message_type() -> None:
    with pytest.raises(RuntimeError) as raised:
        encode_server_message("nope")
    names = str(raised.value).split("Valid types:")[1].strip().split(", ")

    doc = Path(__file__).parent.parent / "docs" / "API_REFERENCE.md"
    section = doc.read_text(encoding="utf-8")
    section = section.split("### encode_server_message\n")[1]
    section = section.split("### encode_client_message\n")[0]
    rows = re.findall(r'^\| `"(\w+)"` \|', section, re.MULTILINE)

    assert sorted(rows) == sorted(names)


def test_encode_client_unknown_type_lists_valid_types() -> None:
    with pytest.raises(RuntimeError, match="Unknown message type: nope"):
        encode_client_message("nope")


def test_decode_garbage_raises() -> None:
    with pytest.raises(RuntimeError, match="Decoding error"):
        decode_server_message(b"\xff\xff\xff\xff")
    with pytest.raises(RuntimeError, match="Decoding error"):
        decode_client_message(b"\xff\xff\xff\xff")


@pytest.mark.parametrize(
    "data", [b"\x1b[M \xf0\xf1", bytearray(b"\x1b[M \xf0\xf1"), "ls\r"]
)
def test_input_data_reaches_the_wire(data: bytes | bytearray | str) -> None:
    """bytes and bytearray go unchanged, str as UTF-8."""
    want = data.encode() if isinstance(data, str) else bytes(data)
    assert want in encode_client_message("input", data=data)


def test_decoded_theme_can_be_encoded_again() -> None:
    message = {"cols": 1, "rows": 1, "session_id": "s", "theme": THEME}
    theme = roundtrip_server("connected", message)["theme"]
    assert theme == THEME
    again = roundtrip_server("connected", {**message, "theme": theme})
    assert again["theme"] == THEME


def test_decoded_agent_carries_workspace_project_and_pane_label():
    """A roster is encoded empty by design, so the message is built by hand."""

    def field(number: int, body: bytes) -> bytes:
        tag = number << 3 | 2
        head = bytes([tag]) if tag < 128 else bytes([tag & 127 | 128, tag >> 7])
        return head + bytes([len(body)]) + body

    proto = Path(__file__).resolve().parent.parent / "proto" / "terminal.proto"
    text = re.sub(r"//.*", "", proto.read_text())

    def number(message: str, name: str) -> int:
        body = text[text.index(f"message {message} {{") :]
        found = re.search(rf"\b{name} = (\d+)", body)
        assert found, name
        return int(found.group(1))

    wanted = {"workspace": "+2", "project": "web", "pane_label": "build"}
    entry = b"".join(
        field(number("AgentEntry", name), value.encode())
        for name, value in wanted.items()
    )
    roster = field(number("ServerMessage", "agent_roster"), field(1, entry))
    (agent,) = decode_server_message(b"\0" + roster)["agents"]
    assert {key: agent[key] for key in wanted} == wanted


def test_connected_optional_fields_roundtrip() -> None:
    fields = {
        "badge": "b",
        "faint_text_alpha": 0.5,
        "cwd": "/a",
        "modify_other_keys": 2,
        "client_id": "c",
        "readonly": True,
        "pointer_shape": "text",
        "pane_create_allowed": True,
        "cwd_hostname": "h",
        "cwd_is_local": True,
        "pane_resize_reflow": True,
        "drop_cell_supported": True,
    }
    decoded = roundtrip_server(
        "connected", {"cols": 80, "rows": 24, "session_id": "s", **fields}
    )
    assert {key: decoded[key] for key in fields} == fields


def test_decoded_connected_message_encodes_to_the_same_message() -> None:
    first = roundtrip_server(
        "connected",
        {"cols": 80, "rows": 24, "readonly": False, "badge": "b"},
    )
    assert (first["readonly"], first["badge"]) == (False, "b")
    kwargs = {key: value for key, value in first.items() if key != "type"}
    assert roundtrip_server("connected", kwargs) == first
