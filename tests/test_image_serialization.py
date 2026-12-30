"""Tests for image metadata serialization for session persistence."""

import base64
import copy
import json
import tempfile
import time
import zlib
from pathlib import Path

import pytest
from conftest import WAIT
from par_term_emu_core_rust import Terminal


def _create_sixel_graphic(term: Terminal) -> None:
    """Helper to add a sixel graphic to the terminal."""
    sixel = (
        "\x1bPq"  # DCS Sixel start
        '"1;1;2;6'  # raster: pan=1, pad=1, width=2, height=6
        "#0;2;100;0;0"  # define color 0 = red
        "#0"  # select color 0
        "~~"  # two columns filled
        "\x1b\\"  # ST
    )
    term.process_str(sixel)


def test_export_graphics_json_empty():
    """Exporting with no graphics returns valid JSON with empty arrays."""
    term = Terminal(80, 24)
    json_str = term.export_graphics_json()
    data = json.loads(json_str)
    assert data["version"] == 1
    assert data["placements"] == []
    assert data["scrollback"] == []
    assert data["animations"] == []


def test_export_graphics_json_with_sixel():
    """Exporting after adding a sixel graphic produces valid JSON."""
    term = Terminal(80, 24)
    _create_sixel_graphic(term)
    assert term.graphics_count() >= 1

    json_str = term.export_graphics_json()
    data = json.loads(json_str)

    assert data["version"] == 1
    assert len(data["placements"]) >= 1

    placement = data["placements"][0]
    assert placement["protocol"] == "Sixel"
    assert "data" in placement
    assert placement["data"]["type"] == "Inline"
    assert isinstance(placement["data"]["value"], str)  # base64 string
    assert placement["width"] > 0
    assert placement["height"] > 0


def test_import_graphics_json_round_trip():
    """Graphics exported from one terminal can be imported into another."""
    term1 = Terminal(80, 24)
    _create_sixel_graphic(term1)
    original_count = term1.graphics_count()
    assert original_count >= 1

    json_str = term1.export_graphics_json()

    # Import into a new terminal
    term2 = Terminal(80, 24)
    assert term2.graphics_count() == 0
    restored = term2.import_graphics_json(json_str)
    assert restored == original_count
    assert term2.graphics_count() == original_count


def test_import_graphics_preserves_metadata():
    """Imported graphics should preserve placement metadata."""
    term1 = Terminal(80, 24)
    _create_sixel_graphic(term1)

    original = term1.graphics_at_row(0)[0]
    original_width = original.width
    original_height = original.height
    original_protocol = original.protocol
    original_display_mode = original.placement.display_mode

    json_str = term1.export_graphics_json()

    term2 = Terminal(80, 24)
    term2.import_graphics_json(json_str)

    restored = term2.graphics_at_row(0)[0]
    assert restored.width == original_width
    assert restored.height == original_height
    assert restored.protocol == original_protocol
    assert restored.placement.display_mode == original_display_mode


def test_import_clears_existing_graphics():
    """Importing should clear existing graphics first."""
    term = Terminal(80, 24)
    _create_sixel_graphic(term)
    assert term.graphics_count() >= 1

    # Export, then add another graphic
    json_str = term.export_graphics_json()
    _create_sixel_graphic(term)
    before_import = term.graphics_count()

    # Import should reset to the exported state
    restored = term.import_graphics_json(json_str)
    assert term.graphics_count() < before_import
    assert term.graphics_count() == restored


def test_import_invalid_json_raises_error():
    """Importing invalid JSON should raise an error."""
    term = Terminal(80, 24)
    try:
        term.import_graphics_json("not valid json")
        assert False, "Expected an error"
    except RuntimeError:
        pass


def test_export_import_preserves_pixel_data():
    """Pixel data should survive serialization round trip."""
    term1 = Terminal(80, 24)
    _create_sixel_graphic(term1)

    original = term1.graphics_at_row(0)[0]
    original_pixels = original.pixels()
    assert len(original_pixels) > 0

    json_str = term1.export_graphics_json()

    term2 = Terminal(80, 24)
    term2.import_graphics_json(json_str)

    restored = term2.graphics_at_row(0)[0]
    restored_pixels = restored.pixels()
    assert restored_pixels == original_pixels


def test_export_to_file_and_reimport():
    """Full workflow: export to file, read back, import."""
    term1 = Terminal(80, 24)
    _create_sixel_graphic(term1)

    with tempfile.NamedTemporaryFile(
        mode="w", suffix=".json", delete=False, encoding="utf-8"
    ) as f:
        f.write(term1.export_graphics_json())
        tmp_path = f.name

    try:
        with open(tmp_path, encoding="utf-8") as f:
            json_str = f.read()

        term2 = Terminal(80, 24)
        count = term2.import_graphics_json(json_str)
        assert count >= 1
        assert term2.graphics_count() == count
    finally:
        Path(tmp_path).unlink()


def test_multiple_graphics_round_trip():
    """Multiple graphics of different types survive serialization."""
    term = Terminal(80, 24)

    # Add two sixel graphics
    _create_sixel_graphic(term)
    _create_sixel_graphic(term)
    original_count = term.graphics_count()
    assert original_count >= 2

    json_str = term.export_graphics_json()

    term2 = Terminal(80, 24)
    restored = term2.import_graphics_json(json_str)
    assert restored == original_count
    assert term2.graphics_count() == original_count


def _kitty(control: str, data: bytes = b"") -> bytes:
    payload = b";" + base64.b64encode(data) if data else b""
    return b"\x1b_G" + control.encode() + payload + b"\x1b\\"


RED = b"\xff\x00\x00\xff"
GREEN = b"\x00\xff\x00\xff"


def _state(term: Terminal) -> dict:
    return json.loads(term.export_graphics_json())


def _placed(term: Terminal) -> list:
    return sorted(
        (p["kitty_image_id"], p["kitty_placement_id"])
        for p in _state(term)["placements"]
    )


def _animated_source() -> Terminal:
    term = Terminal(80, 24)
    term.process(
        _kitty("a=T,i=1,p=1,s=1,v=1,C=1,q=2", RED)
        + _kitty("a=a,i=1,r=1,z=20,q=2")
        + _kitty("a=f,i=1,s=1,v=1,z=20,q=2", GREEN)
    )
    return term


def _ticks(term: Terminal, deadline_s: float = WAIT) -> list:
    """Poll until an animation changes a frame, or the deadline passes."""
    end = time.monotonic() + deadline_s
    while time.monotonic() < end:
        changed = term.update_animations()
        if changed:
            return changed
    return []


def _bad_second_placement(data: dict) -> None:
    data["placements"][1]["width"] = 9


def _bad_scrollback_entry(data: dict) -> None:
    entry = copy.deepcopy(data["placements"][0])
    entry["width"] = 9
    data["scrollback"].append(entry)


def _bad_frame_base64(data: dict) -> None:
    data["animations"][0]["frames"][1]["data"] = {"type": "Inline", "value": "!"}


def _short_frame(data: dict) -> None:
    data["animations"][0]["frames"][1]["data"] = {"type": "Inline", "value": "AA=="}


@pytest.mark.parametrize(
    "spoil",
    [_bad_second_placement, _bad_scrollback_entry, _bad_frame_base64, _short_frame],
)
def test_refused_import_changes_nothing(spoil):
    source = _animated_source()
    source.process(_kitty("a=T,i=2,p=1,s=1,v=1,C=1,q=2", RED))
    data = _state(source)
    spoil(data)

    term = _animated_source()
    term.process(_kitty("a=T,i=9,p=9,s=1,v=1,C=1,q=2", GREEN))
    before = _state(term)
    with pytest.raises((RuntimeError, ValueError)):
        term.import_graphics_json(json.dumps(data))
    assert _state(term) == before


def test_shared_pixels_are_exported_once_and_stay_shared():
    side = 1024
    term = Terminal(80, 24)
    term.process(
        _kitty(f"a=t,i=1,o=z,s={side},v={side},q=2", zlib.compress(RED * side * side))
    )
    for i in range(100):
        term.process(
            b"\x1b[%d;1H" % (1 + i % 24) + _kitty(f"a=p,i=1,p={i + 1},C=1,c=1,r=1,q=2")
        )
    assert term.graphics_count() == 100

    text = term.export_graphics_json()
    assert len(text) < 2 * (side * side * 4 * 4 // 3)

    other = Terminal(80, 24)
    assert other.import_graphics_json(text) == 100
    assert other.graphics_count() == 100
    # Still one shared buffer, so it is written once again.
    assert len(other.export_graphics_json()) < 2 * (side * side * 4 * 4 // 3)


def test_buffer_index_outside_the_list_is_refused():
    term = _animated_source()
    data = _state(term)
    data["placements"][0]["data"] = {"type": "Buffer", "value": 99}
    with pytest.raises((RuntimeError, ValueError), match="buffer"):
        term.import_graphics_json(json.dumps(data))


def test_round_trip_keeps_stored_images_and_animation_commands():
    source = _animated_source()
    source.process(_kitty("a=t,i=7,s=1,v=1,q=2", RED))
    term = Terminal(80, 24)
    term.process(_kitty("a=t,i=30,s=1,v=1,q=2", RED))
    term.import_graphics_json(source.export_graphics_json())

    term.drain_responses()
    term.process(b"\x1b[9;9H" + _kitty("a=p,i=7,p=1,C=1"))
    term.process(_kitty("a=p,i=1,p=2,C=1"))
    term.process(_kitty("a=f,i=1,s=1,v=1,z=20", RED))
    term.process(_kitty("a=p,i=30,p=1,C=1"))
    replies = term.drain_responses()
    assert replies.count(b";OK") >= 3, replies
    # The image the target had is gone with the rest of its graphics.
    assert replies.count(b"ENOENT") == 1, replies

    term.process(_kitty("a=a,i=1,c=2,q=2"))
    assert term.graphics_at_row(0)[0].get_pixel(0, 0) == (0, 255, 0, 255)


def test_round_trip_keeps_virtual_placements_and_their_children():
    source = Terminal(80, 24)
    source.process(
        _kitty("a=t,i=1,s=1,v=1,q=2", RED)
        + _kitty("a=p,i=1,p=1,U=1,c=2,r=2,q=2")
        + _kitty("a=t,i=2,s=1,v=1,q=2", RED)
        + _kitty("a=p,i=2,p=1,P=1,Q=1,C=1,q=2")
    )
    assert _placed(source) == [(2, 1)]
    term = Terminal(80, 24)
    term.import_graphics_json(source.export_graphics_json())
    term.process(
        b"\x1b[9;9H"
        + _kitty("a=T,i=77,p=1,s=1,v=1,C=1,q=2", RED)
        + _kitty("a=d,d=i,i=77,q=2")
    )
    assert _placed(term) == [(2, 1)]


def test_file_without_the_new_lists_still_loads():
    source = Terminal(80, 24)
    _create_sixel_graphic(source)
    data = _state(source)
    for key in ("buffers", "images", "virtual_placements"):
        data.pop(key, None)
    term = Terminal(80, 24)
    assert term.import_graphics_json(json.dumps(data)) == 1


def test_imported_graphics_get_new_ids_in_saved_order():
    probe = Terminal(80, 24)
    probe.process(_kitty("a=T,i=1,s=1,v=1,C=1,q=2", RED))

    source = Terminal(80, 24)
    source.process(
        _kitty("a=t,i=1,s=1,v=1,q=2", RED)
        + _kitty("a=t,i=2,s=1,v=1,q=2", RED)
        + b"\x1b[5;5H"
        + _kitty("a=p,i=1,p=1,C=1,q=2")
        + _kitty("a=p,i=2,p=1,P=1,Q=1,H=3,q=2")
    )
    data = _state(source)
    # Saved ids that the next new graphics would get, newest listed first.
    probe.process(_kitty("a=T,i=2,s=1,v=1,C=1,q=2", RED))
    next_id = max(p["id"] for p in _state(probe)["placements"]) + 1
    data["placements"][0]["id"] = next_id + 1
    data["placements"][1]["id"] = next_id

    term = Terminal(80, 24)
    term.import_graphics_json(json.dumps(data))
    term.process(
        b"\x1b[10;1H"
        + _kitty("a=T,i=50,p=1,s=1,v=1,C=1,q=2", RED)
        + _kitty("a=T,i=51,p=1,s=1,v=1,C=1,q=2", RED)
    )
    ids = {p["kitty_image_id"]: p["id"] for p in _state(term)["placements"]}
    assert len(set(ids.values())) == 4, ids
    assert ids[2] < ids[1], ids
    term.process(_kitty("a=d,d=i,i=1,p=1"))
    assert _placed(term) == [(50, 1), (51, 1)]


def test_imported_playing_animation_keeps_playing():
    source = _animated_source()
    source.process(_kitty("a=a,i=1,s=3,v=1,q=2"))
    term = Terminal(80, 24)
    term.import_graphics_json(source.export_graphics_json())
    before = term.graphics_at_row(0)[0].get_pixel(0, 0)
    assert _ticks(term) == [1]
    assert term.graphics_at_row(0)[0].get_pixel(0, 0) != before


@pytest.mark.parametrize("control", ["a=a,i=1,s=1,q=2", None])
def test_imported_stopped_or_paused_animation_stays_still(control):
    source = _animated_source()
    if control:
        source.process(_kitty("a=a,i=1,s=3,v=1,q=2") + _kitty(control))
    data = _state(source)
    if control is None:
        data["animations"][0]["state"] = "Paused"
    term = Terminal(80, 24)
    term.import_graphics_json(json.dumps(data))
    assert _ticks(term, 0.2) == []


def test_export_graphics_json_keeps_kitty_loading_mode():
    """An animation started with s=2 still waits for frames after a restore."""
    term = Terminal(10, 4)
    term.process(b"\x1b_Ga=T,f=32,i=1,s=1,v=1,q=2;/wAA/w==\x1b\\")
    term.process(b"\x1b_Ga=f,f=32,i=1,s=1,v=1,q=2;AP8A/w==\x1b\\")
    term.process(b"\x1b_Ga=a,i=1,s=2,q=2\x1b\\")
    restored = Terminal(10, 4)
    restored.import_graphics_json(term.export_graphics_json())
    [animation] = json.loads(restored.export_graphics_json())["animations"]
    assert (animation["state"], animation["loading"]) == ("Playing", True)
