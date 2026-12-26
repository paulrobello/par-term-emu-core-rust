"""R3-040 (SVG backgrounds, reverse, concealed text) and R3-058 (include_scrollback)."""

import pytest
from par_term_emu_core_rust import ScreenshotConfig, Terminal


def _svg_body(term: Terminal, **kwargs: object) -> str:
    svg = bytes(term.screenshot(format="svg", **kwargs)).decode()
    return svg.split("</style>")[1]


def _png_size(data: bytes) -> tuple[int, int]:
    return int.from_bytes(data[16:20], "big"), int.from_bytes(data[20:24], "big")


def _history_terminal() -> Terminal:
    term = Terminal(10, 3, scrollback=100)
    term.process(b"".join(b"L%d\r\n" % i for i in range(20)))
    return term


def test_svg_draws_backgrounds_and_omits_concealed_text() -> None:
    term = Terminal(30, 2)
    term.process(
        b"\x1b[41mA\x1b[0m \x1b[44mBLUEBG\x1b[0m \x1b[7mREV\x1b[0m \x1b[8mHIDDEN\x1b[0m"
    )
    body = _svg_body(term)
    assert body.count("<rect") == 4  # canvas, red, blue, reversed
    assert "HIDDEN" not in body


@pytest.mark.parametrize("fmt", ["png", "bmp", "jpeg", "svg"])
def test_include_scrollback_changes_every_format(fmt: str) -> None:
    term = _history_terminal()
    assert bytes(term.screenshot(format=fmt)) != bytes(
        term.screenshot(format=fmt, include_scrollback=True)
    )


def test_include_scrollback_makes_the_image_taller() -> None:
    term = _history_terminal()
    plain = _png_size(bytes(term.screenshot()))
    full = _png_size(bytes(term.screenshot(include_scrollback=True)))
    config = ScreenshotConfig(include_scrollback=True)
    assert full[0] == plain[0]
    assert full[1] > plain[1]
    assert _png_size(bytes(term.screenshot_config(config))) == full
    assert ">L0 " in _svg_body(term, include_scrollback=True)
    assert ">L0 " not in _svg_body(term)


def test_oversized_history_names_the_limit() -> None:
    term = Terminal(100, 2, scrollback=4000)
    term.process(b"\r\n" * 3500)
    with pytest.raises(ValueError, match="100000000 pixels"):
        term.screenshot(include_scrollback=True, font_size=60.0)
    with pytest.raises(ValueError, match="65535"):
        term.screenshot(format="jpeg", include_scrollback=True)
