# Regional Indicator Flag Emoji - Frontend Rendering Limitation

The Next.js web terminal, which the streaming server serves from `web_term/`, counts character widths and groups flag pairs, skin tones, ZWJ sequences and U+FE0F as the server's terminal does (`web-terminal-frontend/lib/unicode-widths.ts`). Whether a group is drawn as one glyph depends on the browser's fonts.

## Table of Contents
- [Technical Background](#technical-background)
  - [What Are Regional Indicator Flags?](#what-are-regional-indicator-flags)
  - [The Terminal Grid Problem](#the-terminal-grid-problem)
  - [What Happens Now](#what-happens-now)
- [Implementation Details](#implementation-details)
- [Related Documentation](#related-documentation)

## Technical Background

### What Are Regional Indicator Flags?

Regional indicator flag emojis are composed of two Unicode codepoints:
- Each codepoint is a Regional Indicator Symbol (U+1F1E6 to U+1F1FF)
- The pair represents a country code (e.g., 🇺🇸 = US = U+1F1FA + U+1F1F8)
- Visually, they should render as a single flag emoji

### The Terminal Grid Problem

Terminals use a fixed character grid where:
- Each cell can hold one character
- Each character has a fixed width (1 or 2 cells for wide chars)

Regional indicator flags would violate this model if each codepoint were stored naively:
1. **Two codepoints**: The flag is made of 2 separate Unicode characters
2. **Width 1 each**: Each regional indicator has width 1 (per `unicode-width` crate)
3. **Should be width 2**: Visually, they should render as a single wide (2-cell) emoji

The backend resolves this by combining the pair into one cell (see [What Happens Now](#what-happens-now) below).

```mermaid
graph TD
    Input[Input: 🇺🇸 Flag Emoji]
    Parser[VTE Parser]
    Char1[U+1F1FA Regional Indicator U]
    Char2[U+1F1F8 Regional Indicator S]
    Cell1[Grid Cell: Width=2, second indicator as combining char]
    Spacer[Spacer Cell: Width=1]
    Display[Web Terminal: Single Flag Emoji]

    Input --> Parser
    Parser --> Char1
    Parser --> Char2
    Char1 --> Cell1
    Char2 --> Cell1
    Cell1 --> Spacer
    Cell1 --> Display

    class Input external
    class Parser info
    class Char1,Char2 active
    class Cell1,Spacer neutral
    class Display success

    classDef external fill:#4a148c,stroke:#9c27b0,stroke-width:2px,color:#ffffff
    classDef info fill:#0d47a1,stroke:#2196f3,stroke-width:2px,color:#ffffff
    classDef active fill:#1b5e20,stroke:#4caf50,stroke-width:2px,color:#ffffff
    classDef neutral fill:#37474f,stroke:#78909c,stroke-width:2px,color:#ffffff
    classDef success fill:#2e7d32,stroke:#66bb6a,stroke-width:2px,color:#ffffff
```

### What Happens Now

**Backend (Rust):**

The backend correctly handles regional indicator flag emoji as grapheme clusters:
- Receives the flag emoji (e.g., "🇺🇸")
- Detects regional indicator pairs (two consecutive regional indicators)
- Stores both regional indicators in a **single cell** (first as base char, second in combining vector)
- Calculates width 2 for the combined flag emoji
- Creates a spacer cell for the second position
- Works correctly with all flag emoji (🇺🇸, 🇬🇧, 🇯🇵, etc.)

## Implementation Details

### Backend Implementation

**Grapheme Cluster Utilities:**

The Rust backend includes a dedicated `grapheme` module (`crates/par-term-emu-core/src/grapheme.rs`) with utility functions for detecting and handling various Unicode grapheme cluster components:

- `is_regional_indicator(c)` - Detects regional indicator symbols (U+1F1E6-U+1F1FF)
- `is_variation_selector(c)` - Detects variation selectors (U+FE0E, U+FE0F)
- `is_zwj(c)` - Detects Zero Width Joiner (U+200D)
- `is_skin_tone_modifier(c)` - Detects skin tone modifiers (U+1F3FB-U+1F3FF)
- `is_combining_mark(c)` - Detects combining diacritical marks
- `is_wide_grapheme(grapheme)` - Determines if a grapheme cluster should occupy 2 cells

**Unicode Width Calculation:**

The backend uses the `unicode-width` crate (v0.2.2) to calculate individual character widths via the `unicode_width_config` module:

```rust
// From crates/par-term-emu-core/src/unicode_width_config.rs
use unicode_width::UnicodeWidthChar;
```

**Combining Character Handling:**

The terminal writer (`crates/par-term-emu-core/src/terminal/write.rs`) detects combining characters and adds them to the previous cell:

```rust
// Variation selectors, ZWJ, skin tone modifiers, and combining marks
// are added to the previous cell instead of creating a new cell
if grapheme::is_variation_selector(c)
    || grapheme::is_zwj(c)
    || grapheme::is_skin_tone_modifier(c)
    || grapheme::is_combining_mark(c)
{
    // Add to previous cell's combining character list
    // and recalculate width if needed
}
```

**Regional Indicator Pair Handling:**

The terminal writer correctly handles regional indicator pairs:

```rust
// Regional indicators are detected and combined into single cells
if grapheme::is_regional_indicator(c) {
    // Check if previous cell is also a regional indicator
    // If so, combine them into a single width-2 cell
    // with the second indicator in the combining vector
}
```

**Shaped Row Detection:**

The screenshot renderer shapes a row that has a cell only the shaper draws right:

```rust
// From crates/par-term-emu-core/src/screenshot/renderer.rs
fn row_needs_shaping(grid: &Grid, row: usize) -> bool {
    // scans the cells (and their combining chars) for a regional indicator,
    // or an emoji with combining characters (a skin tone or a ZWJ sequence),
    // avoiding a per-row String allocation
}
```

**Shaped Row Rendering:**

On such a row, each run of adjacent emoji cells is shaped with the emoji font through the swash text shaper (`crates/par-term-emu-core/src/screenshot/shaper.rs`), so a flag, a skin-tone emoji or a ZWJ sequence the font has renders as one picture:

- `Renderer::render_placed` routes the row to `render_flag_row` when the `TextShaper` is available and `row_needs_shaping` is true; all other rows use normal cell rendering
- `render_flag_row` draws every other cell character by character, and `render_emoji_run` passes a run's text to `TextShaper::shape_line`
- A cell draws its first glyph and the glyphs the font attaches to it (both halves of a couple); a sequence the font lacks shows its first character, and a flag it lacks keeps both letters
- Backgrounds and text decorations are drawn from the grid cells; the shaped pass only replaces the glyph painting

### Frontend Implementation

**Next.js Web Terminal:**

Located in `web-terminal-frontend/components/Terminal.tsx`:
- xterm.js version: 6.0.0
- Addons: fit, web-links, WebGL (loaded when available), Unicode11, `@xterm/addon-image`
- Own width provider active (`lib/unicode-widths.ts`), with the Unicode11 addon as fallback
- React-based implementation with TypeScript
- `@xterm/addon-unicode-graphemes` is not used: it is experimental upstream, and activating `15-graphemes` would replace the width provider that counts as the server does

## Related Documentation

- [ARCHITECTURE.md](ARCHITECTURE.md) - Overall system architecture
- [VT_SEQUENCES.md](VT_SEQUENCES.md) - Supported VT sequences
- [xterm.js Issue #3304](https://github.com/xtermjs/xterm.js/issues/3304) - Grapheme cluster support request

---

**Last Updated**: 2026-12-31
**xterm.js Version**: 6.0.0
**unicode-width Crate**: 0.2.2
**Status**: Handled in the Next.js client by its own width provider
