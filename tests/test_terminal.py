#!/usr/bin/env python3
"""
Tests for par_term_emu
"""

import base64
import threading

import pytest
from par_term_emu_core_rust import ScreenshotConfig, Terminal


def test_terminal_creation():
    """Test creating a terminal"""
    term = Terminal(80, 24)
    assert term.size() == (80, 24)


def test_terminal_invalid_size():
    """Test that invalid sizes raise an error"""
    with pytest.raises(ValueError):
        Terminal(0, 24)
    with pytest.raises(ValueError):
        Terminal(80, 0)


def test_basic_text():
    """Test writing basic text"""
    term = Terminal(80, 24)
    term.process_str("Hello, World!")

    content = term.content()
    assert "Hello, World!" in content


def test_newlines():
    """Test handling newlines"""
    term = Terminal(80, 24)
    term.process_str("Line 1\nLine 2\nLine 3")

    lines = term.content().split("\n")
    assert "Line 1" in lines[0]
    assert "Line 2" in lines[1]
    assert "Line 3" in lines[2]


def test_cursor_position():
    """Test cursor positioning"""
    term = Terminal(80, 24)
    term.process_str("Test")

    col, row = term.cursor_position()
    assert col == 4
    assert row == 0


def test_cursor_movement():
    """Test ANSI cursor movement"""
    term = Terminal(80, 24)
    term.process_str("\x1b[5;10HA")  # Move to row 5, col 10 and write 'A'

    char = term.get_char(9, 4)  # 0-indexed
    assert char == "A"


def test_colors():
    """Test ANSI color codes"""
    term = Terminal(80, 24)
    term.process_str("\x1b[31mRed\x1b[0m")

    content = term.content()
    assert "Red" in content


def test_rgb_colors():
    """Test 24-bit RGB colors"""
    term = Terminal(80, 24)
    term.process_str("\x1b[38;2;255;0;0mRed\x1b[0m")

    # Get foreground color of first character
    fg_color = term.get_fg_color(0, 0)
    assert fg_color is not None
    r, _g, _b = fg_color
    assert r == 255


def test_text_attributes():
    """Test text attributes"""
    term = Terminal(80, 24)
    term.process_str("\x1b[1;4mBold and underlined\x1b[0m")

    attrs = term.get_attributes(0, 0)
    assert attrs is not None
    assert attrs.bold is True
    assert attrs.underline is True


def test_clear_screen():
    """Test clearing the screen"""
    term = Terminal(80, 24)
    term.process_str("Some text")
    term.process_str("\x1b[2J")  # Clear screen

    content = term.content()
    assert "Some text" not in content


def test_scrollback():
    """Test scrollback buffer"""
    term = Terminal(40, 5, scrollback=100)

    # Write more lines than terminal height
    for i in range(10):
        term.process_str(f"Line {i}\n")

    assert term.scrollback_len() > 0


@pytest.mark.parametrize("fmt", ["plain", "html", "ansi"])
def test_export_scrollback_max_lines_keeps_newest(fmt: str) -> None:
    """max_lines is a tail limit: the newest lines, in the full export's order."""
    term = Terminal(20, 3, scrollback=100)
    for i in range(12):
        term.process_str(f"row-{i:02}\r\n")
    newest = f"row-{term.scrollback_len() - 1:02}"

    def body(text: str) -> list[str]:
        if fmt == "html":
            text = text.removeprefix("<pre>\n").removesuffix("</pre>")
        return text.splitlines()

    full = body(term.export_scrollback(fmt))
    tail = body(term.export_scrollback(fmt, max_lines=2))
    assert tail == full[:2]
    assert newest in tail[0]
    assert all("row-00" not in line for line in tail)


def test_resize():
    """Test terminal resizing"""
    term = Terminal(80, 24)
    term.process_str("Test")

    term.resize(100, 30)
    assert term.size() == (100, 30)

    # Content should be preserved
    content = term.content()
    assert "Test" in content


def test_resize_invalid():
    """Test that invalid resize raises an error"""
    term = Terminal(80, 24)

    with pytest.raises(ValueError):
        term.resize(0, 24)
    with pytest.raises(ValueError):
        term.resize(80, 0)


def test_reset():
    """Test resetting the terminal"""
    term = Terminal(80, 24)
    term.process_str("Some content")

    term.reset()
    content = term.content()

    # After reset, content should be empty
    assert content.strip() == "" or all(c == " " or c == "\n" for c in content)


def test_get_line():
    """Test getting a specific line"""
    term = Terminal(80, 24)
    term.process_str("First line\nSecond line")

    line0 = term.get_line(0)
    line1 = term.get_line(1)

    assert line0 is not None
    assert "First line" in line0
    assert line1 is not None
    assert "Second line" in line1


def test_terminal_title():
    """Test setting terminal title via OSC sequence"""
    term = Terminal(80, 24)
    term.process_str("\x1b]0;Test Title\x07")

    assert term.title() == "Test Title"


def test_cursor_visibility():
    """Test cursor visibility control"""
    term = Terminal(80, 24)
    assert term.cursor_visible() is True

    term.process_str("\x1b[?25l")  # Hide cursor
    assert term.cursor_visible() is False

    term.process_str("\x1b[?25h")  # Show cursor
    assert term.cursor_visible() is True


def test_repr():
    """Test string representation"""
    term = Terminal(80, 24)
    repr_str = repr(term)
    assert "80" in repr_str
    assert "24" in repr_str


# VT220 Editing Tests
def test_insert_lines():
    """Test VT220 IL (Insert Lines) command"""
    term = Terminal(80, 24)
    term.process_str("Line 0\nLine 1\nLine 2\nLine 3\nLine 4")
    term.process_str("\x1b[2;1H")  # Move to row 2, col 1
    term.process_str("\x1b[2L")  # Insert 2 lines

    line1 = term.get_line(1)
    assert line1.strip() == ""  # Line 1 should be blank

    line3 = term.get_line(3)
    assert "Line 1" in line3  # Original line 1 should move to row 3


def test_delete_lines():
    """Test VT220 DL (Delete Lines) command"""
    term = Terminal(80, 24)
    term.process_str("Line 0\nLine 1\nLine 2\nLine 3\nLine 4")
    term.process_str("\x1b[2;1H")  # Move to row 2, col 1
    term.process_str("\x1b[2M")  # Delete 2 lines

    line1 = term.get_line(1)
    assert "Line 3" in line1  # Line 3 should move up to row 1


def test_insert_characters():
    """Test VT220 ICH (Insert Characters) command"""
    term = Terminal(80, 24)
    term.process_str("ABCDEFGH")
    term.process_str("\x1b[1;4H")  # Move to col 4 (after C)
    term.process_str("\x1b[3@")  # Insert 3 characters

    line0 = term.get_line(0)
    assert "ABC" in line0
    assert "DEFGH" in line0


def test_delete_characters():
    """Test VT220 DCH (Delete Characters) command"""
    term = Terminal(80, 24)
    term.process_str("ABCDEFGH")
    term.process_str("\x1b[1;3H")  # Move to col 3 (C)
    term.process_str("\x1b[2P")  # Delete 2 characters

    line0 = term.get_line(0)
    assert "ABEFGH" in line0


def test_erase_characters():
    """Test VT220 ECH (Erase Characters) command"""
    term = Terminal(80, 24)
    term.process_str("ABCDEFGH")
    term.process_str("\x1b[1;3H")  # Move to col 3 (C)
    term.process_str("\x1b[3X")  # Erase 3 characters

    line0 = term.get_line(0)
    assert "AB" in line0
    assert "FGH" in line0


# Scrolling Region Tests
def test_scroll_region_basic():
    """Test setting scroll region with DECSTBM"""
    term = Terminal(80, 24)
    term.process_str("\x1b[5;10r")  # Set scroll region lines 5-10

    # Verify by testing cursor movement behavior
    _col, row = term.cursor_position()
    # After setting scroll region, cursor should move to home
    assert row == 0


def test_scroll_region_scroll_up():
    """Test scrolling within a region"""
    term = Terminal(80, 10)
    for i in range(10):
        term.process_str(f"Line {i}\r\n")

    term.process_str("\x1b[3;7r")  # Set scroll region lines 3-7 (1-indexed)
    term.process_str("\x1b[3;1H")  # Move to line 3 (row 2 in 0-indexed)
    term.process_str("\x1b[1M")  # Delete line at cursor (scrolls region up)

    # After DL at row 2 within scroll region, row 2 should have what was row 3
    line2 = term.get_line(2)
    assert "Line 4" in line2  # Line 3 (row 2) is deleted, Line 4 (row 3) moves up


def test_scroll_up_command():
    """Test CSI S (Scroll Up) command"""
    term = Terminal(80, 5)
    for i in range(5):
        term.process_str(f"Line {i}\r\n")

    term.process_str("\x1b[2S")  # Scroll up 2 lines

    # Top lines should contain what was at lines 2-4
    line0 = term.get_line(0)
    assert "Line 2" in line0 or "Line 3" in line0


def test_scroll_down_command():
    """Test CSI T (Scroll Down) command"""
    term = Terminal(80, 5)
    for i in range(5):
        term.process_str(f"Line {i}\r\n")

    term.process_str("\x1b[1;1H")  # Move to top
    term.process_str("\x1b[2T")  # Scroll down 2 lines

    # First lines should be blank
    line0 = term.get_line(0)
    assert line0.strip() == ""


# Tab Stop Tests
def test_tab_default_behavior():
    """Test default tab stops (every 8 columns)"""
    term = Terminal(80, 24)
    term.process_str("A\t")  # Write A then tab

    col, _row = term.cursor_position()
    assert col == 8  # Should tab to column 8


def test_set_tab_stop():
    """Test HTS (Set Tab Stop)"""
    term = Terminal(80, 24)
    term.process_str("\x1b[5G")  # Move to column 5
    term.process_str("\x1bH")  # Set tab stop
    term.process_str("\x1b[1G")  # Move to column 1
    term.process_str("\t")  # Tab

    col, _row = term.cursor_position()
    assert col == 4 or col == 5  # Should tab to custom stop


def test_clear_tab_stop():
    """Test TBC (Clear Tab Stop)"""
    term = Terminal(80, 24)
    term.process_str("\x1b[9G")  # Move to column 9 (tab stop at 8)
    term.process_str("\x1b[0g")  # Clear tab stop at current position
    term.process_str("\x1b[1G")  # Move to column 1
    term.process_str("\t")  # Tab

    col, _row = term.cursor_position()
    # Should skip the cleared tab stop
    assert col >= 15  # Should tab to next available stop


def test_clear_all_tab_stops():
    """Test clearing all tab stops"""
    term = Terminal(80, 24)
    term.process_str("\x1b[3g")  # Clear all tab stops
    term.process_str("\t")  # Try to tab

    col, _row = term.cursor_position()
    # Without tab stops, should go to end of line
    assert col >= 79


def test_forward_tabulation():
    """Test CHT (Cursor Forward Tabulation)"""
    term = Terminal(80, 24)
    term.process_str("\x1b[2I")  # Forward 2 tab stops

    col, _row = term.cursor_position()
    assert col == 16  # From 0 to 8, then to 16


def test_backward_tabulation():
    """Test CBT (Cursor Backward Tabulation)"""
    term = Terminal(80, 24)
    term.process_str("\x1b[20G")  # Move to column 20
    term.process_str("\x1b[1Z")  # Backward 1 tab stop

    col, _row = term.cursor_position()
    assert col == 16  # Should be at tab stop 16


# Wide Character and Unicode Tests
def test_wide_character():
    """Test handling of wide characters (CJK)"""
    term = Terminal(80, 24)
    term.process_str("中")  # Chinese character (2 cells wide)

    col, _row = term.cursor_position()
    assert col == 2  # Wide character should advance cursor by 2


def test_emoji():
    """Test handling of emoji"""
    term = Terminal(80, 24)
    term.process_str("😀")  # Emoji

    content = term.content()
    assert "😀" in content or "?" in content  # Should contain emoji or replacement


def test_mixed_width_characters():
    """Test mixing ASCII and wide characters"""
    term = Terminal(80, 24)
    term.process_str("A中B")  # ASCII, wide, ASCII

    col, _row = term.cursor_position()
    assert col == 4  # A(1) + 中(2) + B(1) = 4


def test_wide_character_wrap():
    """Test wide character at line boundary"""
    term = Terminal(10, 5)
    term.process_str("123456789中")  # Wide char at boundary

    col, row = term.cursor_position()
    # Wide character should wrap or handle boundary properly
    assert row >= 1 or col <= 9


def test_wide_character_flags():
    """Test that wide_char and wide_char_spacer flags are set correctly"""
    term = Terminal(80, 24)
    term.process_str("A中B")  # ASCII, wide, ASCII

    # Check first cell (ASCII 'A')
    attrs_a = term.get_attributes(0, 0)
    assert attrs_a is not None
    assert not attrs_a.wide_char
    assert not attrs_a.wide_char_spacer

    # Check second cell (wide char '中')
    attrs_wide = term.get_attributes(1, 0)
    assert attrs_wide is not None
    assert attrs_wide.wide_char
    assert not attrs_wide.wide_char_spacer

    # Check third cell (spacer for '中')
    attrs_spacer = term.get_attributes(2, 0)
    assert attrs_spacer is not None
    assert not attrs_spacer.wide_char
    assert attrs_spacer.wide_char_spacer

    # Check fourth cell (ASCII 'B')
    attrs_b = term.get_attributes(3, 0)
    assert attrs_b is not None
    assert not attrs_b.wide_char
    assert not attrs_b.wide_char_spacer


def test_emoji_flags():
    """Test that emoji are marked with wide_char flags"""
    term = Terminal(80, 24)
    term.process_str("😀")  # Emoji

    # Check first cell (emoji)
    attrs_emoji = term.get_attributes(0, 0)
    assert attrs_emoji is not None
    assert attrs_emoji.wide_char

    # Check second cell (spacer)
    attrs_spacer = term.get_attributes(1, 0)
    assert attrs_spacer is not None
    assert attrs_spacer.wide_char_spacer


def test_snapshot_wide_character_flags():
    """Test that snapshots preserve wide character flags"""
    term = Terminal(80, 24)
    term.process_str("Hello 中文")  # ASCII + wide chars

    snapshot = term.create_snapshot()
    line = snapshot.get_line(0)

    # Check the '中' character at index 6
    char, _fg, _bg, attrs = line[6]
    assert char == "中"
    assert attrs.wide_char
    assert not attrs.wide_char_spacer

    # Check the spacer at index 7
    _char_spacer, _fg_spacer, _bg_spacer, attrs_spacer = line[7]
    assert not attrs_spacer.wide_char
    assert attrs_spacer.wide_char_spacer


# Mouse Tracking Tests
def test_mouse_normal_mode():
    """Test normal mouse tracking mode"""
    term = Terminal(80, 24)
    term.process_str("\x1b[?1000h")  # Enable normal mouse tracking

    # Mode should be enabled (can't directly test mode in Python API)
    # But we can verify it doesn't crash
    assert term.size() == (80, 24)


def test_mouse_button_event_mode():
    """Test button event mouse tracking"""
    term = Terminal(80, 24)
    term.process_str("\x1b[?1002h")  # Enable button event mode

    assert term.size() == (80, 24)


def test_mouse_sgr_encoding():
    """Test SGR mouse encoding"""
    term = Terminal(80, 24)
    term.process_str("\x1b[?1006h")  # Enable SGR encoding

    assert term.size() == (80, 24)


def test_mouse_disable():
    """Test disabling mouse tracking"""
    term = Terminal(80, 24)
    term.process_str("\x1b[?1000h")  # Enable
    term.process_str("\x1b[?1000l")  # Disable

    assert term.size() == (80, 24)


# Edge Cases and Boundary Tests
def test_cursor_beyond_bounds():
    """Test cursor positioning beyond terminal bounds"""
    term = Terminal(80, 24)
    term.process_str("\x1b[999;999H")  # Try to move way out of bounds

    col, row = term.cursor_position()
    assert col <= 79  # Should clamp to max
    assert row <= 23


def test_very_long_line():
    """Test handling very long lines with wrapping"""
    term = Terminal(40, 5)
    long_text = "A" * 100  # More than terminal width
    term.process_str(long_text)

    _col, row = term.cursor_position()
    assert row >= 2  # Should wrap to multiple lines


def test_clear_variants():
    """Test different clear screen variants"""
    term = Terminal(80, 24)
    term.process_str("Test content")

    # Clear from cursor to end
    term.process_str("\x1b[0J")
    content = term.content()

    # Clear from beginning to cursor
    term.process_str("More content")
    term.process_str("\x1b[5;5H")
    term.process_str("\x1b[1J")

    # Clear entire screen
    term.process_str("\x1b[2J")
    content = term.content()
    assert "Test content" not in content


def test_line_erase_variants():
    """Test different erase in line variants"""
    term = Terminal(80, 24)
    term.process_str("ABCDEFGH")

    # Erase from cursor to end of line
    term.process_str("\x1b[1;5H")  # Move to 'E'
    term.process_str("\x1b[0K")
    line = term.get_line(0)
    assert "ABCD" in line

    term.reset()
    term.process_str("ABCDEFGH")

    # Erase from beginning to cursor
    term.process_str("\x1b[1;5H")
    term.process_str("\x1b[1K")

    # Erase entire line
    term.process_str("\x1b[2K")
    line = term.get_line(0)
    assert line.strip() == ""


def test_background_colors():
    """Test background color setting"""
    term = Terminal(80, 24)
    term.process_str("\x1b[42mGreen BG\x1b[0m")  # Green background

    bg_color = term.get_bg_color(0, 0)
    assert bg_color == term.get_ansi_palette()[2]


def test_256_color_foreground():
    """Test 256-color foreground"""
    term = Terminal(80, 24)
    term.process_str("\x1b[38;5;196mRed\x1b[0m")  # 256-color red

    fg_color = term.get_fg_color(0, 0)
    assert fg_color == (255, 0, 0)


def test_256_color_background():
    """Test 256-color background"""
    term = Terminal(80, 24)
    term.process_str("\x1b[48;5;21mBlue BG\x1b[0m")  # 256-color blue background

    bg_color = term.get_bg_color(0, 0)
    assert bg_color == (0, 0, 255)


def test_multiple_attributes():
    """Test combining multiple text attributes"""
    term = Terminal(80, 24)
    term.process_str("\x1b[1;3;4;7mMulti\x1b[0m")  # Bold, italic, underline, reverse

    attrs = term.get_attributes(0, 0)
    assert attrs is not None
    assert attrs.bold is True
    assert attrs.italic is True
    assert attrs.underline is True
    assert attrs.reverse is True


def test_save_restore_cursor_position():
    """Test ANSI save/restore cursor"""
    term = Terminal(80, 24)
    term.process_str("\x1b[10;20H")  # Move cursor
    term.process_str("\x1b[s")  # Save cursor
    term.process_str("\x1b[1;1H")  # Move to origin

    col, row = term.cursor_position()
    assert col == 0 and row == 0

    term.process_str("\x1b[u")  # Restore cursor
    col, row = term.cursor_position()
    assert col == 19 and row == 9  # 0-indexed


def test_dec_save_restore_cursor():
    """Test DEC save/restore cursor (ESC 7/8)"""
    term = Terminal(80, 24)
    term.process_str("\x1b[10;20H")  # Move cursor
    term.process_str("\x1b7")  # Save cursor (DECSC)
    term.process_str("\x1b[1;1H")  # Move to origin
    term.process_str("\x1b8")  # Restore cursor (DECRC)

    col, row = term.cursor_position()
    assert col == 19 and row == 9


def test_alternate_screen_no_scrollback():
    """Test that alternate screen doesn't add to scrollback"""
    term = Terminal(80, 5, scrollback=100)

    # Write on primary screen
    for i in range(10):
        term.process_str(f"Primary {i}\n")

    scrollback_primary = term.scrollback_len()
    assert scrollback_primary > 0

    # Switch to alt screen
    term.process_str("\x1b[?1049h")

    # Write on alt screen
    for i in range(10):
        term.process_str(f"Alt {i}\n")

    # Scrollback should not increase
    scrollback_alt = term.scrollback_len()
    assert scrollback_alt == scrollback_primary


def test_reverse_index():
    """Test reverse index (move up and scroll if needed)"""
    term = Terminal(80, 10)
    term.process_str("Line 0\nLine 1\nLine 2")
    term.process_str("\x1b[1;1H")  # Move to top
    term.process_str("\x1bM")  # Reverse index

    # Should have scrolled down
    line0 = term.get_line(0)
    assert line0.strip() == ""


def test_index_escape():
    """Test index escape sequence (move down and scroll if needed)"""
    term = Terminal(80, 5)
    for i in range(4):
        term.process_str(f"Line {i}\n")

    term.process_str("\x1b[5;1H")  # Move to bottom
    term.process_str("\x1bD")  # Index

    # Should have scrolled up
    assert term.scrollback_len() > 0 or term.cursor_position()[1] == 4


def test_cursor_next_line():
    """Test CNL (Cursor Next Line)"""
    term = Terminal(80, 24)
    term.process_str("\x1b[5;10H")  # Move to row 5, col 10 (0-indexed: row 4, col 9)
    term.process_str("\x1b[2E")  # Move down 2 lines to column 0

    col, row = term.cursor_position()
    assert row == 6  # Row 4 + 2 = row 6 (0-indexed)
    assert col == 0


def test_cursor_previous_line():
    """Test CPL (Cursor Previous Line)"""
    term = Terminal(80, 24)
    term.process_str("\x1b[5;10H")  # Move to row 5, col 10 (0-indexed: row 4, col 9)
    term.process_str("\x1b[2F")  # Move up 2 lines to column 0

    col, row = term.cursor_position()
    assert row == 2  # Row 4 - 2 = row 2 (0-indexed)
    assert col == 0


def test_cursor_horizontal_absolute():
    """Test CHA (Cursor Horizontal Absolute)"""
    term = Terminal(80, 24)
    term.process_str("\x1b[42G")  # Move to column 42

    col, _row = term.cursor_position()
    assert col == 41  # 0-indexed


def test_vertical_position_absolute():
    """Test VPA (Vertical Position Absolute)"""
    term = Terminal(80, 24)
    term.process_str("\x1b[12d")  # Move to row 12

    _col, row = term.cursor_position()
    assert row == 11  # 0-indexed


def test_application_cursor_keys():
    """Test application cursor keys mode"""
    term = Terminal(80, 24)
    term.process_str("\x1b[?1h")  # Enable application cursor

    # Mode should be enabled
    assert term.size() == (80, 24)

    term.process_str("\x1b[?1l")  # Disable
    assert term.size() == (80, 24)


def test_blink_attribute():
    """Test blink attribute"""
    term = Terminal(80, 24)
    term.process_str("\x1b[5mBlink\x1b[0m")

    attrs = term.get_attributes(0, 0)
    assert attrs is not None
    assert attrs.blink is True


def test_dim_attribute():
    """Test dim attribute"""
    term = Terminal(80, 24)
    term.process_str("\x1b[2mDim\x1b[0m")

    attrs = term.get_attributes(0, 0)
    assert attrs is not None
    assert attrs.dim is True


def test_hidden_attribute():
    """Test hidden attribute"""
    term = Terminal(80, 24)
    term.process_str("\x1b[8mHidden\x1b[0m")

    attrs = term.get_attributes(0, 0)
    assert attrs is not None
    assert attrs.hidden is True


def test_strikethrough_attribute():
    """Test strikethrough attribute"""
    term = Terminal(80, 24)
    term.process_str("\x1b[9mStrike\x1b[0m")

    attrs = term.get_attributes(0, 0)
    assert attrs is not None
    assert attrs.strikethrough is True


# Device Query Response Tests
def test_da_primary():
    """Test Primary Device Attributes (DA) query"""
    term = Terminal(80, 24)
    term.process(b'\x1b[62"p')  # Force VT220 for predictable response
    term.process(b"\x1b[c")  # Send Primary DA query

    # Check that we got a response
    assert term.has_pending_responses()

    # Drain and check the response
    response = term.drain_responses()
    assert response == b"\x1b[?62;1;4;6;9;15;22;52c"

    # After draining, no more responses
    assert not term.has_pending_responses()


def test_da_primary_with_param():
    """Test Primary DA with parameter 0"""
    term = Terminal(80, 24)
    term.process(b'\x1b[62"p')
    term.process(b"\x1b[0c")

    response = term.drain_responses()
    assert response == b"\x1b[?62;1;4;6;9;15;22;52c"


def test_da_secondary():
    """Test Secondary Device Attributes (DA) query"""
    term = Terminal(80, 24)
    term.process(b"\x1b[>c")  # Send Secondary DA query

    response = term.drain_responses()
    assert response == b"\x1b[>82;10000;0c"


def test_da_secondary_with_param():
    """Test Secondary DA with parameter 0"""
    term = Terminal(80, 24)
    term.process(b"\x1b[>0c")

    response = term.drain_responses()
    assert response == b"\x1b[>82;10000;0c"


def test_dsr_operating_status():
    """Test Device Status Report (DSR) - Operating Status"""
    term = Terminal(80, 24)
    term.process(b"\x1b[5n")  # Query operating status

    response = term.drain_responses()
    assert response == b"\x1b[0n"  # Terminal ready


def test_dsr_cursor_position():
    """Test Device Status Report (DSR) - Cursor Position"""
    term = Terminal(80, 24)
    term.process_str("\x1b[10;20H")  # Move to row 10, col 20
    term.process(b"\x1b[6n")  # Query cursor position

    response = term.drain_responses()
    assert response == b"\x1b[10;20R"  # 1-indexed position report


def test_dsr_cursor_position_origin():
    """Test DSR cursor position at origin"""
    term = Terminal(80, 24)
    term.process(b"\x1b[6n")  # Query at origin

    response = term.drain_responses()
    assert response == b"\x1b[1;1R"


def test_dsr_cursor_position_various():
    """Test DSR cursor position at various locations"""
    term = Terminal(80, 24)

    # Test at 5, 10
    term.process_str("\x1b[5;10H")
    term.process(b"\x1b[6n")
    assert term.drain_responses() == b"\x1b[5;10R"

    # Test at 1, 1
    term.process_str("\x1b[1;1H")
    term.process(b"\x1b[6n")
    assert term.drain_responses() == b"\x1b[1;1R"

    # Test at 24, 80
    term.process_str("\x1b[24;80H")
    term.process(b"\x1b[6n")
    assert term.drain_responses() == b"\x1b[24;80R"


def test_decreqtparm_solicited():
    """Test Terminal Parameters (DECREQTPARM) - Solicited"""
    term = Terminal(80, 24)
    term.process(b"\x1b[0x")  # Solicited request

    response = term.drain_responses()
    assert response == b"\x1b[2;1;1;120;120;1;0x"


def test_decreqtparm_unsolicited():
    """Test Terminal Parameters (DECREQTPARM) - Unsolicited"""
    term = Terminal(80, 24)
    term.process(b"\x1b[1x")  # Unsolicited request

    response = term.drain_responses()
    assert response == b"\x1b[3;1;1;120;120;1;0x"


def test_decrqm_application_cursor():
    """Test DEC Private Mode Status (DECRQM) - Application Cursor"""
    term = Terminal(80, 24)

    # Query when not set
    term.process(b"\x1b[?1$p")
    assert term.drain_responses() == b"\x1b[?1;2$y"  # Reset state

    # Enable application cursor
    term.process_str("\x1b[?1h")

    # Query when set
    term.process(b"\x1b[?1$p")
    assert term.drain_responses() == b"\x1b[?1;1$y"  # Set state


def test_decrqm_cursor_visibility():
    """Test DECRQM - Cursor Visibility"""
    term = Terminal(80, 24)

    # Cursor visible by default
    term.process(b"\x1b[?25$p")
    assert term.drain_responses() == b"\x1b[?25;1$y"

    # Hide cursor
    term.process_str("\x1b[?25l")
    term.process(b"\x1b[?25$p")
    assert term.drain_responses() == b"\x1b[?25;2$y"


def test_decrqm_mouse_modes():
    """Test DECRQM - Mouse Tracking Modes"""
    term = Terminal(80, 24)

    # Test normal mouse mode
    term.process(b"\x1b[?1000$p")
    assert term.drain_responses() == b"\x1b[?1000;2$y"  # Off

    term.process_str("\x1b[?1000h")  # Enable
    term.process(b"\x1b[?1000$p")
    assert term.drain_responses() == b"\x1b[?1000;1$y"  # On

    # Test button event mode
    term.process_str("\x1b[?1002h")
    term.process(b"\x1b[?1002$p")
    assert term.drain_responses() == b"\x1b[?1002;1$y"

    # Test any event mode
    term.process_str("\x1b[?1003h")
    term.process(b"\x1b[?1003$p")
    assert term.drain_responses() == b"\x1b[?1003;1$y"


def test_decrqm_bracketed_paste():
    """Test DECRQM - Bracketed Paste Mode"""
    term = Terminal(80, 24)

    # Off by default
    term.process(b"\x1b[?2004$p")
    assert term.drain_responses() == b"\x1b[?2004;2$y"

    # Enable
    term.process_str("\x1b[?2004h")
    term.process(b"\x1b[?2004$p")
    assert term.drain_responses() == b"\x1b[?2004;1$y"


def test_decrqm_unrecognized_mode():
    """Test DECRQM - Unrecognized Mode"""
    term = Terminal(80, 24)
    term.process(b"\x1b[?9999$p")  # Query unknown mode

    response = term.drain_responses()
    assert response == b"\x1b[?9999;0$y"  # Not recognized


def test_multiple_queries():
    """Test multiple device queries in sequence"""
    term = Terminal(80, 24)
    term.process(b'\x1b[62"p')

    # Send multiple queries
    term.process(b"\x1b[5n")  # Operating status
    term.process(b"\x1b[6n")  # Cursor position
    term.process(b"\x1b[c")  # Primary DA

    # All responses should be buffered
    assert term.has_pending_responses()

    # Drain all responses
    responses = term.drain_responses()
    expected = b"\x1b[0n\x1b[1;1R\x1b[?62;1;4;6;9;15;22;52c"
    assert responses == expected


def test_responses_dont_affect_display():
    """Test that query responses don't appear in terminal content"""
    term = Terminal(80, 24)
    term.process_str("Hello")
    term.process(b"\x1b[6n")  # Query cursor position

    # Content should still be "Hello", not include the response
    content = term.content()
    assert "Hello" in content
    assert "\x1b" not in content  # No escape sequences in content

    # Response should be buffered separately
    response = term.drain_responses()
    assert b"\x1b" in response


def test_query_after_cursor_movement():
    """Test that queries reflect current terminal state"""
    term = Terminal(80, 24)

    # Move cursor and query
    term.process_str("\x1b[5;10H")
    term.process(b"\x1b[6n")
    assert term.drain_responses() == b"\x1b[5;10R"

    # Move again and query
    term.process_str("\x1b[15;25H")
    term.process(b"\x1b[6n")
    assert term.drain_responses() == b"\x1b[15;25R"


def test_query_with_mode_changes():
    """Test queries reflect mode state changes"""
    term = Terminal(80, 24)

    # Query bracketed paste (initially off)
    term.process(b"\x1b[?2004$p")
    assert term.drain_responses() == b"\x1b[?2004;2$y"

    # Enable bracketed paste
    term.process_str("\x1b[?2004h")
    term.process(b"\x1b[?2004$p")
    assert term.drain_responses() == b"\x1b[?2004;1$y"

    # Disable it
    term.process_str("\x1b[?2004l")
    term.process(b"\x1b[?2004$p")
    assert term.drain_responses() == b"\x1b[?2004;2$y"


def test_enq_answerback_string():
    """ENQ (0x05) returns configured answerback string via response buffer"""

    term = Terminal(80, 24)

    # Default disabled: no response
    term.process(b"\x05")
    assert term.drain_responses() == b""
    assert term.answerback_string() is None

    # Set custom answerback string
    term.set_answerback_string("par-term")
    assert term.answerback_string() == "par-term"

    # ENQ returns configured string
    term.process(b"\x05")
    assert term.drain_responses() == b"par-term"

    # Disable again
    term.set_answerback_string(None)
    term.process(b"\x05")
    assert term.drain_responses() == b""


def test_response_buffer_isolation():
    """Test that response buffers are properly isolated between terminals"""
    term1 = Terminal(80, 24)
    term2 = Terminal(80, 24)

    # Generate responses in term1
    term1.process(b"\x1b[5n")

    # term2 should not have responses
    assert not term2.has_pending_responses()
    assert term1.has_pending_responses()

    # Drain term1
    term1.drain_responses()
    assert not term1.has_pending_responses()


def test_hyperlink_basic():
    """Test basic hyperlink storage and retrieval"""
    term = Terminal(80, 24)

    # Write text with hyperlink
    term.process_str("\x1b]8;;https://example.com\x1b\\test link\x1b]8;;\x1b\\")

    # Check that characters have hyperlink
    url = term.get_hyperlink(0, 0)
    assert url == "https://example.com"

    # Check multiple characters in the link
    for i in range(9):  # "test link" is 9 characters
        url = term.get_hyperlink(i, 0)
        assert url == "https://example.com", (
            f"Character at position {i} should have hyperlink"
        )

    # Check that character after link has no hyperlink
    url = term.get_hyperlink(9, 0)
    assert url is None


def test_hyperlink_deduplication():
    """Test that identical URLs are deduplicated"""
    term = Terminal(80, 24)

    # Write same URL twice
    term.process_str("\x1b]8;;https://example.com\x1b\\link1\x1b]8;;\x1b\\ ")
    term.process_str("\x1b]8;;https://example.com\x1b\\link2\x1b]8;;\x1b\\")

    # Both should have the same hyperlink
    url1 = term.get_hyperlink(0, 0)
    url2 = term.get_hyperlink(6, 0)

    assert url1 == "https://example.com"
    assert url2 == "https://example.com"

    # Check that hyperlink IDs are the same (deduplication)
    attrs1 = term.get_attributes(0, 0)
    attrs2 = term.get_attributes(6, 0)
    assert attrs1 is not None
    assert attrs2 is not None
    assert attrs1.hyperlink_id == attrs2.hyperlink_id


def test_hyperlink_different_urls():
    """Test multiple different hyperlinks"""
    term = Terminal(80, 24)

    # Write different URLs
    term.process_str("\x1b]8;;https://example.com\x1b\\link1\x1b]8;;\x1b\\ ")
    term.process_str("\x1b]8;;https://different.com\x1b\\link2\x1b]8;;\x1b\\")

    url1 = term.get_hyperlink(0, 0)
    url2 = term.get_hyperlink(6, 0)

    assert url1 == "https://example.com"
    assert url2 == "https://different.com"

    # Check that hyperlink IDs are different
    attrs1 = term.get_attributes(0, 0)
    attrs2 = term.get_attributes(6, 0)
    assert attrs1 is not None
    assert attrs2 is not None
    assert attrs1.hyperlink_id != attrs2.hyperlink_id


def test_hyperlink_termination():
    """Test that hyperlinks are properly terminated"""
    term = Terminal(80, 24)

    # Write hyperlink and then terminate it
    term.process_str("\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\text")

    # Characters in link should have URL
    url = term.get_hyperlink(0, 0)
    assert url == "https://example.com"

    # Characters after termination should not have URL
    url = term.get_hyperlink(4, 0)  # "text" starts at position 4
    assert url is None


def test_hyperlink_reset():
    """Test that hyperlinks are cleared on terminal reset"""
    term = Terminal(80, 24)

    # Write hyperlink
    term.process_str("\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\")

    # Verify hyperlink exists
    url = term.get_hyperlink(0, 0)
    assert url == "https://example.com"

    # Reset terminal
    term.reset()

    # Hyperlink should be gone
    url = term.get_hyperlink(0, 0)
    assert url is None


def test_hyperlink_with_attributes():
    """Test hyperlinks combined with text attributes"""
    term = Terminal(80, 24)

    # Write bold, underlined hyperlink
    term.process_str(
        "\x1b[1;4m\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\\x1b[0m"
    )

    # Check hyperlink
    url = term.get_hyperlink(0, 0)
    assert url == "https://example.com"

    # Check attributes
    attrs = term.get_attributes(0, 0)
    assert attrs is not None
    assert attrs.bold is True
    assert attrs.underline is True
    assert attrs.hyperlink_id is not None


def test_hyperlink_multiline():
    """Test hyperlinks across line breaks"""
    term = Terminal(80, 24)

    # Write hyperlink that spans multiple lines
    # Note: \n moves to next line but stays at same column (Unix LF behavior)
    term.process_str("\x1b]8;;https://example.com\x1b\\line1\nline2\x1b]8;;\x1b\\")

    # First line should have hyperlink
    url1 = term.get_hyperlink(0, 0)
    assert url1 == "https://example.com"

    # Second line has text starting at column 5 (where cursor was after "line1")
    # because \n doesn't reset column to 0 (would need \r\n for that)
    url2 = term.get_hyperlink(5, 1)
    assert url2 == "https://example.com"

    # All characters on second line should have the link
    url3 = term.get_hyperlink(9, 1)  # Last char of "line2"
    assert url3 == "https://example.com"


def test_hyperlink_out_of_bounds():
    """Test hyperlink retrieval for out of bounds positions"""
    term = Terminal(80, 24)

    # Write hyperlink
    term.process_str("\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\")

    # Out of bounds should return None
    url = term.get_hyperlink(100, 0)
    assert url is None

    url = term.get_hyperlink(0, 100)
    assert url is None


def test_hyperlink_empty_cells():
    """Test that empty cells have no hyperlink"""
    term = Terminal(80, 24)

    # Don't write anything, just check empty cell
    url = term.get_hyperlink(0, 0)
    assert url is None

    # Check attributes
    attrs = term.get_attributes(0, 0)
    assert attrs is not None
    assert attrs.hyperlink_id is None


def test_synchronized_updates_basic():
    """Test basic synchronized updates mode (DEC 2026)"""
    term = Terminal(80, 24)

    # Initially disabled
    assert not term.synchronized_updates()

    # Enable synchronized updates
    term.process_str("\x1b[?2026h")
    assert term.synchronized_updates()

    # Process some content - it should be buffered
    term.process_str("Buffered")
    content = term.content()
    # Content should be empty because it's buffered
    assert "Buffered" not in content

    # Disable synchronized updates - this should flush the buffer
    term.process_str("\x1b[?2026l")
    assert not term.synchronized_updates()

    # Now content should appear
    content = term.content()
    assert "Buffered" in content


def test_synchronized_updates_multiple():
    """Test synchronized updates with multiple updates"""
    term = Terminal(80, 24)

    # Enable synchronized updates
    term.process_str("\x1b[?2026h")

    # Send multiple updates
    term.process_str("Line1\r\n")
    term.process_str("Line2\r\n")
    term.process_str("Line3")

    # All should be buffered
    content = term.content()
    assert "Line1" not in content
    assert "Line2" not in content
    assert "Line3" not in content

    # Disable and flush
    term.process_str("\x1b[?2026l")

    # All lines should appear
    content = term.content()
    assert "Line1" in content
    assert "Line2" in content
    assert "Line3" in content


def test_synchronized_updates_manual_flush():
    """Test manual flushing of synchronized updates buffer"""
    term = Terminal(80, 24)

    # Enable synchronized updates
    term.process_str("\x1b[?2026h")
    term.process_str("Test")

    # Content buffered
    assert "Test" not in term.content()

    # Manual flush
    term.flush_synchronized_updates()

    # Content should appear, mode still enabled
    assert "Test" in term.content()
    assert term.synchronized_updates()

    # Add more content, should still buffer
    term.process_str(" More")
    assert "More" not in term.content()

    # Disable to flush
    term.process_str("\x1b[?2026l")
    assert "More" in term.content()


def test_synchronized_updates_with_escape_sequences():
    """Test synchronized updates with ANSI escape sequences"""
    term = Terminal(80, 24)

    # Enable synchronized updates
    term.process_str("\x1b[?2026h")

    # Send colored text
    term.process_str("\x1b[31mRed\x1b[0m \x1b[32mGreen\x1b[0m")

    # Should be buffered
    assert "Red" not in term.content()
    assert "Green" not in term.content()

    # Disable and flush
    term.process_str("\x1b[?2026l")

    # Text should appear with colors applied
    content = term.content()
    assert "Red" in content
    assert "Green" in content


def test_paste_with_bracketed_mode():
    """Test paste() method with bracketed paste mode enabled"""
    term = Terminal(80, 24)

    # Enable bracketed paste mode
    term.process_str("\x1b[?2004h")
    assert term.bracketed_paste()

    # Paste content
    term.paste("Hello World")

    # Content should appear
    content = term.content()
    assert "Hello World" in content


def test_paste_without_bracketed_mode():
    """Test paste() method with bracketed paste mode disabled"""
    term = Terminal(80, 24)

    # Bracketed paste disabled by default
    assert not term.bracketed_paste()

    # Paste content
    term.paste("Direct Paste")

    # Content should appear
    content = term.content()
    assert "Direct Paste" in content


def test_paste_multiline():
    """Test paste() with multiline content"""
    term = Terminal(80, 24)

    # Enable bracketed paste
    term.process_str("\x1b[?2004h")

    # Paste multiline content
    term.paste("Line 1\nLine 2\nLine 3")

    # All lines should appear
    content = term.content()
    assert "Line 1" in content
    assert "Line 2" in content
    assert "Line 3" in content


def test_paste_special_characters():
    """Test paste() with special characters"""
    term = Terminal(80, 24)

    # Paste content with special characters
    term.paste("Tab:\tNewline:\nReturn:\r")

    # Content should be processed
    content = term.content()
    assert "Tab:" in content
    assert "Newline:" in content
    assert "Return:" in content


def test_decfra_fill_rectangle():
    """Test DECFRA - Fill Rectangular Area"""
    term = Terminal(80, 24)

    # Fill a 3x3 rectangle with 'X' at position (3,3) to (5,5) (1-indexed)
    # DECFRA: CSI Pc ; Pt ; Pl ; Pb ; Pr $ x
    # Pc = 88 (ASCII 'X'), Pt=3, Pl=3, Pb=5, Pr=5
    term.process(b"\x1b[88;3;3;5;5$x")

    # Get the filled area (convert to 0-indexed)
    # (3,3) to (5,5) in 1-indexed = (2,2) to (4,4) in 0-indexed
    assert term.get_char(2, 2) == "X", "Cell at (2,2) should be 'X'"
    assert term.get_char(3, 3) == "X", "Cell at (3,3) should be 'X'"
    assert term.get_char(4, 4) == "X", "Cell at (4,4) should be 'X'"

    # Check that cells outside the rectangle are not filled
    assert term.get_char(1, 1) != "X", "Cell outside rectangle should not be 'X'"
    assert term.get_char(5, 5) != "X", "Cell outside rectangle should not be 'X'"


def test_deccra_copy_rectangle():
    """Test DECCRA - Copy Rectangular Area"""
    term = Terminal(80, 24)

    # Write text in source area
    term.process_str("\x1b[2;2HABC")  # Write "ABC" at (2,2)

    # Copy 1x3 rectangle from (2,2) to (2,4) to destination (2,10)
    # DECCRA: CSI Pts ; Pls ; Pbs ; Prs ; Pps ; Ptd ; Pld ; Ppd $ v
    # Source: row 2, cols 2-4, page 1
    # Dest: row 2, col 10, page 1
    term.process(b"\x1b[2;2;2;4;1;2;10;1$v")

    # Check that text was copied to destination
    # col 10 in 1-indexed = 9 in 0-indexed
    dest_text = "".join(
        [
            term.get_char(9, 1) or " ",
            term.get_char(10, 1) or " ",
            term.get_char(11, 1) or " ",
        ]
    )
    assert dest_text == "ABC", "Text should be copied to destination"

    # Source should still have the text
    # col 2 in 1-indexed = 1 in 0-indexed
    src_text = "".join(
        [
            term.get_char(1, 1) or " ",
            term.get_char(2, 1) or " ",
            term.get_char(3, 1) or " ",
        ]
    )
    assert src_text == "ABC", "Source text should remain"


def test_decsera_erase_rectangle():
    """Test DECSERA - Selective Erase Rectangular Area"""
    term = Terminal(80, 24)

    # Fill area with 'X' characters
    for row in range(5):
        for col in range(6):
            term.process_str(f"\x1b[{row + 1};{col + 1}HX")

    # Erase a 2x2 rectangle at (2,2) to (3,3) in 1-indexed coords
    # DECSERA: CSI Pt ; Pl ; Pb ; Pr $ {
    term.process(b"\x1b[2;2;3;3${")

    # Check that the rectangle is erased (should be spaces or null char)
    # (2,2) to (3,3) in 1-indexed = (1,1) to (2,2) in 0-indexed
    erased_char = term.get_char(1, 1)
    assert erased_char in (" ", "\0", None), "Cell at (1,1) should be erased"
    erased_char = term.get_char(2, 1)
    assert erased_char in (" ", "\0", None), "Cell at (2,1) should be erased"
    erased_char = term.get_char(1, 2)
    assert erased_char in (" ", "\0", None), "Cell at (1,2) should be erased"
    erased_char = term.get_char(2, 2)
    assert erased_char in (" ", "\0", None), "Cell at (2,2) should be erased"

    # Check that cells outside the rectangle are not erased
    assert term.get_char(0, 0) == "X", "Cell outside rectangle should remain 'X'"
    assert term.get_char(3, 3) == "X", "Cell outside rectangle should remain 'X'"


def test_rectangle_operations_boundary():
    """Test rectangle operations with boundary conditions"""
    term = Terminal(80, 24)

    # Test filling near the edge
    # Fill rectangle from (1,1) to (3,3)
    term.process(b"\x1b[42;1;1;3;3$x")  # Fill with '*' (ASCII 42)

    # Check corners (1,1) to (3,3) in 1-indexed = (0,0) to (2,2) in 0-indexed
    assert term.get_char(0, 0) == "*", "Top-left corner should be filled"
    assert term.get_char(2, 0) == "*", "Top-right should be filled"
    assert term.get_char(0, 2) == "*", "Bottom-left should be filled"
    assert term.get_char(2, 2) == "*", "Bottom-right should be filled"

    # Test with out-of-bounds coordinates (should be clamped)
    term2 = Terminal(10, 10)
    # Try to fill beyond screen bounds
    term2.process(b"\x1b[35;5;5;100;100$x")  # Fill with '#' (ASCII 35)

    # Should fill from (5,5) to (10,10) in 1-indexed = (4,4) to (9,9) in 0-indexed
    assert term2.get_char(4, 4) == "#", "Should fill at (4,4)"
    assert term2.get_char(9, 9) == "#", "Should fill to screen edge"


def test_decfra_with_attributes():
    """Test DECFRA preserves current text attributes"""
    term = Terminal(80, 24)

    # Set red foreground color
    term.process(b"\x1b[31m")

    # Fill rectangle with '*'
    term.process(b"\x1b[42;2;2;4;4$x")  # ASCII 42 = '*'

    # Get a cell from the filled area and check character
    # (2,2) in 1-indexed = (1,1) in 0-indexed
    char = term.get_char(1, 1)
    assert char == "*", "Character should be '*'"
    # Note: We can't easily test color in this test without more complex assertions
    # The important thing is that the Rust tests cover this


def test_decera_erase_rectangle():
    """Test DECERA - Erase Rectangular Area (VT420)"""
    term = Terminal(80, 24)

    # Fill screen with 'X'
    for row in range(5):
        for col in range(5):
            term.process(f"\x1b[{row + 1};{col + 1}H".encode())
            term.process(b"X")

    # Erase a 2x2 rectangle at (2,2) to (3,3) in 1-indexed coords
    # DECERA: CSI Pt ; Pl ; Pb ; Pr $ z
    term.process(b"\x1b[2;2;3;3$z")

    # Check that the rectangle is erased
    assert term.get_char(1, 1) == " ", "Cell (1,1) should be erased"
    assert term.get_char(2, 1) == " ", "Cell (2,1) should be erased"
    assert term.get_char(1, 2) == " ", "Cell (1,2) should be erased"
    assert term.get_char(2, 2) == " ", "Cell (2,2) should be erased"

    # Check that cells outside the rectangle are not erased
    assert term.get_char(0, 0) == "X", "Cell outside rectangle should remain 'X'"
    assert term.get_char(3, 3) == "X", "Cell outside rectangle should remain 'X'"


def test_deccara_change_attributes():
    """Test DECCARA - Change Attributes in Rectangular Area (VT420)"""
    term = Terminal(80, 24)

    # Fill a rectangle with normal text
    for row in range(5):
        for col in range(5):
            term.process(f"\x1b[{row + 1};{col + 1}H".encode())
            term.process(b"A")

    # Make a 3x3 rectangle bold (attribute 1)
    # DECCARA: CSI Pt ; Pl ; Pb ; Pr ; Ps $ r
    term.process(b"\x1b[2;2;4;4;1$r")

    # We can't easily test the bold attribute from Python,
    # but we can verify the sequence doesn't crash
    # The Rust tests should verify the actual attribute changes
    assert term.get_char(2, 2) == "A", "Character should remain 'A'"


def test_decrara_reverse_attributes():
    """Test DECRARA - Reverse Attributes in Rectangular Area (VT420)"""
    term = Terminal(80, 24)

    # Fill a rectangle with text
    for row in range(5):
        for col in range(5):
            term.process(f"\x1b[{row + 1};{col + 1}H".encode())
            term.process(b"B")

    # Reverse attributes in a 2x2 rectangle
    # DECRARA: CSI Pt ; Pl ; Pb ; Pr ; Ps $ t
    term.process(b"\x1b[2;2;3;3;1$t")  # Reverse bold attribute

    # We can't easily test attribute reversal from Python,
    # but we can verify the sequence doesn't crash
    assert term.get_char(1, 1) == "B", "Character should remain 'B'"


def _reverse_at(term: Terminal, col: int, row: int) -> bool:
    attrs = term.get_attributes(col, row)
    assert attrs is not None
    return attrs.reverse


def test_decsace_attribute_change_extent():
    """DECSACE switches DECCARA between rectangle and stream extent (VT420)"""

    # DECCARA on rows 1-2, cols 3-5 with attribute 7 (reverse); the extent
    # decides which cells around that area are covered.
    def prepare(mode: bytes) -> Terminal:
        term = Terminal(80, 24)
        term.process(b"\x1b[1;1HABCDEFGH\r\nIJKLMNOP")
        term.process(mode)
        term.process(b"\x1b[1;3;2;5;7$r")
        return term

    rectangle = prepare(b"\x1b[2*x")
    # Only cols 3-5 (0-indexed 2-4) on rows 1-2 are reversed
    assert _reverse_at(rectangle, 2, 0) and _reverse_at(rectangle, 4, 1)
    assert not _reverse_at(rectangle, 7, 0), "row 1 past the rectangle"
    assert not _reverse_at(rectangle, 1, 1), "row 2 before the rectangle"

    stream = prepare(b"\x1b[1*x")
    # Reading order from (1,3) to (2,5): all of row 1 after col 3, and
    # row 2 up to col 5
    assert _reverse_at(stream, 7, 0), "row 1 extends to the line end"
    assert _reverse_at(stream, 1, 1) and _reverse_at(stream, 4, 1)
    assert not _reverse_at(stream, 7, 1), "row 2 stops at col 5"
    assert not _reverse_at(stream, 1, 0), "row 1 starts at col 3"


def test_decrqcra_request_checksum():
    """Test DECRQCRA - Request Checksum of Rectangular Area (VT420)"""
    term = Terminal(80, 24)

    # Fill a small area with known text
    term.process(b"\x1b[1;1HABC")
    term.process(b"\x1b[2;1HDEF")

    # Request checksum of rectangle (1,1) to (2,3)
    # DECRQCRA: CSI Pi ; Pg ; Pt ; Pl ; Pb ; Pr * y
    # Pi=1 (request ID), Pg=1 (page), then rectangle coords
    term.process(b"\x1b[1;1;1;1;2;3*y")

    # Get the response
    response = term.drain_responses()

    # Response should be: DCS 1 ! ~ xxxx ST
    # Format: \x1bP1!~<checksum>\x1b\\
    assert response.startswith(b"\x1bP1!~"), "Response should start with DCS 1 ! ~"
    assert response.endswith(b"\x1b\\"), "Response should end with ST"
    # Checksum is 4 hex digits
    checksum_part = response[5:-2]  # Extract checksum part
    assert len(checksum_part) == 4, "Checksum should be 4 characters"


def test_decsca_character_protection():
    """Test DECSCA - Select Character Protection Attribute"""
    term = Terminal(80, 24)

    # Fill a 5x5 area with normal characters
    for row in range(5):
        for col in range(5):
            term.process(f"\x1b[{row + 1};{col + 1}H".encode())
            term.process(b"N")  # Normal character

    # Enable character protection (DECSCA with Ps=1)
    # CSI ? 1 " q
    term.process(b'\x1b[?1"q')

    # Fill a 3x3 area in the center with protected characters
    for row in range(1, 4):
        for col in range(1, 4):
            term.process(f"\x1b[{row + 1};{col + 1}H".encode())
            term.process(b"P")  # Protected character

    # Disable character protection (DECSCA with Ps=0 or 2)
    # CSI ? 0 " q
    term.process(b'\x1b[?0"q')

    # Verify characters are present
    assert term.get_char(0, 0) == "N", "Corner should have normal char"
    assert term.get_char(2, 2) == "P", "Center should have protected char"

    # Now test selective erase (DECSERA) - should preserve protected chars
    # DECSERA: CSI Pt ; Pl ; Pb ; Pr $ {
    # Erase the entire 5x5 area
    term.process(b"\x1b[1;1;5;5${")

    # Check that normal characters were erased
    assert term.get_char(0, 0) == " ", "Normal char at corner should be erased"
    assert term.get_char(4, 4) == " ", "Normal char at bottom-right should be erased"

    # Check that protected characters were NOT erased
    assert term.get_char(1, 1) == "P", "Protected char should remain"
    assert term.get_char(2, 2) == "P", "Protected char should remain"
    assert term.get_char(3, 3) == "P", "Protected char should remain"


def test_decera_ignores_protection():
    """Test DECERA ignores character protection (unlike DECSERA)"""
    term = Terminal(80, 24)

    # Enable character protection
    term.process(b'\x1b[?1"q')

    # Fill a 5x5 area with protected characters
    for row in range(5):
        for col in range(5):
            term.process(f"\x1b[{row + 1};{col + 1}H".encode())
            term.process(b"X")

    # Verify characters are present
    assert term.get_char(2, 2) == "X", "Should have protected char"

    # Use DECERA (unconditional erase) - should erase even protected chars
    # DECERA: CSI Pt ; Pl ; Pb ; Pr $ z
    term.process(b"\x1b[1;1;5;5$z")

    # Check that ALL characters were erased (including protected ones)
    assert term.get_char(0, 0) == " ", "Protected char should be erased by DECERA"
    assert term.get_char(2, 2) == " ", "Protected char should be erased by DECERA"
    assert term.get_char(4, 4) == " ", "Protected char should be erased by DECERA"


def test_decsca_modes():
    """Test different DECSCA modes (0, 1, 2)"""
    term = Terminal(80, 24)

    # Mode 1: Enable protection
    term.process(b'\x1b[?1"q')
    term.process(b"\x1b[1;1HA")

    # Mode 0: Disable protection
    term.process(b'\x1b[?0"q')
    term.process(b"\x1b[1;2HB")

    # Mode 2: Also disables protection (same as 0)
    term.process(b'\x1b[?2"q')
    term.process(b"\x1b[1;3HC")

    # Erase with DECSERA
    term.process(b"\x1b[1;1;1;3${")

    # A should remain (was protected), B and C should be erased
    assert term.get_char(0, 0) == "A", "Protected char should remain"
    assert term.get_char(1, 0) == " ", "Unprotected char should be erased"
    assert term.get_char(2, 0) == " ", "Unprotected char should be erased"


def test_notification_osc9():
    """Test OSC 9 notification support"""
    term = Terminal(80, 24)

    # No notifications initially
    assert not term.has_notifications()
    assert term.drain_notifications() == []

    # Send OSC 9 notification
    term.process(b"\x1b]9;This is a simple notification\x1b\\")

    # Check notification was received
    assert term.has_notifications()
    notifs = term.drain_notifications()
    assert len(notifs) == 1
    title, message = notifs[0]
    assert title == ""  # OSC 9 has no title
    assert message == "This is a simple notification"

    # After draining, should have no more notifications
    assert not term.has_notifications()


def test_notification_osc777():
    """Test OSC 777 notification support"""
    term = Terminal(80, 24)

    # Send OSC 777 notification with title and message
    term.process(b"\x1b]777;notify;Alert Title;Alert Message\x1b\\")

    # Check notification was received
    assert term.has_notifications()
    notifs = term.take_notifications()
    assert len(notifs) == 1
    title, message = notifs[0]
    assert title == "Alert Title"
    assert message == "Alert Message"


def test_notification_osc99_simple():
    """OSC 99 with no metadata behaves like OSC 9 (body-only)."""
    term = Terminal(80, 24)

    term.process(b"\x1b]99;;Hello\x1b\\")

    # Plain tuple API still works and stays backward compatible
    notifs = term.take_notifications()
    assert notifs == [("", "Hello")]


def test_notification_osc99_metadata():
    """OSC 99 metadata (id, urgency, actions) is exposed via the detailed API."""
    term = Terminal(80, 24)

    # Multi-chunk: title chunk (d=0) then body chunk (d=1) assemble into one
    term.process(b"\x1b]99;i=deploy:d=0:p=title:u=2:a=focus,report;Deploy\x1b\\")
    # Not complete yet
    assert not term.has_notifications()
    term.process(b"\x1b]99;i=deploy:d=1:p=body;Finished\x1b\\")

    detailed = term.take_notifications_detailed()
    assert len(detailed) == 1
    n = detailed[0]
    assert n.title == "Deploy"
    assert n.message == "Finished"
    assert n.id == "deploy"
    assert n.urgency == "critical"
    assert n.actions == ["focus", "report"]


def test_notification_osc99_base64():
    """OSC 99 base64-encoded payload (e=1) is decoded."""
    term = Terminal(80, 24)

    # base64("Hi") == "SGk="
    term.process(b"\x1b]99;e=1;SGk=\x1b\\")

    detailed = term.take_notifications_detailed()
    assert len(detailed) == 1
    assert detailed[0].message == "Hi"
    assert detailed[0].urgency == "normal"  # default when u= not given


def test_notification_multiple():
    """Test multiple notifications"""
    term = Terminal(80, 24)

    # Send multiple notifications
    term.process(b"\x1b]9;Notification 1\x1b\\")
    term.process(b"\x1b]777;notify;Title 2;Message 2\x1b\\")
    term.process(b"\x1b]9;Notification 3\x1b\\")

    # Check all were received
    assert term.has_notifications()
    notifs = term.drain_notifications()
    assert len(notifs) == 3

    # Verify contents
    assert notifs[0] == ("", "Notification 1")
    assert notifs[1] == ("Title 2", "Message 2")
    assert notifs[2] == ("", "Notification 3")


def test_notification_special_characters():
    """Test notifications with special characters"""
    term = Terminal(80, 24)

    # Test with newlines, unicode, etc.
    term.process(
        b"\x1b]777;notify;Unicode \xf0\x9f\x8e\x89;Message with emoji \xf0\x9f\x92\xbb\x1b\\"
    )

    notifs = term.drain_notifications()
    assert len(notifs) == 1
    title, message = notifs[0]
    assert "🎉" in title
    assert "💻" in message


def test_notification_empty_message():
    """Test notification with empty message"""
    term = Terminal(80, 24)

    # OSC 9 with empty message (edge case)
    term.process(b"\x1b]9;\x1b\\")

    notifs = term.drain_notifications()
    assert len(notifs) == 1
    assert notifs[0] == ("", "")


def test_insert_mode():
    """Test IRM (Insert/Replace Mode) - Mode 4"""
    term = Terminal(80, 24)

    # Write initial text
    term.process(b"Hello")
    assert term.content().strip() == "Hello"

    # Move cursor to column 2 (CSI 1;2H)
    term.process(b"\x1b[1;2H")

    # Enable insert mode (CSI 4 h)
    term.process(b"\x1b[4h")
    assert term.insert_mode() is True

    # Write "XX" - should insert, not replace
    term.process(b"XX")
    assert "HXXello" in term.content()

    # Disable insert mode (CSI 4 l)
    term.process(b"\x1b[4l")
    assert term.insert_mode() is False

    # Move to column 4
    term.process(b"\x1b[1;4H")

    # Write "YY" - should replace, not insert
    term.process(b"YY")
    assert "HXXYYlo" in term.content()


def test_line_feed_new_line_mode():
    """Test LNM (Line Feed/New Line Mode) - Mode 20"""
    term = Terminal(80, 24)

    # Write text
    term.process(b"Hello")
    col, row = term.cursor_position()
    assert col == 5
    assert row == 0

    # LF without LNM - should move down but stay in same column
    term.process(b"\n")
    col, row = term.cursor_position()
    assert col == 5  # Same column
    assert row == 1  # Next row

    # Reset and test with LNM enabled
    term.reset()
    term.process(b"Hello")

    # Enable LNM (CSI 20 h)
    term.process(b"\x1b[20h")
    assert term.line_feed_new_line_mode() is True

    # LF with LNM - should move down AND to column 0 (CR+LF)
    term.process(b"\n")
    col, row = term.cursor_position()
    assert col == 0  # Column 0 (CR happened)
    assert row == 1  # Next row (LF happened)

    # Disable LNM (CSI 20 l)
    term.process(b"\x1b[20l")
    assert term.line_feed_new_line_mode() is False


def test_xtwinops_title_stack():
    """Test XTWINOPS window title stack (operations 22 and 23)"""
    term = Terminal(80, 24)

    # Set initial title
    term.process(b"\x1b]0;Title1\x07")
    assert term.title() == "Title1"

    # Push title to stack (CSI 22 t)
    term.process(b"\x1b[22t")

    # Change title
    term.process(b"\x1b]0;Title2\x07")
    assert term.title() == "Title2"

    # Push again
    term.process(b"\x1b[22t")

    # Change title again
    term.process(b"\x1b]0;Title3\x07")
    assert term.title() == "Title3"

    # Pop title (CSI 23 t) - should restore Title2
    term.process(b"\x1b[23t")
    assert term.title() == "Title2"

    # Pop again - should restore Title1
    term.process(b"\x1b[23t")
    assert term.title() == "Title1"

    # Pop from empty stack - title should remain Title1
    term.process(b"\x1b[23t")
    assert term.title() == "Title1"


def test_xtwinops_host_supplied_window_state():
    """Test host-supplied window position/iconified state for XTWINOPS 11/13"""
    term = Terminal(80, 24)

    # Defaults: non-iconified, origin position
    assert term.window_iconified() is False
    assert term.window_position() == (0, 0)

    term.process(b"\x1b[11t")
    assert term.drain_responses() == b"\x1b[1t"

    term.process(b"\x1b[13t")
    assert term.drain_responses() == b"\x1b[3;0;0t"

    # Host supplies real window state
    term.set_window_iconified(True)
    term.set_window_position(100, 50)
    assert term.window_iconified() is True
    assert term.window_position() == (100, 50)

    term.process(b"\x1b[11t")
    assert term.drain_responses() == b"\x1b[2t"

    term.process(b"\x1b[13t")
    assert term.drain_responses() == b"\x1b[3;100;50t"

    # Text-area-position sub-form reports the same host-supplied position
    term.process(b"\x1b[13;2t")
    assert term.drain_responses() == b"\x1b[3;100;50t"

    # Toggling back to non-iconified is reflected immediately
    term.set_window_iconified(False)
    term.process(b"\x1b[11t")
    assert term.drain_responses() == b"\x1b[1t"

    # Negative coordinates are clamped to 0 in the reply (CSI params are unsigned)
    term.set_window_position(-10, -20)
    term.process(b"\x1b[13t")
    assert term.drain_responses() == b"\x1b[3;0;0t"


def test_insert_mode_with_wide_chars():
    """Test insert mode with wide characters (emoji)"""
    term = Terminal(80, 24)

    # Write text
    term.process(b"Hello")

    # Move to column 2
    term.process(b"\x1b[1;2H")

    # Enable insert mode
    term.process(b"\x1b[4h")

    # Insert a wide character (emoji)
    term.process("🦀".encode())

    # Should insert the wide char, shifting "ello" to the right by 2 columns
    # (wide chars take 2 cells). content() skips the spacer cell, so the
    # captured text carries no padding space after the wide character.
    content = term.content()
    assert "H🦀ello" in content


# ===== Scrollback Reflow Tests =====


def test_scrollback_reflow_width_increase_unwraps():
    """Test that increasing terminal width unwraps previously wrapped lines"""
    term = Terminal(10, 5, scrollback=100)

    # Write a long line that will wrap at 10 cols
    term.process_str("ABCDEFGHIJKLMNO")  # 15 chars wraps to 2 lines

    # Scroll lines into scrollback
    for _ in range(5):
        term.process_str("\n")

    scrollback_before = term.scrollback_len()
    assert scrollback_before >= 1

    # Resize to wider - should unwrap
    term.resize(20, 5)

    # Content should be preserved - either in scrollback or pulled back to visible area
    # When terminal widens, content may be pulled from scrollback into visible area
    scrollback = term.scrollback()
    visible = term.content()
    all_text = "".join(scrollback) + visible
    assert "ABCDEFGHIJKLMNO" in all_text.replace(" ", "").replace("\n", "")


def test_scrollback_reflow_width_decrease_rewraps():
    """Test that decreasing terminal width re-wraps lines"""
    term = Terminal(20, 5, scrollback=100)

    # Write a 15 character line
    term.process_str("ABCDEFGHIJKLMNO\n")

    # Scroll into scrollback
    for _ in range(6):
        term.process_str("\n")

    scrollback_before = term.scrollback_len()
    assert scrollback_before >= 1

    # Resize to narrower (10 cols) - should re-wrap
    term.resize(10, 5)

    # Scrollback should still exist (content preserved)
    scrollback_after = term.scrollback_len()
    assert scrollback_after >= 1

    # Content should be preserved - get scrollback and verify
    scrollback = term.scrollback()
    all_text = "".join(scrollback).replace(" ", "")
    assert "ABCDEFGHIJ" in all_text  # First part
    assert "KLMNO" in all_text  # Second part


def test_scrollback_reflow_preserves_content():
    """Test that scrollback content is preserved after reflow"""
    term = Terminal(20, 3, scrollback=100)

    # Write a single line, scroll it into scrollback
    term.process_str("TESTCONTENT\n")
    for _ in range(3):
        term.process_str("\n")

    initial_scrollback = term.scrollback_len()
    assert initial_scrollback >= 1

    # Resize width (wider)
    term.resize(40, 3)

    # Scrollback should still have content after resize
    assert term.scrollback_len() >= 1

    # Content should be preserved - get first scrollback line
    scrollback = term.scrollback()
    assert len(scrollback) >= 1
    assert "TESTCONTENT" in scrollback[0]


def test_scrollback_reflow_height_only():
    """Test that changing only height doesn't affect scrollback content"""
    term = Terminal(10, 3, scrollback=100)

    term.process_str("HELLO\n")
    for _ in range(4):
        term.process_str("\n")

    scrollback_before = term.scrollback_len()

    # Resize height only
    term.resize(10, 5)

    # Scrollback count should be unchanged (no reflow needed)
    assert term.scrollback_len() == scrollback_before


def test_scrollback_reflow_multiple_lines():
    """Test reflow with multiple separate lines"""
    term = Terminal(20, 5, scrollback=100)

    # Write 3 short lines
    term.process_str("AAA\n")
    term.process_str("BBB\n")
    term.process_str("CCC\n")

    # Scroll all into scrollback
    for _ in range(5):
        term.process_str("\n")

    scrollback_before = term.scrollback_len()
    assert scrollback_before >= 3

    # Resize wider
    term.resize(40, 5)

    # Scrollback should still exist
    scrollback_after = term.scrollback_len()
    assert scrollback_after >= 3

    # All lines should be preserved
    scrollback = term.scrollback()
    all_text = "".join(scrollback)
    assert "AAA" in all_text
    assert "BBB" in all_text
    assert "CCC" in all_text


def test_scrollback_reflow_empty():
    """Test that reflow handles empty scrollback gracefully"""
    term = Terminal(10, 3, scrollback=100)

    assert term.scrollback_len() == 0

    # Resize - should not panic
    term.resize(20, 3)

    assert term.scrollback_len() == 0


def test_scrollback_reflow_circular_buffer():
    """Test reflow when scrollback is using circular buffer"""
    term = Terminal(20, 2, scrollback=3)  # Small max for circular

    # Fill scrollback past capacity
    # With 2-row terminal: each line after the 2nd causes a scroll
    # WXYZ: W->screen, X->screen (W scrolls off), Y->screen (X scrolls off), Z->screen (Y scrolls off)
    # So scrollback gets: W, X, Y (3 lines, Z is still on screen)
    for ch in "WXYZ":
        term.process_str(f"{ch}\n")

    # Should have 3 lines in scrollback
    assert term.scrollback_len() == 3

    # Resize wider - reflow should handle circular buffer
    term.resize(40, 2)

    # Scrollback should still have 3 lines after resize
    assert term.scrollback_len() == 3

    # Content W, X, Y should be preserved (Z is on screen, not scrollback)
    scrollback = term.scrollback()
    all_text = "".join(scrollback)
    assert "W" in all_text
    assert "X" in all_text
    assert "Y" in all_text


# === OSC 9;4 Progress Bar Tests ===


def test_progress_bar_normal():
    """Test setting normal progress bar via OSC 9;4;1"""
    from par_term_emu_core_rust import ProgressState

    term = Terminal(80, 24)

    # OSC 9;4;1;50 - Set normal progress to 50%
    term.process(b"\x1b]9;4;1;50\x1b\\")

    assert term.has_progress()
    assert term.progress_state() == ProgressState.Normal
    assert term.progress_value() == 50


def test_progress_bar_hidden():
    """Test hiding progress bar via OSC 9;4;0"""
    from par_term_emu_core_rust import ProgressState

    term = Terminal(80, 24)

    # First set a progress
    term.process(b"\x1b]9;4;1;75\x1b\\")
    assert term.has_progress()

    # Then hide it with OSC 9;4;0
    term.process(b"\x1b]9;4;0\x1b\\")

    assert not term.has_progress()
    assert term.progress_state() == ProgressState.Hidden


def test_progress_bar_error():
    """Test error progress bar via OSC 9;4;2"""
    from par_term_emu_core_rust import ProgressState

    term = Terminal(80, 24)

    # OSC 9;4;2;100 - Error progress at 100%
    term.process(b"\x1b]9;4;2;100\x1b\\")

    assert term.has_progress()
    assert term.progress_state() == ProgressState.Error
    assert term.progress_value() == 100


def test_progress_bar_indeterminate():
    """Test indeterminate progress bar via OSC 9;4;3"""
    from par_term_emu_core_rust import ProgressState

    term = Terminal(80, 24)

    # OSC 9;4;3 - Indeterminate progress
    term.process(b"\x1b]9;4;3\x1b\\")

    assert term.has_progress()
    assert term.progress_state() == ProgressState.Indeterminate


def test_progress_bar_warning():
    """Test warning/paused progress bar via OSC 9;4;4"""
    from par_term_emu_core_rust import ProgressState

    term = Terminal(80, 24)

    # OSC 9;4;4;80 - Warning/paused progress at 80%
    term.process(b"\x1b]9;4;4;80\x1b\\")

    assert term.has_progress()
    assert term.progress_state() == ProgressState.Warning
    assert term.progress_value() == 80


def test_progress_bar_manual_set():
    """Test programmatic progress bar control"""
    from par_term_emu_core_rust import ProgressState

    term = Terminal(80, 24)

    # Set progress via API
    term.set_progress(ProgressState.Warning, 65)

    assert term.has_progress()
    assert term.progress_state() == ProgressState.Warning
    assert term.progress_value() == 65

    # Clear it
    term.clear_progress()

    assert not term.has_progress()
    assert term.progress_state() == ProgressState.Hidden


def test_progress_bar_object():
    """Test ProgressBar object returned by progress_bar()"""
    from par_term_emu_core_rust import ProgressState

    term = Terminal(80, 24)

    # OSC 9;4;1;50 - Set normal progress to 50%
    term.process(b"\x1b]9;4;1;50\x1b\\")

    pb = term.progress_bar()
    assert pb.state == ProgressState.Normal
    assert pb.progress == 50
    assert pb.is_active()

    # Test escape sequence generation
    expected_seq = "\x1b]9;4;1;50\x1b\\"
    assert pb.to_escape_sequence() == expected_seq


def test_progress_bar_clamps_value():
    """Test that progress values are clamped to 100"""
    term = Terminal(80, 24)

    # OSC 9;4;1;150 - Progress value above 100 should clamp
    term.process(b"\x1b]9;4;1;150\x1b\\")

    assert term.progress_value() == 100


def test_progress_bar_does_not_affect_notifications():
    """Test that progress bar sequences don't create notifications"""
    term = Terminal(80, 24)

    # OSC 9 with message (notification)
    term.process(b"\x1b]9;Test notification\x1b\\")
    notifs = term.take_notifications()
    assert len(notifs) == 1
    assert notifs[0][1] == "Test notification"

    # Progress bar should not be set from that
    assert not term.has_progress()

    # Progress bar sequence
    term.process(b"\x1b]9;4;1;50\x1b\\")

    # Should have progress now
    assert term.has_progress()
    # But no new notifications
    assert len(term.take_notifications()) == 0


# ===== BCE (Background Color Erase) Tests =====


def test_bce_el0_clear_to_end_of_line():
    """EL 0 (\\x1b[K) should fill erased cells with current SGR background"""
    term = Terminal(40, 2)
    # Set green background, write text, then erase to end of line
    term.process_str("\x1b[42mGREEN+EL\x1b[K")

    # Text cells should have green bg
    green = term.get_ansi_palette()[2]
    bg_text = term.get_bg_color(0, 0)
    assert bg_text == green, f"Text cell bg should be green, got {bg_text}"

    # Erased cells (beyond text) should also have green bg (BCE)
    bg_erased = term.get_bg_color(20, 0)
    assert bg_erased == green, f"Erased cell bg should be green, got {bg_erased}"


def test_bce_el1_clear_to_start_of_line():
    """EL 1 (\\x1b[1K) should fill erased cells with current SGR background"""
    term = Terminal(40, 2)
    # Write text, move to col 9, set red bg, erase to start
    term.process_str("ABCDEFGHIJ\x1b[41m\x1b[9G\x1b[1K")

    # Erased cells (0-8) should have red bg
    bg_erased = term.get_bg_color(0, 0)
    red = term.get_ansi_palette()[1]
    assert bg_erased == red, f"Erased cell bg should be red, got {bg_erased}"


def test_bce_el2_clear_entire_line():
    """EL 2 (\\x1b[2K) should fill entire line with current SGR background"""
    term = Terminal(40, 2)
    term.process_str("\x1b[44mBLUE\x1b[2K")

    # All cells on the line should have blue bg
    blue = term.get_ansi_palette()[4]
    bg = term.get_bg_color(0, 0)
    assert bg == blue, f"Line start bg should be blue, got {bg}"
    bg_end = term.get_bg_color(39, 0)
    assert bg_end == blue, f"Line end bg should be blue, got {bg_end}"


def test_bce_ed0_clear_to_end_of_screen():
    """ED 0 (\\x1b[J) should fill erased cells with current SGR background"""
    term = Terminal(20, 5)
    term.process_str("\x1b[45m\x1b[H\x1b[J")

    # All cells should have magenta bg
    magenta = term.get_ansi_palette()[5]
    bg = term.get_bg_color(0, 0)
    assert bg == magenta, f"Cell (0,0) bg should be magenta, got {bg}"
    bg_last = term.get_bg_color(19, 4)
    assert bg_last == magenta, f"Last cell bg should be magenta, got {bg_last}"


def test_bce_ed2_clear_entire_screen():
    """ED 2 (\\x1b[2J) should fill entire screen with current SGR background"""
    term = Terminal(20, 5)
    term.process_str("SOME TEXT")
    term.process_str("\x1b[46m\x1b[2J")

    # All cells should be cleared with cyan bg
    cyan = term.get_ansi_palette()[6]
    bg = term.get_bg_color(0, 0)
    assert bg == cyan, f"Cell (0,0) bg should be cyan, got {bg}"
    bg_last = term.get_bg_color(19, 4)
    assert bg_last == cyan, f"Last cell bg should be cyan, got {bg_last}"


def test_bce_ech_erase_characters():
    """ECH (\\x1b[X) should fill erased cells with current SGR background"""
    term = Terminal(40, 2)
    term.process_str("AAAAAAAAAAAAAAAA")
    term.process_str("\x1b[42m\x1b[1;1H\x1b[5X")

    # First 5 cells erased with green bg
    bg = term.get_bg_color(0, 0)
    green = term.get_ansi_palette()[2]
    assert bg == green, f"Erased cell bg should be green, got {bg}"


def test_bce_default_bg_is_black():
    """Without SGR bg set, erase should use the default (OSC 11) bg"""
    term = Terminal(40, 2)
    term.process_str("Hello\x1b[K")

    bg_erased = term.get_bg_color(10, 0)
    assert bg_erased == term.default_bg(), f"Default bg expected, got {bg_erased}"


def test_kitty_placement_advances_cursor():
    """A default Kitty a=p placement moves the cursor to the first line below
    the image (Kitty TGP cursor movement), spanning the placement's rows"""
    term = Terminal(40, 10)
    # 1x5 RGB image spans 3 rows under the default (1x2) cell dimensions
    # (15 bytes -> 20 base64 chars)
    term.process_str("\x1b_Ga=t,f=24,i=5,s=1,v=5;" + "A" * 20 + "\x1b\\")
    assert term.cursor_position() == (0, 0), "transmit alone must not move the cursor"
    term.process_str("\x1b_Ga=p,i=5\x1b\\")
    assert term.cursor_position() == (0, 3), (
        f"cursor should land on the first line below the 3-row image, got {term.cursor_position()}"
    )


def test_kitty_placement_C1_suppresses_cursor_move():
    """C=1 suppresses the post-placement cursor move; C=0 keeps the default"""
    term = Terminal(40, 10)
    # 1x5 image spans 3 rows under default cell dimensions
    term.process_str("\x1b_Ga=t,f=24,i=5,s=1,v=5;" + "A" * 20 + "\x1b\\")

    term.process_str("\x1b_Ga=p,i=5,C=1\x1b\\")
    assert term.cursor_position() == (0, 0), "C=1 must suppress the cursor move"
    assert term.graphics_count() == 1, "C=1 suppresses only the move, not the placement"

    term.process_str("\x1b_Ga=p,i=5,C=0\x1b\\")
    assert term.cursor_position() == (0, 3), "C=0 keeps the default advance"


def test_kitty_virtual_placement_does_not_advance_cursor():
    """U=1 virtual placements occupy placeholder cells but never move the cursor"""
    term = Terminal(40, 10)
    # 1x5 image spans 3 rows under default cell dimensions
    term.process_str("\x1b_Ga=t,f=24,i=5,s=1,v=5;" + "A" * 20 + "\x1b\\")
    term.process_str("\x1b_Ga=p,i=5,U=1,c=2,r=2\x1b\\")
    assert term.cursor_position() == (0, 0), "U=1 placement must not move the cursor"


def test_decsdm_scrolling_mode_places_at_cursor():
    """Default (DECSDM reset): sixel paints at the cursor and the cursor
    rests ON the image's last occupied row — the program's next newline
    completes the move below it (PM-006 last-row semantics)"""
    term = Terminal(40, 10)
    term.process_str("\x1b[6;11H")
    term.process_str("\x1bPq????\x1b\\")
    assert term.graphics_count() == 1
    g = term.graphics_at_row(5)[0]
    assert g.position == (10, 5), f"expected cursor placement, got {g.position}"
    assert term.cursor_position() == (0, 5), "cursor parks on the image's last row"
    # The next newline completes the move below the image.
    term.process_str("\n")
    assert term.cursor_position() == (0, 6), "the newline moves below the image"


def test_decsdm_display_mode_places_at_home():
    """DECSET 80: sixel paints at the home position without moving the cursor"""
    term = Terminal(40, 10)
    term.process_str("\x1b[?80h")
    term.process_str("\x1b[6;11H")
    term.process_str("\x1bPq????\x1b\\")
    assert term.graphics_count() == 1
    g = term.graphics_at_row(0)[0]
    assert g.position == (0, 0), f"expected home placement, got {g.position}"
    assert term.cursor_position() == (10, 5), "display mode must not move the cursor"


def test_decsdm_decrqm_report_and_resets():
    """DECSDM is reported by DECRQM and reset by DECSTR/RIS"""
    term = Terminal(40, 10)
    term.process_str("\x1b[?80$p")
    assert term.drain_responses() == b"\x1b[?80;2$y"

    term.process_str("\x1b[?80h")
    term.process_str("\x1b[?80$p")
    assert term.drain_responses() == b"\x1b[?80;1$y"

    term.process_str("\x1b[?80l\x1b[?80$p")
    assert term.drain_responses() == b"\x1b[?80;2$y"

    term.process_str("\x1b[?80h\x1b[!p\x1b[?80$p")
    assert term.drain_responses() == b"\x1b[?80;2$y", "DECSTR resets DECSDM"

    term.process_str("\x1b[?80h\x1bc\x1b[?80$p")
    assert term.drain_responses() == b"\x1b[?80;2$y", "RIS resets DECSDM"


def test_xtcolors_slot_store_and_restore():
    """CSI Pi # P stores into slot Pi and CSI Pi # Q restores it without
    popping; Pi 0/omitted keeps push/pop semantics"""
    term = Terminal(40, 10)
    term.process_str("\x1b]4;1;rgb:ff/00/ff\x1b\\")
    term.process_str("\x1b[1#P")

    # depth 1
    term.process_str("\x1b[#R")
    assert term.drain_responses() == b"\x1b[?1;1#Q"

    term.process_str("\x1b]4;1;rgb:00/00/ff\x1b\\")
    term.process_str("\x1b[1#Q")
    # slot restore applied ff00ff and did not pop
    term.process_str("\x1b[#R")
    assert term.drain_responses() == b"\x1b[?1;1#Q"


def test_xtcolors_slot_growth_reported():
    """Storing into a slot beyond the current depth grows the stack; # R
    reflects the depth and high-water mark"""
    term = Terminal(40, 10)
    term.process_str("\x1b[3#P")
    term.process_str("\x1b[#R")
    assert term.drain_responses() == b"\x1b[?3;3#Q"

    term.process_str("\x1b[1#Q")  # slot restore: depth unchanged
    term.process_str("\x1b[0#Q")  # pop: depth 2
    term.process_str("\x1b[#R")
    assert term.drain_responses() == b"\x1b[?2;3#Q"


def test_export_asciicast_v3_round_trip():
    """export_asciicast_v3 parses per the v3 spec: version-3 header with a
    nested term object, relative intervals, and g graphics events carrying
    the stored graphics (live and scrollback) with base64 RGBA data"""
    import base64
    import json

    term = Terminal(80, 10)
    term.start_recording("v3 test")
    term.process_str("hello\r\n")
    term.process_str("\x1bPq????\x1b\\")  # minimal sixel -> 1 graphic
    session = term.stop_recording()
    cast = term.export_asciicast_v3(session)

    lines = cast.splitlines()
    header = json.loads(lines[0])
    assert header["version"] == 3
    assert header["term"]["cols"] == 80
    assert header["term"]["rows"] == 10
    assert header["title"] == "v3 test"

    events = [json.loads(l) for l in lines[1:]]
    outputs = [e for e in events if e[1] == "o"]
    graphics = [e for e in events if e[1] == "g"]
    assert outputs, "output events present"
    assert all(isinstance(e[0], float) for e in events), "relative intervals"

    assert len(graphics) == 1
    payload = graphics[0][2]
    assert payload["protocol"] == "sixel"
    assert payload["scrollback"] is False
    base64.b64decode(payload["data"])

    # v2 export of the same session stays graphics-free (unchanged shape)
    cast_v2 = term.export_asciicast(session)
    v2_events = [json.loads(l) for l in cast_v2.splitlines()[1:]]
    assert all(e[1] != "g" for e in v2_events)


if __name__ == "__main__":
    pytest.main([__file__, "-v"])


def test_osc22_pointer_shape_event():
    """OSC 22 (kitty/ghostty/iTerm2 pointer-shape meaning) surfaces as a
    pointer_shape_changed event; the empty shape resets to None."""
    term = Terminal(80, 24)

    term.process(b"\x1b]22;ew-resize\x1b\\")
    events = term.poll_events()
    changed = [e for e in events if e.get("type") == "pointer_shape_changed"]
    assert changed, f"pointer_shape_changed event expected: {events}"
    assert changed[-1]["shape"] == "ew-resize"

    # The empty shape resets to the terminal's own pointer.
    term.process(b"\x1b]22;\x1b\\")
    events = term.poll_events()
    changed = [e for e in events if e.get("type") == "pointer_shape_changed"]
    assert changed, "reset event expected"
    assert changed[-1]["shape"] is None


def test_pointer_shape_changed_subscription_filter():
    """Regression: TerminalEventKind::ALL omitted pointer_shape_changed, so a
    kinds-filtered subscription silently never matched. A filtered observer
    must still receive the event."""
    term = Terminal(80, 24)
    received = []
    term.add_observer(lambda e: received.append(e), kinds=["pointer_shape_changed"])

    term.process(b"\x1b]22;ew-resize\x1b\\")
    assert received, "filtered observer must receive pointer_shape_changed"
    assert received[-1]["type"] == "pointer_shape_changed"
    assert received[-1]["shape"] == "ew-resize"


def test_search_ignores_scrollback():
    """RC-066: search() is documented as visible-screen only."""
    term = Terminal(80, 3)
    term.process_str("needle\r\n" + "x\r\n" * 5)
    assert term.search("needle") == []


def test_regex_search_reports_negative_scrollback_rows():
    """RC-066: a scrollback match has a negative row that can be passed back."""
    term = Terminal(80, 3)
    term.process_str("needle needle\r\n" + "x\r\n" * 5)
    first, second = term.regex_search("needle")
    assert first.row == first.end_row < 0
    following = term.next_regex_match(first.row, first.col)
    assert following is not None
    assert following.col == second.col


def test_set_event_subscription_none_clears_and_unknown_kinds_raise():
    """None removes the filter; a misspelled kind is an error."""
    term = Terminal(80, 24)
    term.set_event_subscription([])
    term.process(b"\x07")
    assert term.poll_subscribed_events() == []
    term.set_event_subscription(None)
    term.process(b"\x07")
    assert any(e["type"] == "bell" for e in term.poll_subscribed_events())
    with pytest.raises(ValueError):
        term.set_event_subscription(["Bell"])


@pytest.mark.parametrize(
    "method",
    [
        "screenshot",
        "screenshot_to_file",
        "screenshot_config",
        "screenshot_to_file_config",
    ],
)
def test_screenshot_leaves_the_terminal_usable_from_other_threads(method, tmp_path):
    """A screenshot renders from a copy, so it holds no borrow of the terminal."""
    term = Terminal(200, 50)
    config = ScreenshotConfig()
    path = str(tmp_path / "shot.png")
    args = {
        "screenshot": (),
        "screenshot_to_file": (path,),
        "screenshot_config": (config,),
        "screenshot_to_file_config": (path, config),
    }[method]
    done = threading.Event()
    errors: list[Exception] = []

    def shoot() -> None:
        try:
            for _ in range(8):
                getattr(term, method)(*args)
        except Exception as error:  # noqa: BLE001 (asserted by the main thread)
            errors.append(error)
        finally:
            done.set()

    worker = threading.Thread(target=shoot)
    worker.start()
    calls = 0
    try:
        while not done.is_set():
            term.process(f"line {calls}\r\n".encode())
            term.resize(200, 50)
            term.set_title("t")
            calls += 1
            done.wait(0.002)
    finally:
        worker.join()

    assert not errors, errors
    assert calls


def test_fill_and_erase_rectangle_match_the_sequences():
    """fill_rectangle/erase_rectangle handle wide and wrapped rows as DECFRA/DECERA."""
    for op, sequence in (
        (lambda t: t.fill_rectangle(0, 1, 0, 2, "X"), "\x1b[88;1;2;1;3$x"),
        (lambda t: t.erase_rectangle(0, 0, 0, 9), "\x1b[1;1;1;10$z"),
    ):
        for text in ("日本語", "abcdefghijkl"):
            api, seq = Terminal(10, 3), Terminal(10, 3)
            api.process_str(text)
            seq.process_str(text)
            op(api)
            seq.process_str(sequence)
            assert api.content() == seq.content()

    term = Terminal(10, 3)
    for ch in ("日", "\x1b"):
        term.fill_rectangle(0, 0, 0, 5, ch)
    assert term.content().strip() == ""


def test_sample_half_block_skips_the_rows_scrolled_off():
    colors = [(255, 0, 0, 255), (0, 255, 0, 255), (0, 0, 255, 255), (255, 255, 0, 255)]
    pixels = b"".join(bytes(color) * 2 for color in colors)
    term = Terminal(10, 6, scrollback=100)
    payload = base64.b64encode(pixels).decode()
    term.process_str(f"\x1b_Ga=T,i=1,f=32,s=1,v=8,q=2;{payload}\x1b\\")
    term.process_str("\x1b[6;1H\n\n")
    graphic = term.graphics_at_row(0)[0]
    assert graphic.scroll_offset_rows == 2
    assert graphic.sample_half_block(0, 0, 1, 2) == (colors[2], colors[2])
    assert graphic.sample_half_block(0, 1, 1, 2) == (colors[3], colors[3])
    assert graphic.sample_half_block(0, 2, 1, 2) is None
