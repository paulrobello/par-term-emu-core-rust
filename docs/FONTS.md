# Font Support for Screenshots

The screenshot functionality includes **two embedded fonts**, so no font installation is required for basic usage. The library automatically works out-of-the-box on all platforms without any external dependencies.

## Table of Contents

- [Overview](#overview)
- [Embedded Fonts (Default)](#embedded-fonts-default)
- [Emoji and CJK Fallback Fonts](#emoji-and-cjk-fallback-fonts)
- [Installation Options (Optional)](#installation-options-optional)
- [Docker/Container Environments](#dockercontainer-environments)
- [Troubleshooting](#troubleshooting)
- [Related Documentation](#related-documentation)

## Overview

**No installation required.** Screenshots work immediately with two embedded fonts that provide comprehensive character coverage.

However, you may want to install additional system fonts for:

- **Color emoji**: System emoji fonts provide better color emoji support (embedded emoji are monochrome)
- **Extended CJK**: System CJK fonts provide comprehensive East Asian character coverage
- **Custom styling**: Use your preferred monospace font

## Embedded Fonts (Default)

The library includes two embedded fonts that work without any external dependencies:

### 1. JetBrains Mono Regular (Main Font)

**License**: OFL-1.1 (SIL Open Font License)
**Size**: ~268 KB (embedded in binary)
**Location**: `crates/par-term-emu-core/src/screenshot/JetBrainsMono-Regular.ttf`

**Features**:

- Ligatures are not drawn: the main font is rasterized character by character, so `=>` and `!=` show as their two characters
- Full box drawing character support
- Excellent Unicode coverage for Latin, Cyrillic, Greek
- Clean, modern design optimized for code

### 2. Noto Emoji Regular (Emoji Fallback)

**License**: OFL-1.1 (SIL Open Font License)
**Size**: ~409 KB (embedded in binary)
**Location**: `crates/par-term-emu-core/src/screenshot/NotoEmoji-Regular.ttf`

**Features**:

- Universal emoji coverage (all Unicode emoji)
- Monochrome outline rendering (grayscale)
- Automatic fallback when system color emoji fonts are not available
- Works on all platforms without additional dependencies
- Used as the emoji font when no system emoji font can be loaded, and searched after the system fonts for a glyph they lack

JetBrains Mono is the default main font when no `font_path` is specified, and Noto Emoji provides emoji fallback on every platform regardless of which main font is used:

```python
# Take screenshot with default embedded fonts (JetBrains Mono + Noto Emoji)
term.screenshot_to_file("output.png")  # No setup needed!

# Or get bytes for in-memory processing
png_bytes = term.screenshot()  # Returns PNG bytes
```

## Emoji and CJK Fallback Fonts

The library uses a smart multi-tier fallback system to render all characters correctly:

```mermaid
graph TD
    Start[Render Character]
    CheckType{Character Type?}
    TryMain[Try Main Font<br/>JetBrains Mono or custom]
    CheckSuccess{Glyph Found?}

    TrySystemEmoji[Try System Emoji Fonts<br/>Apple/Segoe/Noto Color]
    TryEmbeddedEmoji[Use Embedded Noto Emoji<br/>if no system emoji font found]
    TryCJK[Try System CJK Fonts<br/>All available in priority order]
    CheckCJKGlyph{Glyph Found?}
    LaterFonts[Search the Remaining Emoji Fonts<br/>then embedded Noto Emoji]
    FinalFallback[Main Font Glyph<br/>or its missing-glyph box]
    Success[Render Glyph]

    Start --> CheckType
    CheckType -->|Emoji| TrySystemEmoji
    CheckType -->|CJK| TryCJK
    CheckType -->|Invisible or private use| Blank[Main Font Glyph or Blank<br/>no fallback fonts read]
    CheckType -->|Other| TryMain

    TryMain --> CheckSuccess
    CheckSuccess -->|Yes| Success
    CheckSuccess -->|No or Empty Bitmap| TrySystemEmoji

    TrySystemEmoji -->|Found| Success
    TrySystemEmoji -->|Loaded font and main font lack the glyph| LaterFonts
    LaterFonts -->|Found| Success
    LaterFonts -->|Not Found| FinalFallback
    TrySystemEmoji -->|No system emoji font found| TryEmbeddedEmoji
    TryEmbeddedEmoji -->|Found| Success
    TryEmbeddedEmoji -->|Not Found and main font lacks it| FinalFallback

    TryCJK --> CheckCJKGlyph
    CheckCJKGlyph -->|Yes| Success
    CheckCJKGlyph -->|No| TrySystemEmoji

    FinalFallback --> Success
    Blank --> Success

    class Start primary
    class TryMain,Blank,Success active
    class TrySystemEmoji,TryCJK,LaterFonts data
    class TryEmbeddedEmoji external
    class FinalFallback warning
    class CheckType,CheckSuccess,CheckCJKGlyph neutral

    classDef primary fill:#e65100,stroke:#ff9800,stroke-width:3px,color:#ffffff
    classDef active fill:#1b5e20,stroke:#4caf50,stroke-width:2px,color:#ffffff
    classDef data fill:#0d47a1,stroke:#2196f3,stroke-width:2px,color:#ffffff
    classDef external fill:#4a148c,stroke:#9c27b0,stroke-width:2px,color:#ffffff
    classDef warning fill:#ff6f00,stroke:#ffa726,stroke-width:2px,color:#ffffff
    classDef neutral fill:#37474f,stroke:#78909c,stroke-width:2px,color:#ffffff
```

### Font Fallback Chain

The main font renders all regular text. Emoji and CJK characters are always routed to their dedicated fallback fonts first; the main font's own emoji/CJK glyphs are used when the CJK fonts (for CJK) and the selected emoji font lack them, before the rest of the emoji list is searched.

**Characters with no picture** (white space except U+1680, which has a visible mark; control, format and other default-ignorable characters; the blank Braille pattern U+2800; and private use characters, including the Kitty placeholder U+10EEEE) take the main font's glyph, or stay blank when the main font has none. They never load a fallback font.

**For Emoji Characters** (automatic fallback chain):

1. **System emoji fonts** (the first font that loads is selected and asked first; tried in order until one loads):
   - **macOS**: Apple Color Emoji, Arial Unicode, DejaVu Sans, AppleSDGothicNeo, CJKSymbolsFallback, PingFang, Hiragino Sans GB, Apple Symbols
   - **Linux**: NotoColorEmoji, NotoEmoji, NotoSans, NotoSansCJK, DejaVuSans, LiberationSans
   - **Windows**: Segoe UI Emoji, Segoe UI Symbol, Arial, MS Gothic, MS YaHei
2. **Embedded Noto Emoji** (monochrome, selected as the emoji font when no system emoji font can be loaded)
3. **Main font's glyph**, if the selected emoji font lacks it
4. **The rest of the list, then the embedded Noto Emoji**, each file read once and only when a search reaches it
5. **Main font's missing-glyph box** when no font has the character

**For CJK Characters** (Chinese, Japanese, Korean):

1. **System CJK fonts** (loads ALL available fonts in priority order for comprehensive coverage, trying each until a glyph is found):
   - **macOS**: Arial Unicode, PingFang, Hiragino Sans GB, AppleSDGothicNeo, Hiragino Kaku Gothic ProN, CJKSymbolsFallback, STHeiti Medium, AppleMyungjo, STSong
   - **Linux**: NotoSansCJK, DejaVuSans, LiberationSans
   - **Windows**: MS Gothic, MS YaHei, Malgun Gothic, Arial
2. **Selected emoji font** (the first loadable system emoji font, or the embedded Noto Emoji when no system emoji font is found; additional fallback when the CJK fonts lack the glyph)
3. **Main font's glyph**, then the rest of the emoji font list, then the main font's missing-glyph box

Other characters that the main font lacks (symbols, Braille, check marks) are searched the same way as emoji.

**Combining marks** are drawn over their letter. A letter the main font has takes only the marks the main font has. A letter from a fallback font takes each mark from that font, else from the main font, and a mark neither has is left out. No font is loaded for a mark. A mark with a left bearing of 0 or more is drawn from the cell's left edge, one with a negative bearing from the end of the letter.

### Behavior Summary

| Character Type | Primary Font | Complete Order |
|----------------|--------------|----------------|
| Regular text | Main font (JetBrains Mono or custom) | Main font |
| Emoji and symbols the main font lacks | Selected emoji font | Selected emoji font, main font, rest of the emoji list, embedded Noto Emoji, missing-glyph box |
| CJK | System CJK fonts | System CJK fonts (each in order), selected emoji font, main font, rest of the emoji list, embedded Noto Emoji, missing-glyph box |

**Key behaviors**:

- **Font loading**: System fonts are lazy-loaded only when needed (first emoji/CJK character encountered)
- **Comprehensive fallback**: The library tries multiple font sources in sequence to maximize glyph coverage
- **CJK character caching**: The library caches which system CJK font has each character for performance optimization
- **Emoji shaping**: On a line with a flag (regional indicators), a skin tone or a joined (ZWJ) emoji, each run of adjacent emoji cells is shaped with the emoji font; every other cell, and all other text, renders character by character. A sequence the emoji font lacks is drawn as its first character (a flag it lacks keeps both letters)
- **No system fonts needed**: Works out-of-the-box with embedded fonts (JetBrains Mono + Noto Emoji)

## Installation Options (Optional)

Installation is **optional** since the embedded fonts work great. Only install additional system fonts if you need:

- Color emoji rendering (embedded emoji are monochrome)
- Extensive CJK character coverage
- A custom monospace font for your screenshots

### Option 1: Install System Fonts (Recommended for Emoji/CJK)

Install fonts on Linux for better emoji and CJK character support:

#### Linux (Debian/Ubuntu)

```bash
# For emoji support
sudo apt install fonts-noto-color-emoji

# For CJK support
sudo apt install fonts-noto-cjk

# Or install DejaVu fonts (good general coverage)
sudo apt install fonts-dejavu-core
```

#### Linux (Fedora/RHEL)

```bash
# For emoji support
sudo dnf install google-noto-emoji-color-fonts

# For CJK support
sudo dnf install google-noto-sans-cjk-fonts

# Or DejaVu fonts
sudo dnf install dejavu-sans-mono-fonts
```

#### Linux (Arch)

```bash
# For emoji support
sudo pacman -S noto-fonts-emoji

# For CJK support
sudo pacman -S noto-fonts-cjk

# Or DejaVu fonts
sudo pacman -S ttf-dejavu
```

#### macOS

System fonts (Apple Color Emoji, Arial Unicode, etc.) are pre-installed. No action needed for emoji/CJK support.

#### Windows

System fonts (Segoe UI Emoji, MS Gothic, etc.) are pre-installed. No action needed for emoji/CJK support.

### Option 2: Download Font with Helper Script (Legacy)

> **Note**: This script is **no longer necessary** since JetBrains Mono is now embedded. It is kept for users who specifically want the Hack font.

The script downloads Hack font (MIT licensed) to your user fonts directory:

```bash
./scripts/install_font.sh
```

This downloads and installs Hack font to `~/.local/share/fonts/` and updates the font cache. You can then use it with:

```python
term.screenshot_to_file("output.png", font_path="~/.local/share/fonts/Hack-Regular.ttf")
```

### Option 3: Specify a Custom Font

You can use any TTF/OTF monospace font by specifying its path. When you provide a custom font, it replaces JetBrains Mono as the main font, but emoji/CJK fallback still works:

```python
# Use a custom font (replaces JetBrains Mono)
term.screenshot_to_file("output.png", font_path="/path/to/your/font.ttf")

# Use embedded defaults (JetBrains Mono + Noto Emoji)
term.screenshot_to_file("output.png")  # No font_path needed!
```

**Note**: Custom fonts are used for the main text, but emoji and CJK characters will still fall back to system fonts or the embedded Noto Emoji font as needed.

### Option 4: Download Fonts Manually

Download any monospace font you prefer:

- **Hack**: <https://github.com/source-foundry/Hack> (MIT License)
- **Inconsolata**: <https://fonts.google.com/specimen/Inconsolata> (OFL)
- **JetBrains Mono**: <https://www.jetbrains.com/lp/mono/> (OFL)
- **Fira Code**: <https://github.com/tonsky/FiraCode> (OFL)

Then place the `.ttf` file somewhere accessible and specify its path:

```python
term.screenshot_to_file("output.png", font_path="/path/to/downloaded/font.ttf")
```

## Docker/Container Environments

**No setup required.** The embedded fonts (JetBrains Mono + Noto Emoji) work in Docker containers out-of-the-box without any external dependencies.

For better color emoji and extended CJK support in containers, optionally install system fonts:

```dockerfile
# Optional: Add color emoji and CJK fonts for enhanced character coverage
RUN apt-get update && \
    apt-get install -y \
        fonts-noto-color-emoji \
        fonts-noto-cjk && \
    rm -rf /var/lib/apt/lists/*

# Or minimal approach - just DejaVu for basic coverage
RUN apt-get update && apt-get install -y fonts-dejavu-core && rm -rf /var/lib/apt/lists/*
```

**Benefits of adding system fonts in containers**:

- Color emoji instead of monochrome (Noto Color Emoji vs embedded Noto Emoji)
- More comprehensive CJK character coverage
- The library works perfectly without them since embedded fonts handle all basic needs

## Troubleshooting

### Screenshots work without any font installation

The library includes two embedded fonts (JetBrains Mono + Noto Emoji), so screenshots never depend on system font availability. A missing system font only reduces emoji/CJK coverage, it never breaks the screenshot.

### Emoji appear as monochrome/grayscale instead of color

This is expected behavior when system color emoji fonts are not installed:

- The library first tries to load a system color emoji font (lazy-loaded when first emoji is encountered)
- If no system font is found at any of the searched paths, the embedded Noto Emoji font is used as a final fallback
- The embedded Noto Emoji font provides monochrome (grayscale) emoji rendering
- For color emoji, install system fonts (see [Option 1: Install System Fonts](#option-1-install-system-fonts-recommended-for-emojicjk))

**On macOS/Windows**: System color emoji fonts are pre-installed, so you should see color emoji automatically.

**On Linux**: Install `fonts-noto-color-emoji` for color emoji support. If not installed, you will get monochrome emoji from the embedded font.

### CJK characters appear as boxes

This happens when none of the available fonts have the required glyph. The library tries:

1. ALL available system CJK fonts (lazy-loaded when first CJK character is encountered, tried each in priority order)
2. The selected emoji font (the first loadable system emoji font, or the embedded Noto Emoji when no system emoji font is found)
3. The main font, the rest of the emoji font list and the embedded Noto Emoji; the main font's missing-glyph box if none has it

**To fix this**:

1. **Install system fonts** (see [Option 1: Install System Fonts](#option-1-install-system-fonts-recommended-for-emojicjk) above) - Recommended
2. **Use a comprehensive font** - Specify a font with good CJK coverage via `font_path` (e.g., Arial Unicode MS)
3. **Accept the limitation** - Some obscure CJK characters may not render without proper fonts installed

### Check available fonts

```bash
# Linux - List available monospace fonts
fc-list :mono

# macOS - List system fonts
ls /System/Library/Fonts/

# Check if specific fonts are installed
fc-list | grep -i "noto\|emoji\|cjk"
```

### Font rendering priority

The library uses this priority order for rendering characters:

**Main text (ASCII, Latin, Cyrillic, Greek, box-drawing)**:

1. Custom `font_path` (if specified)
2. Embedded JetBrains Mono (default)

**Emoji characters**:

1. System color emoji fonts (loaded in order: see full list above, first loadable font is selected)
2. Main font glyph
3. The rest of the list, then the embedded Noto Emoji
4. Main font missing-glyph box

**CJK characters**:

1. System CJK fonts (loads ALL available in priority order: see full list above, tries each until a glyph is found)
2. Selected emoji font (the first loadable system emoji font, or the embedded Noto Emoji when no system emoji font is found)
3. Main font glyph, the rest of the emoji list, the embedded Noto Emoji, then the missing-glyph box

**Note**: The main font (custom `font_path` or embedded JetBrains Mono) renders all regular text, but emoji and CJK characters are always routed to the fallback fonts first; the main font's own emoji/CJK glyphs are used when the CJK fonts (for CJK) and the selected emoji font lack them, before the rest of the emoji list is searched. The library caches which system CJK font has each character (character to font index mapping) for performance optimization, avoiding repeated searches through all fonts for the same character.

## Related Documentation

- [README.md](../README.md) - Project overview and features
- [ARCHITECTURE.md](ARCHITECTURE.md) - System architecture and design
- [API_REFERENCE.md](API_REFERENCE.md) - Complete API documentation
- [BUILDING.md](BUILDING.md) - Build instructions and requirements
- [CROSS_PLATFORM.md](CROSS_PLATFORM.md) - Platform-specific considerations
