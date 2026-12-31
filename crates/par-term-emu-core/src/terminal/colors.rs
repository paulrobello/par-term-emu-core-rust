//! Terminal color configuration and management
//!
//! Handles terminal color settings including:
//! - ANSI palette (16 colors)
//! - Default foreground/background colors
//! - Cursor color
//! - Selection colors
//! - Link colors
//! - Bold text colors
//! - Color mode flags

use crate::cell::Cell;
use crate::color::{Color, NamedColor};
use crate::terminal::Terminal;

/// A cell's display colors as every palette-aware readback reports them —
/// the FFI `SharedCell`, the Python snapshot and the Python per-cell getters
/// (ARC-101). Produced by [`Terminal::resolve_cell_colors`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedCellColors {
    /// Foreground RGB
    pub fg: (u8, u8, u8),
    /// Background RGB
    pub bg: (u8, u8, u8),
    /// The cell's foreground is the terminal default (OSC 10)
    pub default_fg: bool,
    /// The cell's background is the terminal default (OSC 11)
    pub default_bg: bool,
}

impl Terminal {
    /// Get default ANSI color palette
    pub(super) fn default_ansi_palette() -> [Color; 16] {
        [
            // Standard colors (0-7)
            Color::Rgb(0x00, 0x00, 0x00), // 0: Black
            Color::Rgb(0xB4, 0x3C, 0x2A), // 1: Red
            Color::Rgb(0x00, 0x81, 0x5B), // 2: Green
            Color::Rgb(0xCF, 0xA5, 0x18), // 3: Yellow
            Color::Rgb(0x30, 0x65, 0xB8), // 4: Blue
            Color::Rgb(0x88, 0x18, 0xA3), // 5: Magenta
            Color::Rgb(0x00, 0x93, 0x99), // 6: Cyan
            Color::Rgb(0xE5, 0xE5, 0xE5), // 7: White
            // Bright colors (8-15)
            Color::Rgb(0x68, 0x73, 0x78), // 8: Bright Black
            Color::Rgb(0xFF, 0x61, 0x48), // 9: Bright Red
            Color::Rgb(0x00, 0xC9, 0x84), // 10: Bright Green
            Color::Rgb(0xFF, 0xC5, 0x31), // 11: Bright Yellow
            Color::Rgb(0x4F, 0x9C, 0xFE), // 12: Bright Blue
            Color::Rgb(0xC5, 0x4F, 0xFF), // 13: Bright Magenta
            Color::Rgb(0x00, 0xCC, 0xCC), // 14: Bright Cyan
            Color::Rgb(0xFF, 0xFF, 0xFF), // 15: Bright White
        ]
    }

    /// Get default foreground color (OSC 10)
    pub fn default_fg(&self) -> Color {
        self.theme.default_fg
    }

    /// Set default foreground color (OSC 10)
    pub fn set_default_fg(&mut self, color: Color) {
        self.change_defaults(|term| {
            term.theme.default_fg = color;
            term.theme.configured_fg = Some(color);
            term.theme.program_dynamic[0] = false;
        });
    }

    /// Get default background color (OSC 11)
    pub fn default_bg(&self) -> Color {
        self.theme.default_bg
    }

    /// Set default background color (OSC 11)
    pub fn set_default_bg(&mut self, color: Color) {
        self.change_defaults(|term| {
            term.theme.default_bg = color;
            term.theme.configured_bg = Some(color);
            term.theme.program_dynamic[1] = false;
        });
    }

    /// Take the host's default colours, leaving a colour the program set
    /// (OSC 10, 11) in force; OSC 110 and 111 then restore these.
    pub fn set_host_default_colors(&mut self, fg: Option<Color>, bg: Option<Color>) {
        self.change_defaults(|term| {
            let theme = &mut term.theme;
            if let Some(color) = fg {
                if !theme.program_dynamic[0] {
                    theme.default_fg = color;
                }
                theme.configured_fg = Some(color);
            }
            if let Some(color) = bg {
                if !theme.program_dynamic[1] {
                    theme.default_bg = color;
                }
                theme.configured_bg = Some(color);
            }
        });
    }

    /// Run `change`, which may replace the default colours, and move every
    /// pen (live and saved) that holds an old default by value to the new
    /// one. Cells already written keep what they hold.
    pub(crate) fn change_defaults(&mut self, change: impl FnOnce(&mut Self)) {
        let (old_fg, old_bg) = (self.theme.pen_fg(), self.theme.pen_bg());
        change(self);
        let (new_fg, new_bg) = (self.theme.pen_fg(), self.theme.pen_bg());
        // A marker follows by itself, and SGR 37 and 40 share it.
        let follow = |held: &mut Color, old: Color, new: Color| {
            if *held == old && !matches!(old, Color::Named(_)) {
                *held = new;
            }
        };
        follow(&mut self.attrs.fg, old_fg, new_fg);
        follow(&mut self.attrs.bg, old_bg, new_bg);
        for saved in &mut self.saved_state {
            follow(&mut saved.saved_fg, old_fg, new_fg);
            follow(&mut saved.saved_bg, old_bg, new_bg);
        }
    }

    /// The OSC 4, 10, 11 and 12 sequences for the colours a program set:
    /// what a screen restore leaves out. A colour a program set is included
    /// also when it equals the host's. Empty when there are none, so a host
    /// theme is never sent as a program's colour.
    pub fn program_color_sequences(&self) -> String {
        let theme = &self.theme;
        color_sequences(
            &theme.program_palette,
            [theme.default_fg, theme.default_bg, theme.cursor_color],
            theme.program_dynamic,
        )
    }

    /// The title and palette stacks (XTWINOPS 22, XTPUSHCOLORS) as the
    /// sequences that build them again on a terminal just reset, oldest
    /// first; empty when both stacks are. It leaves the last pushed title as
    /// the title and the program colours reset, so the caller applies the
    /// current title, also an empty one, and
    /// [`Self::program_color_sequences`] next.
    pub fn saved_state_sequences(&self) -> String {
        const RESET: &str = "\x1b]104\x07\x1b]110\x07\x1b]111\x07\x1b]112\x07";
        let mut out = String::new();
        for title in &self.title_state.title_stack {
            out += &format!("\x1b]2;{title}\x07\x1b[22t");
        }
        for saved in &self.theme.palette_stack {
            out += RESET;
            out += &color_sequences(
                &saved.program_palette,
                [saved.default_fg, saved.default_bg, saved.cursor_color],
                saved.program_dynamic,
            );
            out += "\x1b[#P";
        }
        if !self.theme.palette_stack.is_empty() {
            out += RESET;
        }
        out
    }

    /// The palette entries a program set with OSC 4, by index.
    pub fn program_palette(&self) -> &std::collections::BTreeMap<u8, (u8, u8, u8)> {
        &self.theme.program_palette
    }

    /// Get cursor color (OSC 12)
    pub fn cursor_color(&self) -> Color {
        self.theme.cursor_color
    }

    /// Set cursor color (OSC 12)
    pub fn set_cursor_color(&mut self, color: Color) {
        self.theme.cursor_color = color;
        self.theme.configured_cursor = Some(color);
        self.theme.program_dynamic[2] = false;
    }

    /// Take the host's cursor colour, leaving a colour the program set
    /// (OSC 12) in force; OSC 112 then restores this one.
    pub fn set_host_cursor_color(&mut self, color: Color) {
        let theme = &mut self.theme;
        if !theme.program_dynamic[2] {
            theme.cursor_color = color;
        }
        theme.configured_cursor = Some(color);
    }

    /// Get link/hyperlink color
    pub fn link_color(&self) -> Color {
        self.theme.link_color
    }

    /// Set link/hyperlink color
    pub fn set_link_color(&mut self, color: Color) {
        self.theme.link_color = color;
    }

    /// Get bold text custom color
    pub fn bold_color(&self) -> Color {
        self.theme.bold_color
    }

    /// Set bold text custom color
    pub fn set_bold_color(&mut self, color: Color) {
        self.theme.bold_color = color;
    }

    /// Get cursor guide color
    pub fn cursor_guide_color(&self) -> Color {
        self.theme.cursor_guide_color
    }

    /// Set cursor guide color
    pub fn set_cursor_guide_color(&mut self, color: Color) {
        self.theme.cursor_guide_color = color;
    }

    /// Get badge color
    pub fn badge_color(&self) -> Color {
        self.theme.badge_color
    }

    /// Set badge color
    pub fn set_badge_color(&mut self, color: Color) {
        self.theme.badge_color = color;
    }

    /// Get match/search highlight color
    pub fn match_color(&self) -> Color {
        self.theme.match_color
    }

    /// Set match/search highlight color
    pub fn set_match_color(&mut self, color: Color) {
        self.theme.match_color = color;
    }

    /// Get selection background color
    pub fn selection_bg_color(&self) -> Color {
        self.theme.selection_bg_color
    }

    /// Set selection background color
    pub fn set_selection_bg_color(&mut self, color: Color) {
        self.theme.selection_bg_color = color;
    }

    /// Get selection foreground/text color
    pub fn selection_fg_color(&self) -> Color {
        self.theme.selection_fg_color
    }

    /// Set selection foreground/text color
    pub fn set_selection_fg_color(&mut self, color: Color) {
        self.theme.selection_fg_color = color;
    }

    /// Get whether to use custom bold color
    pub fn use_bold_color(&self) -> bool {
        self.theme.use_bold_color
    }

    /// Set whether to use custom bold color
    pub fn set_use_bold_color(&mut self, use_bold: bool) {
        self.theme.use_bold_color = use_bold;
    }

    /// Get whether to use custom underline color
    pub fn use_underline_color(&self) -> bool {
        self.theme.use_underline_color
    }

    /// Set whether to use custom underline color
    pub fn set_use_underline_color(&mut self, use_underline: bool) {
        self.theme.use_underline_color = use_underline;
    }

    /// Get whether to show cursor guide
    pub fn use_cursor_guide(&self) -> bool {
        self.theme.use_cursor_guide
    }

    /// Set whether to show cursor guide
    pub fn set_use_cursor_guide(&mut self, use_guide: bool) {
        self.theme.use_cursor_guide = use_guide;
    }

    /// Get whether to use custom selected text color
    pub fn use_selected_text_color(&self) -> bool {
        self.theme.use_selected_text_color
    }

    /// Set whether to use custom selected text color
    pub fn set_use_selected_text_color(&mut self, use_selected: bool) {
        self.theme.use_selected_text_color = use_selected;
    }

    /// Get whether smart cursor color is enabled
    pub fn smart_cursor_color(&self) -> bool {
        self.theme.smart_cursor_color
    }

    /// Set whether smart cursor color is enabled
    pub fn set_smart_cursor_color(&mut self, smart_cursor: bool) {
        self.theme.smart_cursor_color = smart_cursor;
    }

    /// The colours the host configured, as RGB: the default foreground, the
    /// default background and the 16 palette entries, with the built-in
    /// colour for one it did not configure. `None` when it configured none of
    /// them. What a program set (OSC 4, 10, 11) is not among them.
    #[allow(clippy::type_complexity)]
    pub fn configured_colors(&self) -> Option<((u8, u8, u8), (u8, u8, u8), [(u8, u8, u8); 16])> {
        let theme = &self.theme;
        if theme.configured_fg.is_none()
            && theme.configured_bg.is_none()
            && theme.configured_palette == Self::default_ansi_palette()
        {
            return None;
        }
        let fg = theme
            .configured_fg
            .unwrap_or(Color::Named(NamedColor::White));
        let bg = theme
            .configured_bg
            .unwrap_or(Color::Named(NamedColor::Black));
        Some((
            fg.to_rgb(),
            bg.to_rgb(),
            theme.configured_palette.map(|color| color.to_rgb()),
        ))
    }

    /// Set ANSI palette color (0-15)
    ///
    /// # Arguments
    /// * `index` - Palette index (0-15)
    /// * `color` - RGB color
    ///
    /// # Returns
    /// Ok(()) if index is valid, Err if index >= 16
    pub fn set_ansi_palette_color(&mut self, index: usize, color: Color) -> Result<(), String> {
        if index >= 16 {
            return Err(format!("Invalid palette index: {} (must be 0-15)", index));
        }
        self.theme.ansi_palette[index] = color;
        self.theme.configured_palette[index] = color;
        // The live entry is the host's now.
        self.theme.program_palette.remove(&(index as u8));
        Ok(())
    }

    /// Set the faint/dim text alpha multiplier, clamped to 0.0-1.0. NaN keeps
    /// the current value.
    pub fn set_faint_text_alpha(&mut self, alpha: f32) {
        if !alpha.is_nan() {
            self.theme.faint_text_alpha = alpha.clamp(0.0, 1.0);
        }
    }

    /// Get the faint/dim text alpha multiplier
    pub fn faint_text_alpha(&self) -> f32 {
        self.theme.faint_text_alpha
    }

    /// Get current ANSI palette (0-15)
    pub fn get_ansi_palette(&self) -> &[Color; 16] {
        &self.theme.ansi_palette
    }

    /// Resolve a cell color to RGB through the live ANSI palette.
    ///
    /// The 16 base slots (`Named`, and `Indexed` 0-15) follow the palette as
    /// set by OSC 4 / `set_ansi_palette_color`; the 256-color cube,
    /// grayscale ramp, and `Rgb` resolve through the fixed tables of
    /// [`Color::to_rgb`]. This is the single resolver shared by every
    /// palette-aware readback (ARC-101).
    pub fn resolve_color(&self, color: &Color) -> (u8, u8, u8) {
        let palette = &self.theme.ansi_palette;
        match *color {
            Color::Named(named) => palette[named as usize].to_rgb(),
            Color::Indexed(idx) if (idx as usize) < palette.len() => palette[idx as usize].to_rgb(),
            _ => color.to_rgb(),
        }
    }

    /// Resolve a cell's foreground and background for display (ARC-101).
    ///
    /// - A **default** color is recognized by value: one equal to what an
    ///   unstyled cell carries (`Named(White)` fg / `Named(Black)` bg, as
    ///   `Cell::default()` and the erase paths write) or to the *current*
    ///   OSC 10 / OSC 11 value. It resolves through that default, and the
    ///   matching `default_fg`/`default_bg` flag is set. An explicit SGR 37
    ///   or 40 (or `38;5;7` / `48;5;0`) is indistinguishable from the
    ///   default and follows it too. SGR 0/39/49 store that same marker
    ///   while the default is the host's own, so those cells follow a later
    ///   change. Under a program's OSC 10/11 they store its value: such a
    ///   cell keeps that color and is not flagged once the default moves
    ///   again.
    /// - Bold brightening (on by default) then maps a bold `Named` 0-7
    ///   foreground to its bright 8-15 slot, after default substitution, so
    ///   bold default text is bright white on the default theme.
    /// - Everything resolves through [`Terminal::resolve_color`] (the live
    ///   ANSI palette for the 16 base slots).
    ///
    /// Reverse video, dim and hidden are not applied: they stay attribute
    /// flags for the renderer.
    pub fn resolve_cell_colors(&self, cell: &Cell) -> ResolvedCellColors {
        let theme = &self.theme;
        let cell_fg = cell.fg();
        let cell_bg = cell.bg();
        let default_fg = cell_fg == Color::Named(NamedColor::White) || cell_fg == theme.default_fg;
        let default_bg = cell_bg == Color::Named(NamedColor::Black) || cell_bg == theme.default_bg;

        let mut fg = if default_fg {
            theme.default_fg
        } else {
            cell_fg
        };
        if self.bold_brightening() && cell.flags.bold() {
            if let Color::Named(named) = fg {
                if (named as u8) < 8 {
                    fg = Color::Named(NamedColor::from_u8(named as u8 + 8));
                }
            }
        }
        let bg = if default_bg {
            theme.default_bg
        } else {
            cell_bg
        };

        ResolvedCellColors {
            fg: self.resolve_color(&fg),
            bg: self.resolve_color(&bg),
            default_fg,
            default_bg,
        }
    }

    /// Get current cursor color
    pub fn get_cursor_color(&self) -> Color {
        self.theme.cursor_color
    }

    /// Get current link/hyperlink color
    pub fn get_link_color(&self) -> Color {
        self.theme.link_color
    }

    /// Get current selection background color
    pub fn get_selection_bg_color(&self) -> Color {
        self.theme.selection_bg_color
    }

    /// Get current selection foreground/text color
    pub fn get_selection_fg_color(&self) -> Color {
        self.theme.selection_fg_color
    }

    /// Convert RGB to HSV
    pub fn rgb_to_hsv_color(&self, r: u8, g: u8, b: u8) -> crate::terminal::screen::ColorHSV {
        crate::terminal::screen::rgb_to_hsv(r, g, b)
    }

    /// Convert HSV to RGB
    pub fn hsv_to_rgb_color(&self, hsv: crate::terminal::screen::ColorHSV) -> (u8, u8, u8) {
        crate::terminal::screen::hsv_to_rgb(hsv)
    }

    /// Convert RGB to HSL
    pub fn rgb_to_hsl_color(&self, r: u8, g: u8, b: u8) -> crate::terminal::screen::ColorHSL {
        crate::terminal::screen::rgb_to_hsl(r, g, b)
    }

    /// Convert HSL to RGB
    pub fn hsl_to_rgb_color(&self, hsl: crate::terminal::screen::ColorHSL) -> (u8, u8, u8) {
        crate::terminal::screen::hsl_to_rgb(hsl)
    }

    /// Generate color palette
    pub fn generate_color_palette(
        &self,
        r: u8,
        g: u8,
        b: u8,
        mode: crate::terminal::screen::ThemeMode,
    ) -> crate::terminal::screen::ColorPalette {
        self.generate_theme(Color::Rgb(r, g, b), mode)
    }

    /// Calculate color distance
    pub fn color_distance(&self, r1: u8, g1: u8, b1: u8, r2: u8, g2: u8, b2: u8) -> f32 {
        let dr = r1 as f32 - r2 as f32;
        let dg = g1 as f32 - g2 as f32;
        let db = b1 as f32 - b2 as f32;
        (dr * dr + dg * dg + db * db).sqrt()
    }

    // === Feature 8: Advanced Color Operations ===

    /// Generate a color theme from a base color
    pub fn generate_theme(
        &self,
        base: Color,
        mode: crate::terminal::screen::ThemeMode,
    ) -> crate::terminal::screen::ColorPalette {
        let (r, g, b) = base.to_rgb();
        let hsv = crate::terminal::rgb_to_hsv(r, g, b);
        let mut colors = Vec::new();

        match mode {
            crate::terminal::screen::ThemeMode::Complementary => {
                let comp_h = (hsv.h + 180.0) % 360.0;
                colors.push(crate::terminal::hsv_to_rgb(
                    crate::terminal::screen::ColorHSV {
                        h: comp_h,
                        s: hsv.s,
                        v: hsv.v,
                    },
                ));
            }
            crate::terminal::screen::ThemeMode::Analogous => {
                for angle in &[-30.0, 30.0] {
                    let h = (hsv.h + angle + 360.0) % 360.0;
                    colors.push(crate::terminal::hsv_to_rgb(
                        crate::terminal::screen::ColorHSV {
                            h,
                            s: hsv.s,
                            v: hsv.v,
                        },
                    ));
                }
            }
            crate::terminal::screen::ThemeMode::Triadic => {
                for angle in &[120.0, 240.0] {
                    let h = (hsv.h + angle) % 360.0;
                    colors.push(crate::terminal::hsv_to_rgb(
                        crate::terminal::screen::ColorHSV {
                            h,
                            s: hsv.s,
                            v: hsv.v,
                        },
                    ));
                }
            }
            crate::terminal::screen::ThemeMode::Tetradic => {
                for angle in &[90.0, 180.0, 270.0] {
                    let h = (hsv.h + angle) % 360.0;
                    colors.push(crate::terminal::hsv_to_rgb(
                        crate::terminal::screen::ColorHSV {
                            h,
                            s: hsv.s,
                            v: hsv.v,
                        },
                    ));
                }
            }
            crate::terminal::screen::ThemeMode::SplitComplementary => {
                for angle in &[150.0, 210.0] {
                    let h = (hsv.h + angle) % 360.0;
                    colors.push(crate::terminal::hsv_to_rgb(
                        crate::terminal::screen::ColorHSV {
                            h,
                            s: hsv.s,
                            v: hsv.v,
                        },
                    ));
                }
            }
            crate::terminal::screen::ThemeMode::Monochromatic => {
                for v_offset in &[-0.2, 0.2, -0.4, 0.4] {
                    let v = (hsv.v + v_offset).clamp(0.0, 1.0);
                    colors.push(crate::terminal::hsv_to_rgb(
                        crate::terminal::screen::ColorHSV {
                            h: hsv.h,
                            s: hsv.s,
                            v,
                        },
                    ));
                }
            }
        }

        crate::terminal::screen::ColorPalette {
            base: (r, g, b),
            colors,
            mode,
        }
    }
}

/// OSC 4 for every entry of `palette`, then OSC 10, 11 and 12 for each of the
/// `dynamic` colours a program set.
fn color_sequences(
    palette: &std::collections::BTreeMap<u8, (u8, u8, u8)>,
    dynamic: [Color; 3],
    program_set: [bool; 3],
) -> String {
    let mut out = String::new();
    for (index, (r, g, b)) in palette {
        out += &format!("\x1b]4;{index};#{r:02x}{g:02x}{b:02x}\x07");
    }
    for ((code, color), set) in (10..).zip(dynamic).zip(program_set) {
        if set {
            let (r, g, b) = color.to_rgb();
            out += &format!("\x1b]{code};#{r:02x}{g:02x}{b:02x}\x07");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_test_terminal() -> Terminal {
        Terminal::new(80, 24)
    }

    #[test]
    fn host_default_colors_keep_a_programs_own() {
        let mut term = Terminal::new(10, 2);
        term.process(b"\x1b]11;#300000\x07");
        let (fg, bg) = (Color::Rgb(1, 2, 3), Color::Rgb(4, 5, 6));
        term.set_host_default_colors(Some(fg), Some(bg));
        assert_eq!(term.default_fg(), fg);
        assert_eq!(term.default_bg(), Color::Rgb(0x30, 0, 0));
        term.process(b"\x1b]111\x07");
        assert_eq!(term.default_bg(), bg);
    }

    #[test]
    fn test_default_ansi_palette() {
        let palette = Terminal::default_ansi_palette();

        // Test standard colors (0-7)
        assert_eq!(palette[0], Color::Rgb(0x00, 0x00, 0x00)); // Black
        assert_eq!(palette[1], Color::Rgb(0xB4, 0x3C, 0x2A)); // Red
        assert_eq!(palette[2], Color::Rgb(0x00, 0x81, 0x5B)); // Green
        assert_eq!(palette[3], Color::Rgb(0xCF, 0xA5, 0x18)); // Yellow
        assert_eq!(palette[4], Color::Rgb(0x30, 0x65, 0xB8)); // Blue
        assert_eq!(palette[5], Color::Rgb(0x88, 0x18, 0xA3)); // Magenta
        assert_eq!(palette[6], Color::Rgb(0x00, 0x93, 0x99)); // Cyan
        assert_eq!(palette[7], Color::Rgb(0xE5, 0xE5, 0xE5)); // White

        // Test bright colors (8-15)
        assert_eq!(palette[8], Color::Rgb(0x68, 0x73, 0x78)); // Bright Black
        assert_eq!(palette[9], Color::Rgb(0xFF, 0x61, 0x48)); // Bright Red
        assert_eq!(palette[10], Color::Rgb(0x00, 0xC9, 0x84)); // Bright Green
        assert_eq!(palette[11], Color::Rgb(0xFF, 0xC5, 0x31)); // Bright Yellow
        assert_eq!(palette[12], Color::Rgb(0x4F, 0x9C, 0xFE)); // Bright Blue
        assert_eq!(palette[13], Color::Rgb(0xC5, 0x4F, 0xFF)); // Bright Magenta
        assert_eq!(palette[14], Color::Rgb(0x00, 0xCC, 0xCC)); // Bright Cyan
        assert_eq!(palette[15], Color::Rgb(0xFF, 0xFF, 0xFF)); // Bright White
    }

    #[test]
    fn test_default_fg_get_set() {
        let mut term = create_test_terminal();
        let original = term.default_fg();

        let new_color = Color::Rgb(255, 100, 50);
        term.set_default_fg(new_color);

        assert_eq!(term.default_fg(), new_color);
        assert_ne!(term.default_fg(), original);
    }

    #[test]
    fn test_default_bg_get_set() {
        let mut term = create_test_terminal();
        let original = term.default_bg();

        let new_color = Color::Rgb(10, 20, 30);
        term.set_default_bg(new_color);

        assert_eq!(term.default_bg(), new_color);
        assert_ne!(term.default_bg(), original);
    }

    #[test]
    fn test_cursor_color_get_set() {
        let mut term = create_test_terminal();
        let original = term.cursor_color();

        let new_color = Color::Rgb(128, 200, 255);
        term.set_cursor_color(new_color);

        assert_eq!(term.cursor_color(), new_color);
        assert_ne!(term.cursor_color(), original);
    }

    #[test]
    fn test_link_color_get_set() {
        let mut term = create_test_terminal();
        let original = term.link_color();

        let new_color = Color::Rgb(0, 0, 255);
        term.set_link_color(new_color);

        assert_eq!(term.link_color(), new_color);
        assert_ne!(term.link_color(), original);
    }

    #[test]
    fn test_bold_color_get_set() {
        let mut term = create_test_terminal();
        let original = term.bold_color();

        let new_color = Color::Rgb(255, 255, 0);
        term.set_bold_color(new_color);

        assert_eq!(term.bold_color(), new_color);
        assert_ne!(term.bold_color(), original);
    }

    #[test]
    fn test_cursor_guide_color_get_set() {
        let mut term = create_test_terminal();
        let original = term.cursor_guide_color();

        let new_color = Color::Rgb(100, 100, 100);
        term.set_cursor_guide_color(new_color);

        assert_eq!(term.cursor_guide_color(), new_color);
        assert_ne!(term.cursor_guide_color(), original);
    }

    #[test]
    fn test_badge_color_get_set() {
        let mut term = create_test_terminal();
        let original = term.badge_color();

        let new_color = Color::Rgb(200, 50, 50);
        term.set_badge_color(new_color);

        assert_eq!(term.badge_color(), new_color);
        assert_ne!(term.badge_color(), original);
    }

    #[test]
    fn test_match_color_get_set() {
        let mut term = create_test_terminal();
        let original = term.match_color();

        let new_color = Color::Rgb(255, 255, 100);
        term.set_match_color(new_color);

        assert_eq!(term.match_color(), new_color);
        assert_ne!(term.match_color(), original);
    }

    #[test]
    fn test_selection_bg_color_get_set() {
        let mut term = create_test_terminal();
        let original = term.selection_bg_color();

        let new_color = Color::Rgb(64, 64, 128);
        term.set_selection_bg_color(new_color);

        assert_eq!(term.selection_bg_color(), new_color);
        assert_ne!(term.selection_bg_color(), original);
    }

    #[test]
    fn test_selection_fg_color_get_set() {
        let mut term = create_test_terminal();
        let original = term.selection_fg_color();

        let new_color = Color::Rgb(255, 255, 255);
        term.set_selection_fg_color(new_color);

        assert_eq!(term.selection_fg_color(), new_color);
        assert_ne!(term.selection_fg_color(), original);
    }

    #[test]
    fn test_use_bold_color_get_set() {
        let mut term = create_test_terminal();
        let original = term.use_bold_color();

        term.set_use_bold_color(!original);
        assert_eq!(term.use_bold_color(), !original);

        term.set_use_bold_color(original);
        assert_eq!(term.use_bold_color(), original);
    }

    #[test]
    fn test_use_underline_color_get_set() {
        let mut term = create_test_terminal();
        let original = term.use_underline_color();

        term.set_use_underline_color(!original);
        assert_eq!(term.use_underline_color(), !original);

        term.set_use_underline_color(original);
        assert_eq!(term.use_underline_color(), original);
    }

    #[test]
    fn test_use_cursor_guide_get_set() {
        let mut term = create_test_terminal();
        let original = term.use_cursor_guide();

        term.set_use_cursor_guide(!original);
        assert_eq!(term.use_cursor_guide(), !original);

        term.set_use_cursor_guide(original);
        assert_eq!(term.use_cursor_guide(), original);
    }

    #[test]
    fn test_use_selected_text_color_get_set() {
        let mut term = create_test_terminal();
        let original = term.use_selected_text_color();

        term.set_use_selected_text_color(!original);
        assert_eq!(term.use_selected_text_color(), !original);

        term.set_use_selected_text_color(original);
        assert_eq!(term.use_selected_text_color(), original);
    }

    #[test]
    fn test_smart_cursor_color_get_set() {
        let mut term = create_test_terminal();
        let original = term.smart_cursor_color();

        term.set_smart_cursor_color(!original);
        assert_eq!(term.smart_cursor_color(), !original);

        term.set_smart_cursor_color(original);
        assert_eq!(term.smart_cursor_color(), original);
    }

    #[test]
    fn a_nan_faint_text_alpha_keeps_the_current_value() {
        let mut term = Terminal::new(80, 24);
        term.set_faint_text_alpha(0.3);
        term.set_faint_text_alpha(f32::NAN);
        assert_eq!(term.faint_text_alpha(), 0.3);
    }

    #[test]
    fn test_faint_text_alpha_get_set() {
        let mut term = create_test_terminal();

        // Default should be 0.5
        assert!((term.faint_text_alpha() - 0.5).abs() < f32::EPSILON);

        // Set to a different value
        term.set_faint_text_alpha(0.3);
        assert!((term.faint_text_alpha() - 0.3).abs() < f32::EPSILON);

        // Test clamping above 1.0
        term.set_faint_text_alpha(1.5);
        assert!((term.faint_text_alpha() - 1.0).abs() < f32::EPSILON);

        // Test clamping below 0.0
        term.set_faint_text_alpha(-0.5);
        assert!((term.faint_text_alpha() - 0.0).abs() < f32::EPSILON);

        // Reset to default
        term.set_faint_text_alpha(0.5);
        assert!((term.faint_text_alpha() - 0.5).abs() < f32::EPSILON);
    }

    #[test]
    fn test_set_ansi_palette_color_valid_indices() {
        let mut term = create_test_terminal();

        // Test all valid indices (0-15)
        for i in 0..16 {
            let color = Color::Rgb(
                (i as u8).wrapping_mul(10),
                (i as u8).wrapping_mul(12),
                (i as u8).wrapping_mul(8),
            );
            let result = term.set_ansi_palette_color(i, color);
            assert!(result.is_ok());
            assert_eq!(term.theme.ansi_palette[i], color);
        }
    }

    #[test]
    fn test_set_ansi_palette_color_invalid_index() {
        let mut term = create_test_terminal();

        // Test invalid indices
        let color = Color::Rgb(255, 0, 0);

        let result = term.set_ansi_palette_color(16, color);
        assert!(result.is_err());
        assert_eq!(
            result.unwrap_err(),
            "Invalid palette index: 16 (must be 0-15)"
        );

        let result = term.set_ansi_palette_color(100, color);
        assert!(result.is_err());
        assert_eq!(
            result.unwrap_err(),
            "Invalid palette index: 100 (must be 0-15)"
        );

        let result = term.set_ansi_palette_color(1000, color);
        assert!(result.is_err());
    }

    #[test]
    fn test_set_ansi_palette_color_boundary() {
        let mut term = create_test_terminal();

        // Test boundary indices
        let color = Color::Rgb(128, 128, 128);

        // Index 0 should work
        assert!(term.set_ansi_palette_color(0, color).is_ok());

        // Index 15 should work
        assert!(term.set_ansi_palette_color(15, color).is_ok());

        // Index 16 should fail
        assert!(term.set_ansi_palette_color(16, color).is_err());
    }

    #[test]
    fn test_ansi_palette_preservation() {
        let mut term = create_test_terminal();

        // Modify some palette colors
        let red = Color::Rgb(255, 0, 0);
        let green = Color::Rgb(0, 255, 0);
        let blue = Color::Rgb(0, 0, 255);

        term.set_ansi_palette_color(1, red).unwrap();
        term.set_ansi_palette_color(2, green).unwrap();
        term.set_ansi_palette_color(4, blue).unwrap();

        // Verify they are preserved
        assert_eq!(term.theme.ansi_palette[1], red);
        assert_eq!(term.theme.ansi_palette[2], green);
        assert_eq!(term.theme.ansi_palette[4], blue);

        // Verify others remain unchanged (default palette)
        let default_palette = Terminal::default_ansi_palette();
        assert_eq!(term.theme.ansi_palette[0], default_palette[0]);
        assert_eq!(term.theme.ansi_palette[3], default_palette[3]);
        assert_eq!(term.theme.ansi_palette[5], default_palette[5]);
    }

    #[test]
    fn test_multiple_color_settings() {
        let mut term = create_test_terminal();

        // Set multiple colors at once
        let fg = Color::Rgb(255, 255, 255);
        let bg = Color::Rgb(0, 0, 0);
        let cursor = Color::Rgb(255, 0, 0);
        let link = Color::Rgb(0, 0, 255);

        term.set_default_fg(fg);
        term.set_default_bg(bg);
        term.set_cursor_color(cursor);
        term.set_link_color(link);

        // Verify all are set correctly
        assert_eq!(term.default_fg(), fg);
        assert_eq!(term.default_bg(), bg);
        assert_eq!(term.cursor_color(), cursor);
        assert_eq!(term.link_color(), link);
    }

    #[test]
    fn test_color_flags_independence() {
        let mut term = create_test_terminal();

        // Test that boolean flags are independent
        term.set_use_bold_color(true);
        term.set_use_underline_color(false);
        term.set_use_cursor_guide(true);
        term.set_use_selected_text_color(false);
        term.set_smart_cursor_color(true);

        assert!(term.use_bold_color());
        assert!(!term.use_underline_color());
        assert!(term.use_cursor_guide());
        assert!(!term.use_selected_text_color());
        assert!(term.smart_cursor_color());
    }

    #[test]
    fn test_ansi_palette_indexed_colors() {
        let mut term = create_test_terminal();

        // Test that we can set and retrieve all 16 ANSI colors
        let test_colors: Vec<Color> = (0..16_u8)
            .map(|i| {
                let r = i.saturating_mul(16);
                let g = i.saturating_mul(15);
                let b = 255_u8.saturating_sub(i.saturating_mul(16));
                Color::Rgb(r, g, b)
            })
            .collect();

        for (i, color) in test_colors.iter().enumerate() {
            term.set_ansi_palette_color(i, *color).unwrap();
        }

        for (i, expected_color) in test_colors.iter().enumerate() {
            assert_eq!(term.theme.ansi_palette[i], *expected_color);
        }
    }

    /// ARC-101: the core resolver follows OSC 4 for the 16 base slots (named
    /// and indexed) and leaves the 256-color cube, grayscale, and RGB on the
    /// fixed tables.
    #[test]
    fn resolve_color_follows_osc4() {
        use crate::color::NamedColor;

        let mut term = create_test_terminal();
        term.process(b"\x1b]4;1;rgb:00/00/ff\x07");

        assert_eq!(
            term.resolve_color(&Color::Named(NamedColor::Red)),
            (0, 0, 255)
        );
        assert_eq!(term.resolve_color(&Color::Indexed(1)), (0, 0, 255));
        // Untouched base slot: the live palette, not Color::to_rgb's table.
        assert_eq!(
            term.resolve_color(&Color::Named(NamedColor::Green)),
            Terminal::default_ansi_palette()[2].to_rgb()
        );
        // Outside the 16 base slots the fixed tables apply.
        assert_eq!(
            term.resolve_color(&Color::Indexed(196)),
            Color::Indexed(196).to_rgb()
        );
        assert_eq!(term.resolve_color(&Color::Rgb(1, 2, 3)), (1, 2, 3));
    }

    /// The pre-ARC-101 Python `create_snapshot` resolution: bold-brighten a
    /// `Named` 0-7 foreground, then resolve both colors through the palette.
    fn legacy_snapshot_colors(term: &Terminal, cell: &Cell) -> ((u8, u8, u8), (u8, u8, u8)) {
        let mut fg = cell.fg();
        if term.bold_brightening() && cell.flags.bold() {
            if let Color::Named(named) = fg {
                if (named as u8) < 8 {
                    fg = Color::Named(NamedColor::from_u8(named as u8 + 8));
                }
            }
        }
        (term.resolve_color(&fg), term.resolve_color(&cell.bg()))
    }

    /// Every cell of `row` 0 after feeding `seq` to a fresh terminal.
    fn cells_after(seq: &str) -> (Terminal, Vec<Cell>) {
        let mut term = create_test_terminal();
        term.process(seq.as_bytes());
        let cells = term.active_grid().row(0).expect("row 0").to_vec();
        (term, cells)
    }

    /// ARC-101: on the default theme the shared cell resolver reports
    /// exactly what the Python snapshot reported before it (SGR 30-37,
    /// 40-47, 90-97, 100-107, bold on and off, 256-color, RGB, and
    /// unstyled cells), so moving `create_snapshot` onto it changes nothing
    /// until OSC 10/11 move the defaults.
    #[test]
    fn resolve_cell_colors_matches_legacy_snapshot_on_default_theme() {
        let mut seq = String::from("u");
        for code in (30..=37).chain(90..=97) {
            seq.push_str(&format!("\x1b[0;{code}mf\x1b[1mb"));
        }
        for code in (40..=47).chain(100..=107) {
            seq.push_str(&format!("\x1b[0;{code}mg\x1b[1mh"));
        }
        seq.push_str("\x1b[0;38;5;123mi\x1b[48;5;21mj\x1b[38;2;1;2;3mk\x1b[0;1ml");
        let mut term = Terminal::new(200, 4);
        term.process(seq.as_bytes());
        let row = term.active_grid().row(0).expect("row 0");
        let written = seq.chars().filter(|c| c.is_ascii_lowercase()).count();
        for (col, cell) in row.iter().take(written).enumerate() {
            let got = term.resolve_cell_colors(cell);
            assert_eq!(
                (got.fg, got.bg),
                legacy_snapshot_colors(&term, cell),
                "col {col} ({:?})",
                cell.c
            );
        }
        // And an untouched cell past the text.
        let blank = &row[written + 5];
        let got = term.resolve_cell_colors(blank);
        assert_eq!((got.fg, got.bg), legacy_snapshot_colors(&term, blank));
    }

    /// ARC-101: the exact values the palette-aware readbacks report on the
    /// default theme — the numbers the Python tests assert through
    /// `get_ansi_palette()`.
    #[test]
    fn resolve_cell_colors_pins_default_theme_values() {
        let (term, cells) = cells_after("\x1b[31;42mx\x1b[0my\x1b[1;31mz");
        let red = term.resolve_cell_colors(&cells[0]);
        assert_eq!(red.fg, (0xB4, 0x3C, 0x2A), "SGR 31 → palette[1]");
        assert_eq!(red.bg, (0x00, 0x81, 0x5B), "SGR 42 → palette[2]");
        assert!(!red.default_fg && !red.default_bg);

        let plain = term.resolve_cell_colors(&cells[1]);
        assert_eq!(plain.fg, (0xE5, 0xE5, 0xE5), "default fg → palette[7]");
        assert_eq!(plain.bg, (0, 0, 0), "default bg");
        assert!(plain.default_fg && plain.default_bg);

        // Entry 0 equals the fixed black table, so set it to tell them apart.
        let mut themed = create_test_terminal();
        themed
            .set_ansi_palette_color(0, Color::Rgb(1, 2, 3))
            .unwrap();
        let bg = themed.resolve_cell_colors(&cells[1]).bg;
        assert_eq!(bg, (1, 2, 3), "default bg → palette[0]");

        let bold_red = term.resolve_cell_colors(&cells[2]);
        assert_eq!(bold_red.fg, (0xFF, 0x61, 0x48), "bold SGR 31 → palette[9]");
    }

    /// ARC-101: OSC 10/11 move the default colors for cells written before
    /// and after the change, and the default flags survive bold.
    #[test]
    fn resolve_cell_colors_follows_osc10_osc11() {
        let mut term = create_test_terminal();
        term.process(b"a");
        term.process(b"\x1b]10;rgb:11/22/33\x07\x1b]11;rgb:44/55/66\x07");
        term.process(b"\x1b[0mb\x1b[1mc\x1b[0;31md");
        let row = term.active_grid().row(0).expect("row 0").to_vec();

        for (col, label) in [(0, "before OSC 10"), (1, "after SGR 0")] {
            let got = term.resolve_cell_colors(&row[col]);
            assert_eq!(got.fg, (0x11, 0x22, 0x33), "{label}: fg follows OSC 10");
            assert_eq!(got.bg, (0x44, 0x55, 0x66), "{label}: bg follows OSC 11");
            assert!(got.default_fg && got.default_bg, "{label}");
        }
        let bold = term.resolve_cell_colors(&row[2]);
        assert!(bold.default_fg);
        assert_eq!(
            bold.fg,
            (0x11, 0x22, 0x33),
            "an RGB default is not brightened"
        );
        let red = term.resolve_cell_colors(&row[3]);
        assert!(!red.default_fg && red.default_bg);
    }

    /// ARC-101 limit, pinned: "default" is recognized by value, because a
    /// cell stores the color SGR 0/39/49 copied, not a "default" marker.
    /// A cell written under an earlier OSC 10 keeps that color and loses
    /// the default flag once OSC 10 changes again. OSC 110 without a host
    /// colour returns to a new terminal's default, so bold default cells
    /// written before and after it look the same (R3-034).
    #[test]
    fn resolve_cell_colors_default_is_recognized_by_value() {
        let mut term = create_test_terminal();
        term.process(b"\x1b]10;rgb:11/22/33\x07\x1b[0mx");
        term.process(b"\x1b]10;rgb:44/55/66\x07");
        let x = term.active_grid().get(0, 0).expect("cell").clone();
        let got = term.resolve_cell_colors(&x);
        assert!(
            !got.default_fg,
            "stale OSC 10 value is no longer the default"
        );
        assert_eq!(
            got.fg,
            (0x11, 0x22, 0x33),
            "it keeps the color it was written with"
        );

        let mut term = create_test_terminal();
        term.process(b"\x1b[1mb");
        term.process(b"\x1b]110\x07\x1b[0;1mc");
        let b = term.active_grid().get(0, 0).expect("cell").clone();
        let c = term.active_grid().get(1, 0).expect("cell").clone();
        let bright_white = term.get_ansi_palette()[15].to_rgb();
        for cell in [&b, &c] {
            let got = term.resolve_cell_colors(cell);
            assert!(got.default_fg);
            assert_eq!(got.fg, bright_white);
        }
    }
}
