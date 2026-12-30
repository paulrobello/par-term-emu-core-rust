# Graphics Testing Guide

Quick reference for testing graphics support in par-term-emu-core-rust.

## Table of Contents
- [Overview](#overview)
- [Supported Protocols](#supported-protocols)
- [Quick Tests](#quick-tests)
- [Graphics in Scrollback](#graphics-in-scrollback)
- [Debug Logging](#debug-logging)
- [Python TUI Testing](#python-tui-testing)
- [Common Issues](#common-issues)
- [Python API Reference](#python-api-reference)
- [Performance Testing](#performance-testing)
- [Architecture Documentation](#architecture-documentation)
- [Test Images](#test-images)
- [Example Scripts](#example-scripts)
- [Tools](#tools)
- [Session Persistence](#session-persistence)
- [Next Steps](#next-steps)
- [Contributing](#contributing)

## Overview

This library implements comprehensive multi-protocol graphics support with unified storage and scrollback handling. All graphics are normalized to RGBA pixel data and managed through the `GraphicsStore` with configurable memory limits and resource tracking.

### Graphics Architecture

```mermaid
graph TB
    subgraph "Input Protocols"
        Sixel[Sixel DCS]
        ITerm[iTerm2 OSC 1337]
        Kitty[Kitty APC G]
    end

    subgraph "Parsers"
        SixelP[SixelParser]
        ITermP[ITermParser]
        KittyP[KittyParser]
    end

    subgraph "Graphics Store"
        TG[TerminalGraphic]
        Store[GraphicsStore]
        Limits[GraphicsLimits]
    end

    subgraph "Rendering"
        Active[Active Graphics]
        Scrollback[Scrollback Graphics]
        Anim[Animation Frames]
    end

    Sixel --> SixelP
    ITerm --> ITermP
    Kitty --> KittyP

    SixelP --> TG
    ITermP --> TG
    KittyP --> TG

    TG --> Store
    Limits --> Store

    Store --> Active
    Store --> Scrollback
    Store --> Anim

    style Sixel fill:#1b5e20,stroke:#4caf50,stroke-width:2px,color:#ffffff
    style ITerm fill:#1b5e20,stroke:#4caf50,stroke-width:2px,color:#ffffff
    style Kitty fill:#1b5e20,stroke:#4caf50,stroke-width:2px,color:#ffffff
    style SixelP fill:#0d47a1,stroke:#2196f3,stroke-width:2px,color:#ffffff
    style ITermP fill:#0d47a1,stroke:#2196f3,stroke-width:2px,color:#ffffff
    style KittyP fill:#0d47a1,stroke:#2196f3,stroke-width:2px,color:#ffffff
    style TG fill:#e65100,stroke:#ff9800,stroke-width:3px,color:#ffffff
    style Store fill:#e65100,stroke:#ff9800,stroke-width:3px,color:#ffffff
    style Limits fill:#ff6f00,stroke:#ffa726,stroke-width:2px,color:#ffffff
    style Active fill:#4a148c,stroke:#9c27b0,stroke-width:2px,color:#ffffff
    style Scrollback fill:#4a148c,stroke:#9c27b0,stroke-width:2px,color:#ffffff
    style Anim fill:#880e4f,stroke:#c2185b,stroke-width:2px,color:#ffffff
```

## Supported Protocols

| Protocol | Status | Format | Test Script |
|----------|--------|--------|-------------|
| Sixel | Complete | DCS | `examples/test_sixel_simple.py`, `examples/display_image_sixel.py` |
| iTerm2 Inline | Complete | OSC 1337 | Multipart and single-sequence transfers |
| Kitty Graphics | Complete | APC G | Virtual placements with Unicode placeholders |
| Kitty Animation | Complete | APC G | `scripts/test_kitty_animation.py` |

**Protocol Implementation Details:**
- **Sixel**: DEC VT340 compatible bitmap graphics with color palette support
- **iTerm2**: OSC 1337 inline images with base64 encoding; the payload is decoded by content sniffing, supporting every format the `image` crate has enabled (BMP, GIF, ICO, JPEG, PNG, PNM, QOI, TIFF, WebP, farbfeld), and TGA files that end with the version 2.0 footer (`TRUEVISION-XFILE.`), since TGA has no signature at its start
- **Kitty**: APC-based protocol with image ID reuse, virtual placements, and frame composition

## Quick Tests

### Sixel Graphics

```bash
# In par-term terminal
echo -e '\x1bPq"1;1;100;100#0;2;0;0;0#1;2;100;0;0#1!100~-\x1b\\'
```

### iTerm2 Inline Images

iTerm2 inline images are supported through OSC 1337 sequences. The library handles both single-sequence and multi-part transfers automatically.

```bash
# Example single-sequence transfer (base64 encode your image first)
echo -e '\x1b]1337;File=inline=1;size=1234:BASE64_DATA_HERE\x07'

# For actual testing, use a tool like imgcat if available
# Note: imgcat is part of iTerm2's shell integration utilities
```

### Kitty Graphics (Static Image)

```python
# Simple test with Python
import base64
from PIL import Image
import io

# Create a test image
img = Image.new("RGB", (100, 100), (255, 0, 0))
buf = io.BytesIO()
img.save(buf, format="PNG")
data = base64.standard_b64encode(buf.getvalue()).decode()

# Send to terminal
print(f"\x1b_Ga=T,f=100,t=d;{data}\x1b\\")
```

### Kitty Graphics Animation

```bash
# Run the animation test script
python scripts/test_kitty_animation.py

# The script demonstrates:
# - Multi-frame animation loading
# - Frame timing and composition
# - Animation control (play/pause/loop)
```

See detailed guide: [TESTING_KITTY_ANIMATIONS.md](TESTING_KITTY_ANIMATIONS.md)

## Graphics in Scrollback

All graphics protocols support scrollback:

```bash
# Display a graphic
echo -e '\x1bPq"1;1;100;100#0;2;0;0;0#1;2;100;0;0#1!100~-\x1b\\'

# Scroll it off screen
for i in {1..50}; do echo "line $i"; done

# Scroll back up to see it
# Use mouse wheel or Shift+PageUp
```

## Debug Logging

Enable debug output to track graphics processing:

```bash
# Set debug level (1=Error, 2=Info, 3=Debug, 4=Trace; unset or any other value disables the log)
export DEBUG_LEVEL=4

# Debug log location (one file per process, in the system temp dir:
# /tmp on Linux, per-user $TMPDIR on macOS, %TEMP% on Windows)
tail -f "${TMPDIR:-/tmp}"/par_term_emu_core_rust_debug_rust_*.log | grep -i "GRAPHICS\|KITTY"
```

**Debug Categories:**
- `GRAPHICS` - General graphics operations and scrolling
- `KITTY` - Kitty graphics protocol parsing and animation control
- `ITERM` - iTerm2 OSC 1337 parsing
- `ANIMATION` - Animation frame management and timing

## Python TUI Testing

For the Python TUI (par-term-emu-tui-rust):

```bash
cd ../par-term-emu-tui-rust
uv run par-term-emu-tui-rust

# Graphics render as half-block characters in TUI mode
```

## Common Issues

### Graphics not appearing

1. **Check protocol support**: Verify the terminal reports correct features
2. **Check image size**: Ensure within limits (16384x16384, 64 Mi pixels max)
3. **Check debug logs**: Look for parsing errors or resource limit rejections
4. **Verify cell dimensions**: Graphics renderer needs correct cell size

### Scrollback graphics rendering issues

1. **Check scroll offset calculation**: Graphics should track `scroll_offset_rows`
2. **Verify scrollback_row assignment**: Graphics moved to scrollback need proper row index
3. **Check texture clipping**: Partially visible graphics should clip correctly

### Animation not playing

**Frontend integration complete** - Animations are fully supported in both backend and frontend:

1. **Backend (Complete)**:
   - `update_animations()` is called periodically in par-term's render loop
   - Animation frames advance based on timing
   - State control (play/pause/stop/loop) is implemented

2. **Frontend (Complete)**:
   - Static graphics display correctly
   - Animation frame rendering is working
   - Graphics query methods properly integrated in par-term frontend

If animations aren't playing, check:
- Animation control sequences were sent correctly (action 'a', 'f', 's', etc.)
- Frame delays are appropriate (gap parameter)
- Debug logs show frame updates

See: [TESTING_KITTY_ANIMATIONS.md](TESTING_KITTY_ANIMATIONS.md) for detailed testing guide

## Python API Reference

The terminal provides the following graphics-related methods:

### Graphics Query Methods

```python
from par_term_emu_core_rust import Terminal

term = Terminal(80, 24)

# Get total graphics count
count = term.graphics_count()  # Returns: int

# Get graphics at specific row
graphics_list = term.graphics_at_row(row)  # Returns: list[Graphic]

# Get all graphics
all_graphics = term.graphics()  # Returns: list[Graphic]

# Clear all graphics
term.clear_graphics()
```

### Animation Control

```python
# Update animations and get changed image IDs
changed_ids = term.update_animations()  # Returns: list[int]
# Call this regularly (e.g., 60Hz) to advance animation frames
```

### Graphic Object

Graphics returned from query methods have the following properties:

| Property | Type | Description |
|----------|------|-------------|
| `id` | `int` | Unique placement ID (u64) |
| `protocol` | `str` | Protocol identifier ("sixel", "iterm", "kitty") |
| `position` | `tuple[int, int]` | `(col, row)` of top-left corner in grid coordinates |
| `width` | `int` | Current width in pixels (may change during animation) |
| `height` | `int` | Current height in pixels (may change during animation) |
| `original_width` | `int` | Original width as decoded from source |
| `original_height` | `int` | Original height as decoded from source |
| `scroll_offset_rows` | `int` | Number of rows scrolled from original position |
| `cell_dimensions` | `tuple[int, int] \| None` | `(cell_width, cell_height)` in pixels |
| `was_compressed` | `bool` | Whether the original data was compressed (for diagnostics) |
| `placement` | `ImagePlacement` | Unified placement metadata |

**Methods:**

| Method | Returns | Description |
|--------|---------|-------------|
| `get_pixel(x, y)` | `tuple[int, int, int, int] \| None` | RGBA color at coordinates, `None` if out of bounds |
| `pixels()` | `bytes` | Raw RGBA pixel data in row-major order |
| `cell_size(cell_width, cell_height)` | `tuple[int, int]` | `(cols, rows)` dimensions in terminal cells |
| `sample_half_block(col, row, cell_w, cell_h)` | `tuple \| None` | Half-block colors: `((top_rgba), (bottom_rgba))` |

### ImagePlacement Object

Unified placement metadata for rendering:

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `display_mode` | `str` | "inline" | Display mode ("inline" or "download") |
| `requested_width` | `ImageDimension` | auto | Requested width for sizing |
| `requested_height` | `ImageDimension` | auto | Requested height for sizing |
| `preserve_aspect_ratio` | `bool` | True | Whether to preserve aspect ratio |
| `columns` | `int \| None` | None | Number of columns (Kitty c=) |
| `rows` | `int \| None` | None | Number of rows (Kitty r=) |
| `z_index` | `int` | 0 | Z-index for layering |
| `x_offset` | `int` | 0 | X offset within cell in pixels |
| `y_offset` | `int` | 0 | Y offset within cell in pixels |

### ImageDimension Object

Dimension with unit for image sizing:

| Property | Type | Description |
|----------|------|-------------|
| `value` | `float` | Numeric value (0 means auto) |
| `unit` | `str` | Unit: "auto", "cells", "pixels", or "percent" |

**Methods:**

| Method | Returns | Description |
|--------|---------|-------------|
| `is_auto()` | `bool` | True if dimension is auto |

## Performance Testing

```bash
# Send many graphics quickly
for i in {1..100}; do
    echo -e '\x1bPq"1;1;50;50#0;2;0;0;0#1;2;100;0;0#1!50~-\x1b\\'
done

# Check memory usage
ps aux | grep par-term

# Check graphics count using Python bindings
python3 << 'EOF'
from par_term_emu_core_rust import Terminal

term = Terminal(80, 24)

# Send some test graphics
for i in range(10):
    term.process_str('\x1bPq"1;1;50;50#0;2;0;0;0#1;2;100;0;0#1!50~-\x1b\\')

print(f'Active graphics: {term.graphics_count()}')
print(f'Graphics at row 0: {len(term.graphics_at_row(0))}')
EOF
```

**Graphics Limits** (configurable via `GraphicsLimits`):
- Max width and height: 16,384 pixels (fixed)
- Max pixels per image: 67,108,864 (64 Mi, fixed)
- Max total memory: 256MB
- Max graphics count: 1,000 per screen (primary and alternate)
- Max scrollback graphics: 500

## Architecture Documentation

For implementation details, see:

**Graphics Module:**
- `crates/par-term-emu-core/src/graphics/mod.rs` - Unified graphics module with `TerminalGraphic` and `GraphicsStore`
- `crates/par-term-emu-core/src/graphics/iterm.rs` - iTerm2 inline image parser
- `crates/par-term-emu-core/src/graphics/kitty/` - Kitty graphics protocol parser
- `crates/par-term-emu-core/src/graphics/animation.rs` - Animation frame management and composition
- `crates/par-term-emu-core/src/graphics/placeholder.rs` - Unicode placeholder generation for Kitty virtual placements
- `crates/par-term-emu-core/src/graphics/serialization.rs` - JSON serialization for session persistence

**Sixel Support:**
- `crates/par-term-emu-core/src/sixel.rs` - Sixel parser implementation
- `crates/par-term-emu-core/src/terminal/sequences/dcs/mod.rs` - DCS (Device Control String) sequence handling (dispatches to `sixel.rs`, `query.rs`, `cell_border.rs`)

**Terminal Integration:**
- `crates/par-term-emu-core/src/terminal/graphics.rs` - Graphics storage, scrolling, and position management

**Documentation:**
- [Testing Kitty Animations](TESTING_KITTY_ANIMATIONS.md) - Animation-specific testing guide
- [Security Considerations](SECURITY.md) - Resource limits and memory management

## Test Images

Test images are available in the repository:

```text
images/
├── snake.png         # Snake game screenshot (274KB)
├── snake.sixel       # Snake as Sixel (265KB)
├── snake_tui.png     # Snake TUI version (5KB)
└── snake_tui.sixel   # Snake TUI as Sixel (9KB)
```

**Note**: Currently, test images are primarily snake game screenshots. Additional test images (basic colors, patterns, etc.) can be added for comprehensive protocol testing.

## Example Scripts

The repository includes several example scripts for testing graphics functionality:

**Sixel Graphics:**
- `examples/test_sixel_simple.py` - Basic Sixel parsing test with red square
- `examples/display_image_sixel.py` - Convert and display images as Sixel
- `examples/test_sixel_display.py` - Sixel display demonstration

**Kitty Graphics:**
- `scripts/test_kitty_animation.py` - Multi-frame animation test

**General:**
All example scripts are located in the `examples/` directory and can be run with:
```bash
python examples/<script_name>.py
```

## Tools

### External Image Display Tools

**imgcat (iTerm2)**
```bash
# Part of iTerm2 shell integration
# Sends images using OSC 1337 protocol
imgcat image.png
```

**kitty icat (Kitty terminal)**
```bash
# Requires Kitty terminal
# Uses Kitty graphics protocol
kitty +kitten icat image.png
```

**Note**: These tools send graphics using their respective protocols. The library implements the protocol handlers, so images sent by these tools will be parsed and stored correctly.

## Session Persistence

Graphics state can be serialized and restored for session persistence:

```python
from par_term_emu_core_rust import Terminal

term = Terminal(80, 24)

# ... load some graphics ...

# Export graphics state to JSON
json_str = term.export_graphics_json()
with open("session_graphics.json", "w") as f:
    f.write(json_str)

# Later, restore graphics state
with open("session_graphics.json") as f:
    json_str = f.read()
count = term.import_graphics_json(json_str)
print(f"Restored {count} graphics")
```

**Serialization includes:**
- Active placements with positions and pixel data
- Scrollback graphics
- Animation frames and state
- Stored Kitty images with their image IDs, including images that were never placed
- Virtual (Unicode placeholder) placements
- Pixel data that several entries share, written once

## Next Steps

1. **Sixel, iTerm2, Kitty** - All protocols working
2. **Scrollback persistence** - Graphics saved in scrollback
3. **Animation playback** - Fully integrated in backend and frontend
4. **Unicode placeholders** - The program prints the placeholder cells for a virtual placement; the terminal inserts none
5. **Session persistence** - JSON export/import for graphics state
6. **Performance optimization** - Consider texture caching, frame pooling for large animations

## Contributing

When adding graphics tests:
1. Add test script to `examples/` or `scripts/` directory
2. Document protocol specifics and expected behavior
3. Include expected output and verification steps
4. Test with multiple frontends if available
5. Update this documentation with new test cases
6. Add entries to the table of contents if adding new sections

**Testing Checklist:**
- Verify graphics are stored correctly (`graphics_count()`)
- Check position and dimensions (`graphics_at_row()`)
- Test scrollback persistence (scroll graphics off screen)
- Verify memory limits are enforced
- Test with various image sizes and formats
- Test session persistence (export/import JSON)
