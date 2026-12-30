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


def _sample(term: Terminal, **kwargs: object) -> bytes:
    return bytes(term.screenshot(format="bmp", minimum_contrast=0.0, **kwargs))


def _sample_config(term: Terminal, **kwargs: object) -> bytes:
    config = ScreenshotConfig(format="bmp", minimum_contrast=0.0, **kwargs)
    return bytes(term.screenshot_config(config))


def _styled(data: bytes) -> Terminal:
    term = Terminal(20, 3)
    term.process(data)
    return term


@pytest.mark.parametrize("shoot", [_sample, _sample_config])
@pytest.mark.parametrize(
    ("data", "low", "high"),
    [
        (b"\x1b[2;37mMMMM", {"faint_text_alpha": 0.1}, {"faint_text_alpha": 1.0}),
        (b"\x1b[1;31mMMMM", {"bold_brightening": False}, {"bold_brightening": True}),
        (
            b"\x1b[1;31mMMMM",
            {"use_bold_color": False, "bold_color": (0, 0, 255)},
            {"use_bold_color": True, "bold_color": (0, 0, 255)},
        ),
    ],
)
def test_theme_arguments_take_effect(shoot, data: bytes, low: dict, high: dict) -> None:
    assert shoot(_styled(data), **low) != shoot(_styled(data), **high)


@pytest.mark.parametrize("shoot", [_sample, _sample_config])
@pytest.mark.parametrize(
    ("data", "setter", "low", "high"),
    [
        (b"\x1b[2;37mMMMM", "set_faint_text_alpha", 0.1, 1.0),
        (b"\x1b[1;31mMMMM", "set_bold_brightening", False, True),
        (b"\x1b[1;31mMMMM", "set_use_bold_color", False, True),
    ],
)
def test_omitted_theme_arguments_follow_the_terminal(
    shoot, data: bytes, setter: str, low: object, high: object
) -> None:
    def rendered(value: object) -> bytes:
        term = _styled(data)
        term.set_bold_color(0, 0, 255)
        getattr(term, setter)(value)
        return shoot(term)

    assert rendered(low) != rendered(high)


def test_svg_takes_the_link_and_bold_colors_and_the_faint_alpha() -> None:
    link = b"\x1b]8;;http://example.com\x1b\\"
    term = Terminal(20, 3)
    term.process(
        b"\x1b[1;31mBOLD\x1b[0m " + link + b"LINK\x1b[7mREV\x1b[0m\x1b]8;;\x1b\\"
    )
    body = _svg_body(
        term, link_color=(1, 2, 3), bold_color=(4, 5, 6), use_bold_color=True
    )
    assert 'fill="rgb(4,5,6)" class="bold">BOLD<' in body
    assert 'fill="rgb(1,2,3)">LINK<' in body
    # Reverse video swaps after the link colour: it becomes the background.
    assert 'fill="rgb(1,2,3)" />' in body
    bright = _svg_body(term, bold_brightening=True)
    assert bright != _svg_body(term, bold_brightening=False)
    faint = bytes(term.screenshot(format="svg", faint_text_alpha=0.25)).decode()
    assert ".dim { opacity: 0.25; }" in faint
    term.set_faint_text_alpha(0.75)
    themed = bytes(term.screenshot(format="svg")).decode()
    assert ".dim { opacity: 0.75; }" in themed


def test_placeholder_cells_show_their_image() -> None:
    def shot(image_id: int) -> bytes:
        term = Terminal(10, 3)
        term.process(b"\x1b_Ga=T,U=1,i=50,p=1,c=2,r=1,f=32,s=1,v=1,q=2;/wAA/w==\x1b\\")
        cells = "\U0010eeee\u0305\u0305\U0010eeee"
        term.process(f"\x1b[38;2;0;0;{image_id}m{cells}".encode())
        return bytes(term.screenshot(format="bmp"))

    assert shot(50) != shot(51)
