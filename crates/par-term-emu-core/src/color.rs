/// Color representation supporting various color modes
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[repr(u8)]
pub enum Color {
    /// Named ANSI colors (0-15)
    Named(NamedColor),
    /// 256-color palette
    Indexed(u8),
    /// 24-bit RGB color
    Rgb(u8, u8, u8),
}

/// Named ANSI colors
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[repr(u8)]
pub enum NamedColor {
    /// Black.
    Black = 0,
    /// Red.
    Red = 1,
    /// Green.
    Green = 2,
    /// Yellow.
    Yellow = 3,
    /// Blue.
    Blue = 4,
    /// Magenta.
    Magenta = 5,
    /// Cyan.
    Cyan = 6,
    /// White.
    White = 7,
    /// Bright black (gray).
    BrightBlack = 8,
    /// Bright red.
    BrightRed = 9,
    /// Bright green.
    BrightGreen = 10,
    /// Bright yellow.
    BrightYellow = 11,
    /// Bright blue.
    BrightBlue = 12,
    /// Bright magenta.
    BrightMagenta = 13,
    /// Bright cyan.
    BrightCyan = 14,
    /// Bright white.
    BrightWhite = 15,
}

impl Default for Color {
    fn default() -> Self {
        Color::Named(NamedColor::White)
    }
}

impl Color {
    /// Convert color to RGB values
    pub fn to_rgb(&self) -> (u8, u8, u8) {
        match self {
            Color::Named(named) => named.to_rgb(),
            Color::Indexed(idx) => indexed_to_rgb(*idx),
            Color::Rgb(r, g, b) => (*r, *g, *b),
        }
    }

    /// Create color from ANSI color code
    pub fn from_ansi_code(code: u8) -> Self {
        match code {
            0..=15 => Color::Named(NamedColor::from_u8(code)),
            _ => Color::Indexed(code),
        }
    }
}

impl NamedColor {
    /// Convert a basic-color index (0-15) to its named color.
    pub fn from_u8(value: u8) -> Self {
        match value {
            0 => NamedColor::Black,
            1 => NamedColor::Red,
            2 => NamedColor::Green,
            3 => NamedColor::Yellow,
            4 => NamedColor::Blue,
            5 => NamedColor::Magenta,
            6 => NamedColor::Cyan,
            7 => NamedColor::White,
            8 => NamedColor::BrightBlack,
            9 => NamedColor::BrightRed,
            10 => NamedColor::BrightGreen,
            11 => NamedColor::BrightYellow,
            12 => NamedColor::BrightBlue,
            13 => NamedColor::BrightMagenta,
            14 => NamedColor::BrightCyan,
            _ => NamedColor::BrightWhite,
        }
    }

    fn to_rgb(self) -> (u8, u8, u8) {
        match self {
            NamedColor::Black => (0, 0, 0),
            NamedColor::Red => (128, 0, 0),
            NamedColor::Green => (0, 128, 0),
            NamedColor::Yellow => (128, 128, 0),
            NamedColor::Blue => (0, 0, 128),
            NamedColor::Magenta => (128, 0, 128),
            NamedColor::Cyan => (0, 128, 128),
            NamedColor::White => (192, 192, 192),
            NamedColor::BrightBlack => (128, 128, 128),
            NamedColor::BrightRed => (255, 0, 0),
            NamedColor::BrightGreen => (0, 255, 0),
            NamedColor::BrightYellow => (255, 255, 0),
            NamedColor::BrightBlue => (0, 0, 255),
            NamedColor::BrightMagenta => (255, 0, 255),
            NamedColor::BrightCyan => (0, 255, 255),
            NamedColor::BrightWhite => (255, 255, 255),
        }
    }
}

/// Convert 256-color index to RGB
/// Channel values of the six steps of xterm's 6x6x6 colour cube
pub(crate) const CUBE_LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];

fn indexed_to_rgb(idx: u8) -> (u8, u8, u8) {
    match idx {
        // Standard colors (0-15)
        0..=15 => NamedColor::from_u8(idx).to_rgb(),
        // 216 color cube (16-231)
        16..=231 => {
            let idx = idx - 16;
            let level = |step: u8| CUBE_LEVELS[usize::from(step)];
            (level(idx / 36), level(idx % 36 / 6), level(idx % 6))
        }
        // Grayscale (232-255)
        232..=255 => {
            let gray = 8 + (idx - 232) * 10;
            (gray, gray, gray)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_named_colors() {
        let black = Color::Named(NamedColor::Black);
        assert_eq!(black.to_rgb(), (0, 0, 0));

        let red = Color::Named(NamedColor::Red);
        assert_eq!(red.to_rgb(), (128, 0, 0));
    }

    #[test]
    fn test_rgb_color() {
        let color = Color::Rgb(255, 128, 64);
        assert_eq!(color.to_rgb(), (255, 128, 64));
    }

    #[test]
    fn test_indexed_color() {
        let color = Color::Indexed(196); // Bright red in 256 color palette
        let (r, _g, _b) = color.to_rgb();
        assert!(r > 200);
    }

    #[test]
    fn test_all_named_colors() {
        let colors = [
            (NamedColor::Black, (0, 0, 0)),
            (NamedColor::Red, (128, 0, 0)),
            (NamedColor::Green, (0, 128, 0)),
            (NamedColor::Yellow, (128, 128, 0)),
            (NamedColor::Blue, (0, 0, 128)),
            (NamedColor::Magenta, (128, 0, 128)),
            (NamedColor::Cyan, (0, 128, 128)),
            (NamedColor::White, (192, 192, 192)),
            (NamedColor::BrightBlack, (128, 128, 128)),
            (NamedColor::BrightRed, (255, 0, 0)),
            (NamedColor::BrightGreen, (0, 255, 0)),
            (NamedColor::BrightYellow, (255, 255, 0)),
            (NamedColor::BrightBlue, (0, 0, 255)),
            (NamedColor::BrightMagenta, (255, 0, 255)),
            (NamedColor::BrightCyan, (0, 255, 255)),
            (NamedColor::BrightWhite, (255, 255, 255)),
        ];

        for (color, expected) in &colors {
            let rgb = Color::Named(*color).to_rgb();
            assert_eq!(rgb, *expected);
        }
    }

    #[test]
    fn test_from_ansi_code() {
        // Test named colors (0-15)
        assert_eq!(Color::from_ansi_code(0), Color::Named(NamedColor::Black));
        assert_eq!(
            Color::from_ansi_code(15),
            Color::Named(NamedColor::BrightWhite)
        );

        // Test indexed colors (16-255)
        assert_eq!(Color::from_ansi_code(16), Color::Indexed(16));
        assert_eq!(Color::from_ansi_code(255), Color::Indexed(255));
    }

    #[test]
    fn test_color_cube_256() {
        // Test a few points in the 216 color cube (16-231)
        let color = Color::Indexed(16); // First color in cube (0,0,0)
        assert_eq!(color.to_rgb(), (0, 0, 0));

        let color = Color::Indexed(231); // Last color in cube (5,5,5) -> (255,255,255)
        assert_eq!(color.to_rgb(), (255, 255, 255));

        // Test a mid-range color
        let color = Color::Indexed(123);
        let rgb = color.to_rgb();
        // Color 123 = 16 + 107, where 107 = 2*36 + 5*6 + 5 = (2,5,5) -> (135,255,255)
        assert_eq!(rgb, (135, 255, 255));

        // Test a color with all non-zero components: 146 = 16 + 130, 130 = 3*36 + 3*6 + 4 = (3,3,4)
        let color = Color::Indexed(146);
        let (r, g, b) = color.to_rgb();
        assert!(r > 0 && r < 255);
        assert!(g > 0 && g < 255);
        assert!(b > 0 && b < 255);
    }

    #[test]
    fn test_color_cube_comes_back_through_to_ansi_256() {
        for index in 16..=231u8 {
            let (r, g, b) = Color::Indexed(index).to_rgb();
            assert_eq!(Color::Rgb(r, g, b).to_ansi_256(), index, "({r}, {g}, {b})");
        }
    }

    #[test]
    fn test_grayscale_256() {
        // Test grayscale ramp (232-255)
        let color = Color::Indexed(232); // Darkest gray
        let (r, g, b) = color.to_rgb();
        assert_eq!(r, g);
        assert_eq!(g, b);
        assert_eq!(r, 8);

        let color = Color::Indexed(255); // Lightest gray
        let (r, g, b) = color.to_rgb();
        assert_eq!(r, g);
        assert_eq!(g, b);
        assert_eq!(r, 238);
    }

    #[test]
    fn test_color_default() {
        let color = Color::default();
        assert_eq!(color, Color::Named(NamedColor::White));
    }

    #[test]
    fn test_named_color_from_u8() {
        assert_eq!(NamedColor::from_u8(0), NamedColor::Black);
        assert_eq!(NamedColor::from_u8(7), NamedColor::White);
        assert_eq!(NamedColor::from_u8(15), NamedColor::BrightWhite);
        assert_eq!(NamedColor::from_u8(255), NamedColor::BrightWhite); // Out of range defaults to BrightWhite
    }
}
