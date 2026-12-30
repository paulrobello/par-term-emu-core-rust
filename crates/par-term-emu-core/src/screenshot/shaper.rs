use std::sync::Arc;
use swash::shape::ShapeContext;
use swash::text::Script;
use swash::FontRef;

/// A shaped glyph with positioning information
#[derive(Clone, Debug)]
pub struct ShapedGlyph {
    /// Glyph ID in the font
    pub glyph_id: u32,
    /// Character cluster this glyph belongs to (maps back to character index)
    pub cluster: u32,
    /// Horizontal offset from the current position, in pixels
    pub x_offset: f32,
    /// Vertical offset from the current position, in pixels, upwards
    pub y_offset: f32,
    /// How far the position moves past this glyph, in pixels
    pub advance: f32,
    /// The font placed it on the glyph before it
    pub attached: bool,
}

/// Font type indicator for shaped text
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FontType {
    /// Primary text font.
    Regular,
    /// Color emoji font.
    Emoji,
    /// CJK fallback font.
    Cjk,
}

/// A shaped glyph with its font source
#[derive(Clone, Debug)]
pub struct ShapedGlyphWithFont {
    pub glyph: ShapedGlyph,
    pub font_type: FontType,
}

/// Text shaper using swash, over the emoji font only
pub struct TextShaper {
    /// Font data for emoji (must be kept alive)
    emoji_data: Arc<Vec<u8>>,
    /// Font size in pixels: offsets and advances come out in pixels
    font_size: f32,
    /// Shape context for efficient shaping (reused across calls)
    shape_context: ShapeContext,
}

impl TextShaper {
    /// Create a shaper over the emoji font
    pub fn new(emoji_data: Arc<Vec<u8>>, font_size: f32) -> Self {
        Self {
            emoji_data,
            font_size,
            shape_context: ShapeContext::new(),
        }
    }

    /// Shape a run of emoji; each glyph's cluster is a byte offset in `text`
    pub fn shape_line(&mut self, text: &str) -> Vec<ShapedGlyphWithFont> {
        let Some(font_ref) = FontRef::from_index(&self.emoji_data, 0) else {
            return Vec::new(); // Font loading failed
        };

        // Create a shaper with the font
        let mut shaper = self
            .shape_context
            .builder(font_ref)
            .script(Script::Latin) // Default script, swash auto-detects
            .size(self.font_size)
            .build();

        // Add text to the shaper
        shaper.add_str(text);

        // Shape and collect glyphs
        let mut shaped_glyphs = Vec::new();
        shaper.shape_with(|cluster| {
            // Convert swash cluster to our ShapedGlyph format
            for glyph in cluster.glyphs {
                shaped_glyphs.push(ShapedGlyphWithFont {
                    glyph: ShapedGlyph {
                        glyph_id: glyph.id as u32,
                        cluster: cluster.source.start,
                        x_offset: glyph.x,
                        y_offset: glyph.y,
                        advance: glyph.advance,
                        attached: glyph.info.is_mark(),
                    },
                    font_type: FontType::Emoji,
                });
            }
        });

        shaped_glyphs
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screenshot::utils::{is_cjk, is_emoji};

    #[test]
    fn test_emoji_shaping() {
        const EMOJI_FONT: &[u8] = include_bytes!("NotoEmoji-Regular.ttf");
        let mut shaper = TextShaper::new(Arc::new(EMOJI_FONT.to_vec()), 14.0);
        let shaped = shaper.shape_line("\u{1F680}\u{1F680}");
        assert_eq!(shaped.len(), 2);
        assert_eq!(shaped[1].glyph.cluster, 4);
        assert!(shaped.iter().all(|g| g.font_type == FontType::Emoji));
    }

    #[test]
    fn test_emoji_detection() {
        assert!(is_emoji('🚀'));
        assert!(is_emoji('❤'));
        assert!(!is_emoji('A'));
        assert!(!is_emoji('中'));
    }

    #[test]
    fn test_cjk_detection() {
        assert!(is_cjk('中'));
        assert!(is_cjk('日'));
        assert!(is_cjk('한'));
        assert!(!is_cjk('A'));
        assert!(!is_cjk('🚀'));
    }
}
