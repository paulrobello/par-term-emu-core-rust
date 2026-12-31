"""
Integration tests for Python Terminal bindings

Tests the Python API for the Rust Terminal implementation, including:
- Grid access methods
- Cursor position and state
- Title and mode getters
- Cell attribute queries
- Color operations
- Screenshot generation
"""

import pytest
from par_term_emu_core_rust import Terminal, _native


class TestTerminalBasics:
    """Test basic Terminal creation and properties"""

    def test_create_terminal(self):
        """Test creating a Terminal instance"""
        term = Terminal(80, 24)
        assert term.size() == (80, 24)

    def test_create_with_scrollback(self):
        """Test creating a Terminal with custom scrollback"""
        term = Terminal(80, 24, scrollback=5000)
        assert term.size() == (80, 24)
        assert term.scrollback_len() == 0  # Initially empty

    def test_invalid_dimensions(self):
        """Test that zero dimensions raise an error"""
        with pytest.raises(ValueError):
            Terminal(0, 24)

        with pytest.raises(ValueError):
            Terminal(80, 0)

    def test_resize(self):
        """Test resizing the terminal"""
        term = Terminal(80, 24)
        term.resize(100, 30)
        assert term.size() == (100, 30)

    def test_resize_invalid(self):
        """Test that invalid resize raises an error"""
        term = Terminal(80, 24)

        with pytest.raises(ValueError):
            term.resize(0, 24)

        with pytest.raises(ValueError):
            term.resize(80, 0)


class TestCursorOperations:
    """Test cursor position and state"""

    def test_cursor_initial_position(self):
        """Test cursor starts at (0, 0)"""
        term = Terminal(80, 24)
        assert term.cursor_position() == (0, 0)

    def test_cursor_movement(self):
        """Test cursor movement via escape sequences"""
        term = Terminal(80, 24)

        # Move to (10, 15) using CSI H (1-indexed)
        term.process_str("\x1b[16;11H")
        assert term.cursor_position() == (10, 15)

        # Move using other sequences
        term.process_str("\x1b[A")  # Up
        assert term.cursor_position() == (10, 14)

        term.process_str("\x1b[5C")  # Right 5
        assert term.cursor_position() == (15, 14)

    def test_cursor_visibility(self):
        """Test cursor visibility state"""
        term = Terminal(80, 24)

        # Show cursor (default)
        term.process_str("\x1b[?25h")
        assert term.cursor_visible() is True

        # Hide cursor
        term.process_str("\x1b[?25l")
        assert term.cursor_visible() is False

    def test_cursor_style(self):
        """Test setting cursor style"""
        term = Terminal(80, 24)

        term.process_str("\x1b[1 q")  # Blinking block
        assert str(term.cursor_style()) == "CursorStyle.BlinkingBlock"
        term.process_str("\x1b[2 q")  # Steady block
        assert str(term.cursor_style()) == "CursorStyle.SteadyBlock"
        term.process_str("\x1b[3 q")  # Blinking underline
        assert str(term.cursor_style()) == "CursorStyle.BlinkingUnderline"
        term.process_str("\x1b[4 q")  # Steady underline
        assert str(term.cursor_style()) == "CursorStyle.SteadyUnderline"
        term.process_str("\x1b[5 q")  # Blinking bar
        assert str(term.cursor_style()) == "CursorStyle.BlinkingBar"
        term.process_str("\x1b[6 q")  # Steady bar
        assert str(term.cursor_style()) == "CursorStyle.SteadyBar"


class TestContentOperations:
    """Test content reading and querying"""

    def test_enq_answerback_string(self):
        """ENQ (0x05) returns configured answerback via bindings"""

        term = Terminal(80, 24)

        # Default disabled
        term.process(b"\x05")
        assert term.drain_responses() == b""
        assert term.answerback_string() is None

        # Configure answerback
        term.set_answerback_string("par-term")
        assert term.answerback_string() == "par-term"

        term.process(b"\x05")
        assert term.drain_responses() == b"par-term"

        # Disable again
        term.set_answerback_string(None)
        term.process(b"\x05")
        assert term.drain_responses() == b""

    def test_write_simple_text(self):
        """Test writing and reading simple text"""
        term = Terminal(80, 24)
        term.process_str("Hello, World!")

        content = term.content()
        assert "Hello, World!" in content

    def test_write_with_newlines(self):
        """Test writing text with newlines"""
        term = Terminal(80, 24)
        term.process_str("Line 1\nLine 2\nLine 3")

        content = term.content()
        assert "Line 1" in content
        assert "Line 2" in content
        assert "Line 3" in content

    def test_get_line(self):
        """Test getting specific lines"""
        term = Terminal(80, 24)
        term.process_str("\x1b[1HFirst Line")
        term.process_str("\x1b[2HSecond Line")
        term.process_str("\x1b[3HThird Line")

        line0 = term.get_line(0)
        line1 = term.get_line(1)
        line2 = term.get_line(2)

        assert "First Line" in line0
        assert "Second Line" in line1
        assert "Third Line" in line2

    def test_get_line_invalid(self):
        """Test getting line with invalid row returns None"""
        term = Terminal(80, 24)
        assert term.get_line(100) is None
        assert term.get_line(-1) is None

    def test_get_line_unwrapped_with_wrapping(self):
        """Test get_line_unwrapped returns full logical line across wraps"""
        term = Terminal(10, 4)

        # Write a long line that wraps across multiple rows
        long_text = "ABCDEFGHijklmnop"
        term.process_str(long_text)

        # Row 0 and row 1 should contain fragments of the same logical line.
        # get_line_unwrapped should return the full line regardless of which
        # physical row we query from.
        full0 = term.get_line_unwrapped(0)
        full1 = term.get_line_unwrapped(1)

        assert full0 is not None
        assert full1 is not None
        assert long_text in full0
        assert full0 == full1

    def test_get_char(self):
        """Test getting individual characters"""
        term = Terminal(80, 24)
        term.process_str("ABC")

        assert term.get_char(0, 0) == "A"
        assert term.get_char(1, 0) == "B"
        assert term.get_char(2, 0) == "C"
        assert term.get_char(3, 0) == " "  # Empty cells are spaces

    def test_get_char_invalid(self):
        """Test getting char with invalid position returns None"""
        term = Terminal(80, 24)
        assert term.get_char(100, 0) is None
        assert term.get_char(0, 100) is None


class TestColorOperations:
    """Test color operations and queries"""

    def test_get_fg_color(self):
        """Test getting foreground colors"""
        term = Terminal(80, 24)

        # Write with red foreground
        term.process_str("\x1b[31mRed")

        # Get color at position: SGR 31 resolves through the live
        # ANSI palette (ARC-101), not a fixed xterm table.
        color = term.get_fg_color(0, 0)
        assert color == term.get_ansi_palette()[1]

    def test_get_bg_color(self):
        """Test getting background colors"""
        term = Terminal(80, 24)

        # Write with green background
        term.process_str("\x1b[42mGreen BG")

        color = term.get_bg_color(0, 0)
        assert color == term.get_ansi_palette()[2]

    def test_rgb_colors(self):
        """Test RGB color support"""
        term = Terminal(80, 24)

        # Set RGB foreground color
        term.process_str("\x1b[38;2;255;128;64mRGB Text")

        # Get color (should be RGB)
        color = term.get_fg_color(0, 0)
        assert color == (255, 128, 64)

    def test_256_colors(self):
        """Test 256-color palette support"""
        term = Terminal(80, 24)

        # Set 256-color foreground
        term.process_str("\x1b[38;5;123m256 Color")

        color = term.get_fg_color(0, 0)
        assert color == (135, 255, 255)

    def test_color_reset(self):
        """Test color reset to defaults"""
        term = Terminal(80, 24)

        # Set colors
        term.process_str("\x1b[31;42mColored")
        fg, bg = term.get_fg_color(0, 0), term.get_bg_color(0, 0)
        palette = term.get_ansi_palette()
        assert fg == palette[1] and bg == palette[2], "colors applied"

        # Reset
        term.process_str("\x1b[0mReset")

        # The reset cell is back to the terminal defaults
        assert term.get_fg_color(7, 0) == term.get_fg_color(7, 1), (
            "reset cell matches an untouched cell's default fg"
        )
        assert term.get_bg_color(7, 0) == term.get_bg_color(7, 1), (
            "reset cell matches an untouched cell's default bg"
        )


class TestCellAttributes:
    """Test cell attribute queries"""

    def test_get_attributes_bold(self):
        """Test getting bold attribute"""
        term = Terminal(80, 24)

        # Write with bold
        term.process_str("\x1b[1mBold")

        attrs = term.get_attributes(0, 0)
        assert attrs is not None
        assert attrs.bold is True

    def test_get_attributes_italic(self):
        """Test getting italic attribute"""
        term = Terminal(80, 24)

        term.process_str("\x1b[3mItalic")

        attrs = term.get_attributes(0, 0)
        assert attrs is not None
        assert attrs.italic is True

    def test_get_attributes_underline(self):
        """Test getting underline attribute"""
        term = Terminal(80, 24)

        term.process_str("\x1b[4mUnderline")

        attrs = term.get_attributes(0, 0)
        assert attrs is not None
        assert attrs.underline is True

    def test_get_attributes_multiple(self):
        """Test multiple attributes combined"""
        term = Terminal(80, 24)

        term.process_str("\x1b[1;3;4mBold Italic Underline")

        attrs = term.get_attributes(0, 0)
        assert attrs is not None
        assert attrs.bold is True
        assert attrs.italic is True
        assert attrs.underline is True


class TestCellBorders:
    """Test rectangle borders through the Python cell readback surface."""

    _RECTANGLE = (
        b"\x1b[2;3H"
        b"\x1bP1+bcell-border;set;67;16;fg;0;1;1;2\x1b\\"
        b"\x1bP1+bcell-border;round;1;1;2\x1b\\"
    )

    def test_border_masks_default_to_zero(self) -> None:
        term = Terminal(8, 4)
        term.process(self._RECTANGLE)
        attrs = term.get_attributes(2, 1)
        assert attrs is not None
        assert attrs.border_segment_mask == 0
        assert attrs.border_joint_mask == 0

    def test_rectangle_border_masks_once_enabled(self) -> None:
        """set_cell_borders opts a Terminal in; the rectangle then paints."""
        term = Terminal(8, 4)
        _native.set_cell_borders(term, True)
        term.process(self._RECTANGLE)

        attrs = term.get_attributes(2, 1)
        assert attrs is not None
        assert (attrs.border_segment_mask, attrs.border_joint_mask) == (67, 1)
        cells = term.get_line_cells(1)
        for col in (2, 3):
            assert (
                cells[col][3].border_segment_mask,
                cells[col][3].border_joint_mask,
            ) == (67, 1)
        assert (cells[4][3].border_segment_mask, cells[4][3].border_joint_mask) == (
            0,
            0,
        )
        assert (cells[1][3].border_segment_mask, cells[1][3].border_joint_mask) == (
            0,
            0,
        )

    def test_set_cell_borders_can_turn_the_protocol_off_again(self) -> None:
        term = Terminal(8, 4)
        _native.set_cell_borders(term, True)
        _native.set_cell_borders(term, False)
        term.process(self._RECTANGLE)
        attrs = term.get_attributes(2, 1)
        assert attrs is not None
        assert attrs.border_segment_mask == 0

    def test_cell_border_features_round_trip(self) -> None:
        term = Terminal(8, 4)
        assert _native.cell_border_features(term) is None

        _native.set_cell_borders(term, True)
        assert _native.cell_border_features(term) is None

        _native.set_cell_borders(term, True, features="rect,half,round")
        assert _native.cell_border_features(term) == "rect,half,round"

    def test_cell_border_features_imply_storing(self) -> None:
        """A feature list enables the protocol, as set_cell_borders(True) does."""
        term = Terminal(8, 4)
        _native.set_cell_borders(term, False, features="rect")
        term.process(self._RECTANGLE)
        attrs = term.get_attributes(2, 1)
        assert attrs is not None
        assert attrs.border_segment_mask == 67

    def test_cell_border_query_is_answered_only_with_features(self) -> None:
        term = Terminal(8, 4)
        query = b"\x1bP1+bcell-border;q\x1b\\"

        _native.set_cell_borders(term, True)
        term.process(query)
        assert term.drain_responses() == b""

        _native.set_cell_borders(term, True, features="rect,round")
        term.process(query)
        assert term.drain_responses() == b"\x1bP1+bcell-border;ok;1;rect,round\x1b\\"

    @pytest.mark.parametrize(
        "features", ["", "  ", "bogus", "rect,bogus", "rect,,half"]
    )
    def test_set_cell_borders_rejects_invalid_features(self, features: str) -> None:
        """An unknown or empty name must raise, never advertise nothing."""
        term = Terminal(8, 4)
        with pytest.raises(ValueError):
            _native.set_cell_borders(term, True, features=features)
        assert _native.cell_border_features(term) is None


class TestTitleOperations:
    """Test window title operations"""

    def test_title_initial(self):
        """Test initial title is empty"""
        term = Terminal(80, 24)
        assert term.title() == ""

    def test_set_title_osc0(self):
        """Test setting title with OSC 0"""
        term = Terminal(80, 24)
        term.process_str("\x1b]0;Test Title\x07")
        assert term.title() == "Test Title"

    def test_set_title_osc2(self):
        """Test setting title with OSC 2"""
        term = Terminal(80, 24)
        term.process_str("\x1b]2;Another Title\x07")
        assert term.title() == "Another Title"

    def test_title_with_unicode(self):
        """Test title with Unicode characters"""
        term = Terminal(80, 24)
        term.process_str("\x1b]0;测试标题\x07")
        assert term.title() == "测试标题"

    def test_title_stack(self):
        """Test title push/pop stack"""
        term = Terminal(80, 24)

        term.process_str("\x1b]0;Original\x07")
        assert term.title() == "Original"

        # Push title
        term.process_str("\x1b]21\x07")

        # Change title
        term.process_str("\x1b]0;New\x07")
        assert term.title() == "New"

        # Pop title
        term.process_str("\x1b]23\x07")
        assert term.title() == "Original"


class TestScrollback:
    """Test scrollback operations"""

    def test_scrollback_initial_empty(self):
        """Test scrollback is initially empty"""
        term = Terminal(80, 24)
        assert term.scrollback_len() == 0
        assert term.scrollback() == []

    def test_scrollback_fills_on_scroll(self):
        """Test scrollback fills when terminal scrolls"""
        term = Terminal(80, 5)  # Small terminal

        # Write more lines than terminal height
        for i in range(10):
            term.process_str(f"Line {i}\n")

        # Should have scrollback
        scrollback_len = term.scrollback_len()
        assert scrollback_len > 0

    def test_scrollback_content(self):
        """Test scrollback content retrieval"""
        term = Terminal(80, 5, scrollback=100)

        # Write lines to fill scrollback
        for i in range(10):
            term.process_str(f"Line {i}\n")

        scrollback = term.scrollback()
        assert len(scrollback) > 0
        # Earlier lines should be in scrollback


class TestModesAndModes:
    """Test terminal modes and state"""

    def test_alt_screen_mode(self):
        """Test alternate screen buffer"""
        term = Terminal(80, 24)

        # Write to main screen
        term.process_str("Main Screen")

        # Switch to alt screen
        term.process_str("\x1b[?1049h")

        # Alt screen should be empty
        content = term.content()
        assert "Main Screen" not in content

        # Switch back
        term.process_str("\x1b[?1049l")

        # Main screen content should be back
        content = term.content()
        assert "Main Screen" in content

    def test_application_cursor_mode(self):
        """Test application cursor mode"""
        term = Terminal(80, 24)

        # Enable application cursor
        term.process_str("\x1b[?1h")
        assert term.application_cursor() is True

        # Disable
        term.process_str("\x1b[?1l")
        assert term.application_cursor() is False

    def test_application_keypad_mode(self):
        """Test application keypad mode (DECPAM/DECPNM)"""
        term = Terminal(80, 24)

        # Enable application keypad (ESC =)
        term.process_str("\x1b=")
        assert term.application_keypad() is True

        # Disable (ESC >)
        term.process_str("\x1b>")
        assert term.application_keypad() is False

    def test_mouse_tracking_mode(self):
        """Test mouse tracking modes"""
        term = Terminal(80, 24)

        term.process_str("\x1b[?1000h")  # Normal tracking
        assert term.mouse_mode() == "normal"
        term.process_str("\x1b[?1002h")  # Button event
        assert term.mouse_mode() == "button"
        term.process_str("\x1b[?1003h")  # Any event
        assert term.mouse_mode() == "any"

        # Disable
        term.process_str("\x1b[?1000l")
        assert term.mouse_mode() == "off"

    def test_bracketed_paste_mode(self):
        """Test bracketed paste mode"""
        term = Terminal(80, 24)

        # Enable bracketed paste
        term.process_str("\x1b[?2004h")
        assert term.bracketed_paste() is True

        # Disable
        term.process_str("\x1b[?2004l")
        assert term.bracketed_paste() is False


class TestHyperlinks:
    """Test hyperlink operations"""

    def test_hyperlink_basic(self):
        """Test basic hyperlink support"""
        term = Terminal(80, 24)

        # Set hyperlink
        term.process_str("\x1b]8;;https://example.com\x07Click\x1b]8;;\x07")

        # Get hyperlink at position
        url = term.get_hyperlink(0, 0)
        assert url == "https://example.com"

    def test_hyperlink_end(self):
        """Test ending a hyperlink"""
        term = Terminal(80, 24)

        term.process_str("\x1b]8;;https://example.com\x07Link\x1b]8;;\x07 No Link")

        # Link at start
        assert term.get_hyperlink(0, 0) == "https://example.com"

        # No link after end
        assert term.get_hyperlink(5, 0) is None

    def test_hyperlink_none_when_empty(self):
        """Test get_hyperlink returns None when no link"""
        term = Terminal(80, 24)
        term.process_str("No link here")

        assert term.get_hyperlink(0, 0) is None


class TestReset:
    """Test terminal reset operations"""

    def test_reset_clears_state(self):
        """Test that reset clears terminal state"""
        term = Terminal(80, 24)

        # Set up some state
        term.process_str("\x1b[10;20H")  # Move cursor
        term.process_str("\x1b[31m")  # Red fg
        term.process_str("\x1b[1m")  # Bold
        term.process_str("Some text")

        # Reset
        term.process_str("\x1bc")

        # Cursor should be at origin
        assert term.cursor_position() == (0, 0)

    def test_reset_clears_content(self):
        """Test that clear (not reset) clears content"""
        term = Terminal(80, 24)
        term.process_str("Some content")

        # Clear screen
        term.process_str("\x1b[2J")

        content = term.content()
        # Should be mostly empty (spaces)
        assert "Some content" not in content


class TestSpecialFeatures:
    """Test special features"""

    def test_focus_events(self):
        """Test focus event sequences"""
        term = Terminal(80, 24)

        focus_in = term.get_focus_in_event()
        focus_out = term.get_focus_out_event()

        # Methods exist and return bytes
        assert isinstance(focus_in, bytes)
        assert isinstance(focus_out, bytes)

    def test_repr_and_str(self):
        """Test __repr__ and __str__ methods"""
        term = Terminal(80, 24)

        repr_str = repr(term)
        assert "Terminal" in repr_str
        assert "80" in repr_str
        assert "24" in repr_str

        str_str = str(term)
        assert isinstance(str_str, str)

    def test_process_bytes(self):
        """Test processing bytes instead of strings"""
        term = Terminal(80, 24)

        # Process bytes directly
        term.process(b"Hello")
        term.process(b"\x1b[31m")  # Red
        term.process(b"World")

        content = term.content()
        assert "Hello" in content
        assert "World" in content

    def test_text_selection_and_brackets(self):
        """Test find_matching_bracket and select_semantic_region APIs"""
        term = Terminal(40, 5)

        # Brackets and quoted region
        term.process_str('(inner)\n"hello world"')

        # Matching brackets on first line
        match_open = term.find_matching_bracket(0, 0)
        match_close = term.find_matching_bracket(6, 0)
        assert match_open == (6, 0)
        assert match_close == (0, 0)

        # Semantic region inside quotes on second line
        # Need to click INSIDE the quotes (e.g., on 'h' in "hello"), not on the delimiter
        region = term.select_semantic_region(8, 1, '"')
        assert region == "hello world"


class TestKittyFileMediaGate:
    """Test the Kitty file-media switch (SEC-101)"""

    def test_default_mode_is_temp_only(self):
        term = Terminal(10, 5)
        assert term.get_allow_file_media() == "temp_only"

    def test_setter_round_trip(self):
        term = Terminal(10, 5)
        term.set_allow_file_media("all")
        assert term.get_allow_file_media() == "all"
        term.set_allow_file_media("off")
        assert term.get_allow_file_media() == "off"
        term.set_allow_file_media("temp-only")  # hyphen alias
        assert term.get_allow_file_media() == "temp_only"

    def test_invalid_mode_raises_value_error(self):
        term = Terminal(10, 5)
        with pytest.raises(ValueError):
            term.set_allow_file_media("yes")

    def test_off_blocks_t_of_t_from_output(self, tmp_path):
        """A t=t APC naming a spec-named temp file must not delete it when disabled"""
        import base64

        png = (
            b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR"
            + b"\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00"
            + b"\x1f\x15\xc4\x89"  # 1x1 header; bytes need not decode — gate fires first
        )
        target = tmp_path / "tty-graphics-protocol-innocent.png"
        target.write_bytes(png)

        apc = (
            "\x1b_Ga=T,f=100,t=t;"
            + base64.b64encode(str(target).encode()).decode().rstrip("=")
            + "\x1b\\"
        )

        term = Terminal(10, 5)
        term.set_allow_file_media("off")
        term.process_str(apc)
        assert target.exists(), "disabled t=t must leave the file alone"


class TestCellBorderExports:
    """The package re-exports the module-level cell border functions"""

    def test_package_exports_the_cell_border_functions(self):
        import par_term_emu_core_rust as pkg

        assert "set_cell_borders" in pkg.__all__
        assert "cell_border_features" in pkg.__all__
        assert pkg.set_cell_borders is _native.set_cell_borders
        assert pkg.cell_border_features is _native.cell_border_features


if __name__ == "__main__":
    pytest.main([__file__, "-v"])


def test_subscription_changed_names_its_pane():
    term = Terminal(80, 24)
    term.set_tmux_control_mode(True)
    term.process(
        b"%subscription-changed cmd $0 @1 0 %2 : a\r\n"
        b"%subscription-changed cmd $1 - - - : v\r\n"
    )
    seen = [
        (n.session_id, n.window_id, n.pane_id, n.value)
        for n in term.drain_tmux_notifications()
        if n.notification_type == "subscription-changed"
    ]
    assert seen == [("$0", "@1", "%2", "a"), ("$1", None, None, "v")]


def test_select_semantic_region_outside_the_delimiters_is_none():
    term = Terminal(80, 24)
    term.process_str("call f(a) end")
    assert term.select_semantic_region(7, 0, "()") == "a"
    assert term.select_semantic_region(0, 0, "()") is None
    assert term.select_semantic_region(10, 0, "") is None
    assert term.get_selection() is None
