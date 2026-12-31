//! Unified graphics protocol support
//!
//! Multi-protocol graphics support for Sixel, iTerm2 inline images, and Kitty graphics protocol.
//!
//! # Supported Protocols
//! - **Sixel**: DEC VT340 compatible bitmap graphics
//! - **iTerm2**: OSC 1337 inline images (PNG, JPEG, GIF)
//! - **Kitty**: APC-based graphics protocol with image reuse
//!
//! # Architecture
//! All protocols are normalized to a unified `TerminalGraphic` representation with RGBA pixel data.
//! The `GraphicsStore` handles storage, scrolling, and Kitty image ID reuse.

pub mod animation;
pub mod budget;
mod frames;
pub mod iterm;
pub mod kitty;
mod ledger;
pub mod placeholder;
mod relative;
pub mod serialization;
pub mod snapshot;

pub(crate) use frames::FrameEdit;

use ledger::{PixelLedger, Tracked};
use std::collections::HashMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

// Re-export for convenience
pub use animation::{
    Animation, AnimationControl, AnimationFrame, AnimationState, CompositionMode,
    MAX_ANIMATION_FRAMES,
};
pub use budget::{BudgetGuard, BudgetStore, OutputMemoryBudget, DEFAULT_OUTPUT_MEMORY_BUDGET};
pub use iterm::ITermParser;
pub use placeholder::{
    create_placeholder_with_diacritics, number_to_diacritic, PlaceholderInfo, PLACEHOLDER_CHAR,
};
pub use serialization::{GraphicsSnapshot, ImageDataRef, SerializableGraphic};
pub use snapshot::GraphicsStoreSnapshot;

/// Maximum allowed image dimension (width or height) in pixels.
///
/// Shared by all image-decoding graphics protocols (Kitty, iTerm2) so a
/// single crafted image cannot force an unbounded decode allocation.
/// cap: Width or height accepted for a graphic decoded from a protocol payload.
pub const MAX_IMAGE_DIMENSION: usize = 16384;

/// cap: Line feeds one image placement may move the cursor (RC-001).
pub(crate) const MAX_PLACEMENT_LINE_FEEDS: usize = 1024;

/// Maximum allowed total pixel count (width * height) for a decoded image.
///
/// Bounds worst-case RGBA allocation to `MAX_IMAGE_PIXELS * 4` bytes (256
/// MiB) even when width and height individually pass `MAX_IMAGE_DIMENSION`.
/// cap: Total pixels accepted for a graphic decoded from a protocol payload.
pub const MAX_IMAGE_PIXELS: usize = 64 * 1024 * 1024;

/// Default store-wide budget for retained kitty pixel data
/// (`GraphicsLimits::max_total_memory`).
///
/// Shared images and animation frames count against it; when an insert
/// would exceed it the oldest kitty image ID is evicted first (SEC-001).
/// cap: Bytes of decoded kitty image and animation-frame pixels retained store-wide.
pub const DEFAULT_MAX_GRAPHICS_MEMORY_BYTES: usize = 256 * 1024 * 1024;

/// Maximum number of kitty image IDs (stored images and animations)
/// retained at once; the oldest ID is evicted first (SEC-001).
/// cap: Kitty image IDs (stored images plus animations) retained store-wide.
pub const MAX_KITTY_IMAGES: usize = 4096;

/// Maximum number of distinct kitty virtual (`U=1`) placements retained;
/// new keys past the cap are dropped, existing keys still update (SEC-001).
/// cap: Distinct kitty virtual placements retained from escape payloads.
pub const MAX_VIRTUAL_PLACEMENTS: usize = 4096;

#[cfg(test)]
thread_local! {
    /// Full image decodes `decode_bounded_rgba` started on this thread.
    pub(crate) static IMAGE_DECODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Decode an encoded image (PNG, JPEG, GIF, ...) to RGBA under the shared
/// size caps, rejecting oversized images from the header before any pixel
/// buffer is allocated (SEC-002).
///
/// The declared dimensions are probed first and refused when either axis
/// exceeds [`MAX_IMAGE_DIMENSION`] or the product exceeds
/// [`MAX_IMAGE_PIXELS`]; the decoder's own allocation ceiling is then held
/// to 16 bytes per declared pixel plus 1 MiB, at most `MAX_IMAGE_PIXELS * 4`,
/// so a bomb whose header lies (a GIF frame larger than its screen) cannot
/// drive the image crate's 512 MiB default.
///
/// With a `budget`, the declared pixels are spent from its decode allowance
/// before the decode, and an image the allowance cannot pay for is refused.
/// A JPEG pays them `1 + scans / 32` times: each scan of a progressive one
/// is another pass over the image.
pub(crate) fn decode_bounded_rgba(
    data: &[u8],
    budget: Option<&OutputMemoryBudget>,
) -> Result<image::RgbaImage, GraphicsError> {
    let limits = || {
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(MAX_IMAGE_DIMENSION as u32);
        limits.max_image_height = Some(MAX_IMAGE_DIMENSION as u32);
        limits.max_alloc = Some((MAX_IMAGE_PIXELS * 4) as u64);
        limits
    };
    let reader = || {
        image::ImageReader::new(std::io::Cursor::new(data))
            .with_guessed_format()
            .map_err(|e| GraphicsError::ImageError(e.to_string()))
            .map(|mut reader| {
                // TGA has no signature at the start, only this footer.
                if reader.format().is_none() && data.ends_with(b"TRUEVISION-XFILE.\0") {
                    reader.set_format(image::ImageFormat::Tga);
                }
                reader.limits(limits());
                reader
            })
    };

    let probe = reader()?;
    let jpeg = probe.format() == Some(image::ImageFormat::Jpeg);
    let (w, h) = probe
        .into_dimensions()
        .map_err(|e| GraphicsError::ImageError(e.to_string()))?;
    let (w, h) = (w as usize, h as usize);
    if w > MAX_IMAGE_DIMENSION || h > MAX_IMAGE_DIMENSION {
        return Err(GraphicsError::ImageTooLarge(w.max(h), MAX_IMAGE_DIMENSION));
    }
    let pixels = w
        .checked_mul(h)
        .ok_or_else(|| GraphicsError::ImageError("Image dimensions overflow usize".to_string()))?;
    if pixels > MAX_IMAGE_PIXELS {
        return Err(GraphicsError::ImageTooLarge(pixels, MAX_IMAGE_PIXELS));
    }

    // Every start-of-scan marker (FF DA) in the data, wherever it stands.
    let scans = if jpeg {
        data.windows(2).filter(|w| w == &[0xff, 0xda]).count()
    } else {
        0
    };
    spend_decode_allowance(budget, pixels.saturating_mul(1 + scans / 32))?;

    #[cfg(test)]
    IMAGE_DECODES.set(IMAGE_DECODES.get() + 1);
    let mut reader = reader()?;
    let mut bounded = limits();
    bounded.max_alloc = Some(((pixels * 16 + (1 << 20)).min(MAX_IMAGE_PIXELS * 4)) as u64);
    reader.limits(bounded);
    let img = reader
        .decode()
        .map_err(|e| GraphicsError::ImageError(e.to_string()))?;
    Ok(into_rgba8(img))
}

/// `img.into_rgba8()`, with a plain loop for grey pixels: the generic
/// conversion of the image crate takes several times the decode.
fn into_rgba8(img: image::DynamicImage) -> image::RgbaImage {
    use image::DynamicImage as Image;
    // The image crate's rounding from 16 to 8 bits.
    let narrow = |v: u16| ((u32::from(v) + 128) / 257) as u8;
    let (width, height) = (img.width(), img.height());
    // Collected, not written into a zeroed buffer: that loop was not
    // vectorised in the release library.
    let pixels: Vec<[u8; 4]> = match &img {
        Image::ImageLuma8(grey) => grey.as_raw().iter().map(|&l| [l, l, l, 255]).collect(),
        Image::ImageLumaA8(grey) => grey
            .as_raw()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| [p[0], p[0], p[0], p[1]])
            .collect(),
        Image::ImageLuma16(grey) => grey
            .as_raw()
            .iter()
            .map(|&l| [narrow(l), narrow(l), narrow(l), 255])
            .collect(),
        Image::ImageLumaA16(grey) => grey
            .as_raw()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| [narrow(p[0]), narrow(p[0]), narrow(p[0]), narrow(p[1])])
            .collect(),
        _ => return img.into_rgba8(),
    };
    image::RgbaImage::from_raw(width, height, pixels.into_flattened()).unwrap_or_default()
}

/// Base64 as image protocols accept it: padded or not, and whatever the bits
/// past the last byte hold (chafa sets them), as kitty does.
pub(crate) const IMAGE_BASE64: base64::engine::GeneralPurpose = base64::engine::GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    base64::engine::GeneralPurposeConfig::new()
        .with_decode_allow_trailing_bits(true)
        .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent),
);

/// Spend `pixels` of decoded image from the budget's allowance, or refuse.
pub(crate) fn spend_decode_allowance(
    budget: Option<&OutputMemoryBudget>,
    pixels: usize,
) -> Result<(), GraphicsError> {
    match budget.map(|budget| budget.spend_pixels(pixels)) {
        Some(Err(left)) => Err(GraphicsError::ImageTooLarge(pixels, left)),
        _ => Ok(()),
    }
}

/// Image display mode for rendering
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ImageDisplayMode {
    /// Render inline within the terminal grid (default)
    #[default]
    Inline,
    /// Download/save rather than display (iTerm2 inline=0)
    Download,
}

impl ImageDisplayMode {
    /// Get display mode name as string
    pub fn as_str(&self) -> &'static str {
        match self {
            ImageDisplayMode::Inline => "inline",
            ImageDisplayMode::Download => "download",
        }
    }
}

/// Unit for image dimension sizing
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ImageSizeUnit {
    /// Automatic sizing based on image dimensions (default)
    #[default]
    Auto,
    /// Size in terminal cells
    Cells,
    /// Size in pixels
    Pixels,
    /// Size as percentage of terminal
    Percent,
}

impl ImageSizeUnit {
    /// Get unit name as string
    pub fn as_str(&self) -> &'static str {
        match self {
            ImageSizeUnit::Auto => "auto",
            ImageSizeUnit::Cells => "cells",
            ImageSizeUnit::Pixels => "pixels",
            ImageSizeUnit::Percent => "percent",
        }
    }
}

/// Image dimension with unit
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ImageDimension {
    /// Numeric value (0 means auto)
    pub value: f64,
    /// Unit for the value
    pub unit: ImageSizeUnit,
}

impl Default for ImageDimension {
    fn default() -> Self {
        Self {
            value: 0.0,
            unit: ImageSizeUnit::Auto,
        }
    }
}

impl ImageDimension {
    /// Create an auto dimension
    pub fn auto() -> Self {
        Self::default()
    }

    /// Create a dimension with cells unit
    pub fn cells(value: f64) -> Self {
        Self {
            value,
            unit: ImageSizeUnit::Cells,
        }
    }

    /// Create a dimension with pixels unit
    pub fn pixels(value: f64) -> Self {
        Self {
            value,
            unit: ImageSizeUnit::Pixels,
        }
    }

    /// Create a dimension with percent unit
    pub fn percent(value: f64) -> Self {
        Self {
            value,
            unit: ImageSizeUnit::Percent,
        }
    }

    /// Check if this is an auto dimension
    pub fn is_auto(&self) -> bool {
        self.unit == ImageSizeUnit::Auto || !self.value.is_finite() || self.value == 0.0
    }
}

/// Which screen buffer a placement was made on. Stamped from the screen
/// state when the placement enters the store, so an xterm-style resize can
/// move it with its own buffer's reflow ([`Self::default`] matches snapshots
/// taken before the marker existed: they owned the primary buffer, the only
/// one placements followed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum PlacementBuffer {
    /// The primary (normal) screen buffer.
    #[default]
    Primary,
    /// The alternate screen buffer.
    Alternate,
}

/// Unified image placement metadata across protocols
///
/// Abstracts placement info from Kitty and iTerm2 so the frontend can implement
/// inline/cover/contain rendering without protocol-specific logic.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ImagePlacement {
    /// Display mode (inline vs download)
    pub display_mode: ImageDisplayMode,
    /// Requested width for sizing
    pub requested_width: ImageDimension,
    /// Requested height for sizing
    pub requested_height: ImageDimension,
    /// Whether to preserve aspect ratio when scaling
    pub preserve_aspect_ratio: bool,
    /// Number of columns to display (Kitty c= parameter)
    pub columns: Option<u32>,
    /// Number of rows to display (Kitty r= parameter)
    pub rows: Option<u32>,
    /// Z-index for layering (Kitty z= parameter, 0 = default)
    pub z_index: i32,
    /// X offset within the cell in pixels (Kitty X= parameter)
    pub x_offset: u32,
    /// Y offset within the cell in pixels (Kitty Y= parameter)
    pub y_offset: u32,
    /// Source crop origin X in pixels (Kitty x= parameter; 0 = left edge)
    #[serde(default)]
    pub source_x: u32,
    /// Source crop origin Y in pixels (Kitty y= parameter; 0 = top edge)
    #[serde(default)]
    pub source_y: u32,
    /// Source crop width in pixels (Kitty w= parameter; 0 = to right edge)
    #[serde(default)]
    pub source_width: u32,
    /// Source crop height in pixels (Kitty h= parameter; 0 = to bottom edge)
    #[serde(default)]
    pub source_height: u32,
    /// The screen buffer this placement belongs to, stamped at placement
    /// time; a resize remaps it by that buffer's reflow.
    #[serde(default)]
    pub buffer: PlacementBuffer,
}

impl ImagePlacement {
    /// Create a default inline placement
    pub fn inline() -> Self {
        Self {
            display_mode: ImageDisplayMode::Inline,
            preserve_aspect_ratio: true,
            ..Default::default()
        }
    }

    /// Create a download-only placement (iTerm2 inline=0)
    pub fn download() -> Self {
        Self {
            display_mode: ImageDisplayMode::Download,
            ..Default::default()
        }
    }
}

/// Graphics protocol identifier
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GraphicProtocol {
    /// Sixel graphics (DCS).
    Sixel,
    /// iTerm2 inline images (OSC 1337).
    ITermInline, // OSC 1337
    /// Kitty graphics protocol (APC).
    Kitty, // APC graphics protocol
}

impl GraphicProtocol {
    /// Get protocol name as string
    pub fn as_str(&self) -> &'static str {
        match self {
            GraphicProtocol::Sixel => "sixel",
            GraphicProtocol::ITermInline => "iterm",
            GraphicProtocol::Kitty => "kitty",
        }
    }
}

/// Limits for graphics to prevent resource exhaustion
#[derive(Debug, Clone, Copy)]
pub struct GraphicsLimits {
    /// Maximum image width in pixels. Nothing enforces it: decoded graphics
    /// are bounded by [`MAX_IMAGE_DIMENSION`].
    pub max_width: u32,
    /// Maximum image height in pixels. Nothing enforces it: decoded graphics
    /// are bounded by [`MAX_IMAGE_DIMENSION`].
    pub max_height: u32,
    /// Maximum pixel count per image. Nothing enforces it: decoded graphics
    /// are bounded by [`MAX_IMAGE_PIXELS`].
    pub max_pixels: usize,
    /// Maximum total graphics memory in bytes.
    pub max_total_memory: usize,
    /// Maximum number of visible graphics, per screen (primary and alternate).
    pub max_graphics_count: usize,
    /// Maximum number of graphics kept in scrollback.
    pub max_scrollback_graphics: usize,
}

impl Default for GraphicsLimits {
    fn default() -> Self {
        Self {
            max_width: 10000,
            max_height: 10000,
            max_pixels: 25_000_000, // 25MP
            max_total_memory: DEFAULT_MAX_GRAPHICS_MEMORY_BYTES,
            max_graphics_count: 1000,
            max_scrollback_graphics: 500,
        }
    }
}

/// Protocol-agnostic graphic representation
#[derive(Debug, Clone)]
pub struct TerminalGraphic {
    /// Unique placement ID
    pub id: u64,
    /// Graphics protocol used
    pub protocol: GraphicProtocol,
    /// Position in terminal (col, row)
    pub position: (usize, usize),
    /// Width in pixels (may change during animation)
    pub width: usize,
    /// Height in pixels (may change during animation)
    pub height: usize,
    /// Original width in pixels as decoded from source image
    pub original_width: usize,
    /// Original height in pixels as decoded from source image
    pub original_height: usize,
    /// RGBA pixel data (Arc for Kitty sharing)
    pub pixels: Arc<Vec<u8>>,
    /// Cell dimensions (cell_width, cell_height) for rendering
    pub cell_dimensions: Option<(u32, u32)>,
    /// Rows scrolled off visible area (for partial rendering)
    pub scroll_offset_rows: usize,
    /// Row in scrollback buffer (only set when in scrollback)
    /// In the scrollback, `None` means above the first saved line: the
    /// image is not drawn and is kept for the child that hangs from it.
    pub scrollback_row: Option<usize>,

    // Kitty-specific (None for other protocols)
    /// Kitty image ID for image reuse
    pub kitty_image_id: Option<u32>,
    /// Kitty placement ID
    pub kitty_placement_id: Option<u32>,
    /// Virtual placement (U=1) - used as prototype for Unicode placeholders
    pub is_virtual: bool,
    /// Parent placement for relative positioning (P= key)
    pub parent_image_id: Option<u32>,
    /// Parent placement ID for relative positioning (Q= key)
    pub parent_placement_id: Option<u32>,
    /// X offset relative to parent placement (in cells)
    pub relative_x_offset: i32,
    /// Y offset relative to parent placement (in cells)
    pub relative_y_offset: i32,
    /// Whether the original data was compressed (for diagnostics)
    pub was_compressed: bool,
    /// Unified placement metadata (display mode, sizing, z-index, offsets)
    pub placement: ImagePlacement,
    /// Unix time in milliseconds when the graphic entered the store
    /// (set by the constructors; 0 when unknown, e.g. restored from JSON)
    pub added_at: u64,
}

/// Pixel access shared by `TerminalGraphic` and the Python `Graphic`
/// binding, which carries the same RGBA buffer outside this type (QA-009).
#[doc(hidden)]
pub fn pixel_at_in(
    pixels: &[u8],
    width: usize,
    height: usize,
    x: usize,
    y: usize,
) -> Option<(u8, u8, u8, u8)> {
    if x >= width || y >= height {
        return None;
    }
    let offset = (y * width + x) * 4;
    if offset + 3 >= pixels.len() {
        return None;
    }
    Some((
        pixels[offset],
        pixels[offset + 1],
        pixels[offset + 2],
        pixels[offset + 3],
    ))
}

/// Top/bottom pixel pair sampled for half-block cell rendering (QA-114:
/// named alias in place of the inline nested tuple type, replacing its
/// `#[allow(clippy::type_complexity)]`).
pub(crate) type HalfBlockColors = ((u8, u8, u8, u8), (u8, u8, u8, u8));

/// An RGBA pixel buffer and the terminal cell its top-left corner sits in:
/// the graphic side of [`sample_half_block_in`].
#[derive(Debug, Clone, Copy)]
#[doc(hidden)]
pub struct PlacedPixels<'a> {
    pub(crate) pixels: &'a [u8],
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) position: (usize, usize),
    /// Rows of the image cut off above `position`.
    pub(crate) cut_rows: usize,
}

impl<'a> PlacedPixels<'a> {
    /// Wrap an RGBA buffer of `width`x`height` pixels whose top-left corner
    /// sits in terminal cell `position` (col, row), after `cut_rows` rows of
    /// it have left the screen above. The type is
    /// `#[doc(hidden)]`, so this constructor is hidden with it.
    pub fn new(
        pixels: &'a [u8],
        width: usize,
        height: usize,
        position: (usize, usize),
        cut_rows: usize,
    ) -> Self {
        Self {
            pixels,
            width,
            height,
            position,
            cut_rows,
        }
    }
}

/// Half-block sampling shared by `TerminalGraphic` and the Python
/// `Graphic` binding (QA-009).
#[doc(hidden)]
pub fn sample_half_block_in(
    graphic: PlacedPixels<'_>,
    cell_col: usize,
    cell_row: usize,
    cell_width: u32,
    cell_height: u32,
) -> Option<HalfBlockColors> {
    let PlacedPixels {
        pixels,
        width,
        height,
        position,
        cut_rows,
    } = graphic;
    let rel_col = cell_col.checked_sub(position.0)?;
    let rel_row = cell_row.checked_sub(position.1)?.saturating_add(cut_rows);

    let px_x = rel_col.saturating_mul(cell_width as usize);
    let px_y = rel_row.saturating_mul(cell_height as usize);

    // Sample center of top and bottom halves
    let top_y = px_y.saturating_add(cell_height as usize / 4);
    let bottom_y = px_y.saturating_add((cell_height as usize * 3) / 4);
    let center_x = px_x.saturating_add(cell_width as usize / 2);

    let top = pixel_at_in(pixels, width, height, center_x, top_y)?;
    let bottom = pixel_at_in(pixels, width, height, center_x, bottom_y)?;

    Some((top, bottom))
}

/// Cell dimensions for a pixel buffer of `width` x `height`, shared by
/// `TerminalGraphic` and the Python `Graphic` binding (QA-009).
#[doc(hidden)]
pub fn cell_size_for(
    width: usize,
    height: usize,
    cell_width: u32,
    cell_height: u32,
) -> (usize, usize) {
    (
        width.div_ceil(cell_width.max(1) as usize),
        height.div_ceil(cell_height.max(1) as usize),
    )
}

impl TerminalGraphic {
    /// Create a new terminal graphic
    pub fn new(
        id: u64,
        protocol: GraphicProtocol,
        position: (usize, usize),
        width: usize,
        height: usize,
        pixels: Vec<u8>,
    ) -> Self {
        Self {
            id,
            protocol,
            position,
            width,
            height,
            original_width: width,
            original_height: height,
            pixels: Arc::new(pixels),
            cell_dimensions: None,
            scroll_offset_rows: 0,
            scrollback_row: None,
            kitty_image_id: None,
            kitty_placement_id: None,
            is_virtual: false,
            parent_image_id: None,
            parent_placement_id: None,
            relative_x_offset: 0,
            relative_y_offset: 0,
            was_compressed: false,
            placement: ImagePlacement::inline(),
            added_at: crate::text_utils::unix_millis(),
        }
    }

    /// Create with shared pixel data (for Kitty image reuse)
    pub fn with_shared_pixels(
        id: u64,
        protocol: GraphicProtocol,
        position: (usize, usize),
        width: usize,
        height: usize,
        pixels: Arc<Vec<u8>>,
    ) -> Self {
        Self {
            id,
            protocol,
            position,
            width,
            height,
            original_width: width,
            original_height: height,
            pixels,
            cell_dimensions: None,
            scroll_offset_rows: 0,
            scrollback_row: None,
            kitty_image_id: None,
            kitty_placement_id: None,
            is_virtual: false,
            parent_image_id: None,
            parent_placement_id: None,
            relative_x_offset: 0,
            relative_y_offset: 0,
            was_compressed: false,
            placement: ImagePlacement::inline(),
            added_at: crate::text_utils::unix_millis(),
        }
    }

    /// Set cell dimensions used when creating this graphic
    pub fn set_cell_dimensions(&mut self, cell_width: u32, cell_height: u32) {
        self.cell_dimensions = Some((cell_width, cell_height));
    }

    /// The source pixel rows above the first visible cell row, counted from
    /// the top of the source crop, for a consumer that draws only what is on
    /// screen. It follows how [`Self::cell_span`] scales the image: `r=` rows
    /// hold the whole crop, `c=` alone scales by its width.
    pub fn hidden_pixel_rows(&self, fallback_cell: (u32, u32)) -> usize {
        let hidden = self.scroll_offset_rows;
        if hidden == 0 {
            return 0;
        }
        let (cell_w, cell_h) = self.cell_dimensions.unwrap_or(fallback_cell);
        let (cell_w, cell_h) = (cell_w.max(1) as usize, cell_h.max(1) as usize);
        let (width, height) = self.effective_source_dims();
        let (width, height) = (width as usize, height as usize);
        let rows = self.placement.rows.filter(|&r| r > 0);
        let cols = self.placement.columns.filter(|&c| c > 0);
        let cut = match (rows, cols) {
            (Some(rows), _) => height.saturating_mul(hidden) / rows as usize,
            (None, Some(cols)) => {
                hidden.saturating_mul(cell_h).saturating_mul(width)
                    / (cols as usize).saturating_mul(cell_w)
            }
            (None, None) => hidden
                .saturating_mul(cell_h)
                .saturating_sub((self.placement.y_offset as usize).min(cell_h - 1)),
        };
        cut.min(height)
    }

    /// The source crop as `(x, y, width, height)` in pixels, the whole image
    /// when there is none. `None` when it starts outside the image.
    pub(crate) fn source_rect(&self) -> Option<(usize, usize, usize, usize)> {
        let x = self.placement.source_x as usize;
        let y = self.placement.source_y as usize;
        if x >= self.width || y >= self.height {
            return None;
        }
        let (width, height) = self.effective_source_dims();
        Some((x, y, width as usize, height as usize))
    }

    /// The RGBA pixels the screen shows, with their width and height: the
    /// source crop (`x=`, `y=`, `w=`, `h=`) without the rows that scrolled
    /// off the top. Borrowed unless the crop narrows the image. `None` when
    /// nothing is left.
    pub fn visible_rgba(
        &self,
        fallback_cell: (u32, u32),
    ) -> Option<(usize, usize, std::borrow::Cow<'_, [u8]>)> {
        let (x, y, width, height) = self.source_rect()?;
        let cut = self.hidden_pixel_rows(fallback_cell);
        let rows = height.checked_sub(cut).filter(|&rows| rows > 0)?;
        let stride = self.width.checked_mul(4)?;
        let start = (y + cut).checked_mul(stride)?;
        let data = if width == self.width {
            let end = if y + height == self.height {
                self.pixels.len()
            } else {
                (y + height).checked_mul(stride)?
            };
            std::borrow::Cow::Borrowed(self.pixels.get(start..end)?)
        } else {
            let mut data = Vec::new();
            for row in 0..rows {
                let at = start + row * stride + x * 4;
                data.extend_from_slice(self.pixels.get(at..at + width * 4)?);
            }
            std::borrow::Cow::Owned(data)
        };
        (!data.is_empty()).then_some((width, rows, data))
    }

    /// Calculate how many terminal cells this graphic spans
    ///
    /// An explicit placement footprint wins over pixel-derived sizes. When
    /// only one of `c=`/`r=` is specified, the omitted axis is computed from
    /// the source aspect ratio per the Kitty graphics protocol so the image
    /// is displayed without distortion.
    ///
    /// Each axis is at most [`MAX_IMAGE_DIMENSION`] cells: `c=`/`r=` come from
    /// program output, and callers loop over and add to the result.
    pub fn cell_span(&self, fallback_cell_width: u32, fallback_cell_height: u32) -> (usize, usize) {
        let (cols, rows) = self.unclamped_cell_span(fallback_cell_width, fallback_cell_height);
        (cols.min(MAX_IMAGE_DIMENSION), rows.min(MAX_IMAGE_DIMENSION))
    }

    fn unclamped_cell_span(
        &self,
        fallback_cell_width: u32,
        fallback_cell_height: u32,
    ) -> (usize, usize) {
        let (cell_w, cell_h) = self
            .cell_dimensions
            .unwrap_or((fallback_cell_width, fallback_cell_height));
        let (cell_w, cell_h) = (cell_w.max(1), cell_h.max(1));
        let cols = self.placement.columns.filter(|&c| c > 0);
        let rows = self.placement.rows.filter(|&r| r > 0);

        match (cols, rows) {
            (Some(c), Some(r)) => (c as usize, r as usize),
            (Some(c), None) => {
                let cols = c as usize;
                let (src_w, src_h) = self.effective_source_dims();
                let dest_w = cols as f32 * cell_w as f32;
                let dest_h = dest_w * src_h as f32 / src_w as f32;
                let rows = (dest_h / cell_h as f32).ceil() as usize;
                (cols, rows.max(1))
            }
            (None, Some(r)) => {
                let rows = r as usize;
                let (src_w, src_h) = self.effective_source_dims();
                let dest_h = rows as f32 * cell_h as f32;
                let dest_w = dest_h * src_w as f32 / src_h as f32;
                let cols = (dest_w / cell_w as f32).ceil() as usize;
                (cols.max(1), rows)
            }
            (None, None) => {
                let (src_w, src_h) = self.effective_source_dims();
                let c = src_w
                    .saturating_add(self.placement.x_offset.min(cell_w - 1))
                    .div_ceil(cell_w) as usize;
                let r = src_h
                    .saturating_add(self.placement.y_offset.min(cell_h - 1))
                    .div_ceil(cell_h) as usize;
                (c, r)
            }
        }
    }

    /// Effective source dimensions after applying any crop rectangle.
    ///
    /// Returns the crop width/height when specified; otherwise the full
    /// image dimensions. Zero crop extents extend to the image edge per
    /// the Kitty graphics protocol.
    fn effective_source_dims(&self) -> (u32, u32) {
        let src_x = self.placement.source_x;
        let src_y = self.placement.source_y;
        let img_w = self.width as u32;
        let img_h = self.height as u32;
        let src_w = if self.placement.source_width > 0 {
            self.placement.source_width.min(img_w.saturating_sub(src_x))
        } else {
            img_w.saturating_sub(src_x)
        };
        let src_h = if self.placement.source_height > 0 {
            self.placement
                .source_height
                .min(img_h.saturating_sub(src_y))
        } else {
            img_h.saturating_sub(src_y)
        };
        (src_w.max(1), src_h.max(1))
    }

    /// Get RGBA color at pixel coordinates
    pub fn pixel_at(&self, x: usize, y: usize) -> Option<(u8, u8, u8, u8)> {
        pixel_at_in(&self.pixels, self.width, self.height, x, y)
    }

    /// Alias for pixel_at (compatibility with SixelGraphic API)
    pub fn get_pixel(&self, x: usize, y: usize) -> Option<(u8, u8, u8, u8)> {
        self.pixel_at(x, y)
    }

    /// Sample color for half-block cell rendering
    /// Returns (top_half_rgba, bottom_half_rgba) for the cell at (col, row)
    ///
    /// Rows scrolled off above the screen (`scroll_offset_rows`) are skipped.
    /// The image's own pixels are sampled at the cell size passed, without
    /// the `c=`/`r=` scaling or the source crop of its placement.
    pub fn sample_half_block(
        &self,
        cell_col: usize,
        cell_row: usize,
        cell_width: u32,
        cell_height: u32,
    ) -> Option<HalfBlockColors> {
        sample_half_block_in(
            PlacedPixels::new(
                &self.pixels,
                self.width,
                self.height,
                self.position,
                self.scroll_offset_rows,
            ),
            cell_col,
            cell_row,
            cell_width,
            cell_height,
        )
    }

    /// Get dimensions in terminal cells
    pub fn cell_size(&self, cell_width: u32, cell_height: u32) -> (usize, usize) {
        cell_size_for(self.width, self.height, cell_width, cell_height)
    }

    /// Calculate height in terminal rows
    ///
    /// Delegates to [`cell_span`](Self::cell_span) so the omitted-axis aspect
    /// logic is shared. Callers that don't know cell width pass 0; the stored
    /// cell_dimensions or pixel-derived fallback then takes over.
    pub fn height_in_rows(&self, fallback_cell_width: u32, fallback_cell_height: u32) -> usize {
        self.cell_span(fallback_cell_width, fallback_cell_height).1
    }
}

/// Global counter for unique graphic IDs
static GRAPHIC_ID_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Generate a unique graphic placement ID
pub fn next_graphic_id() -> u64 {
    GRAPHIC_ID_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Kitty image id to width, height and pixels.
type SharedImages = HashMap<u32, (usize, usize, Arc<Vec<u8>>)>;

/// Centralized graphics storage supporting image reuse
#[derive(Debug, Default)]
pub struct GraphicsStore {
    /// Kitty shared images: image_id -> (width, height, pixel_data)
    shared_images: Tracked<SharedImages>,

    /// All active placements (visible area), of both screens: those of the
    /// hidden screen first, then those of `active_buffer`
    placements: Tracked<Vec<TerminalGraphic>>,

    /// The screen in use: its placements are the ones queries return, and
    /// the only ones scrolling and erasing touch
    active_buffer: PlacementBuffer,

    /// Per placement, the index of the ancestor it follows. Built when a
    /// scroll finds the placements reshaped; empty when none is relative.
    roots: Vec<Option<usize>>,

    /// Kept allocation for [`Self::take_root_rows`].
    root_rows: Vec<Option<usize>>,

    /// Virtual placements - prototypes for Unicode placeholder images
    /// Key is (image_id, placement_id)
    virtual_placements: HashMap<(u32, u32), TerminalGraphic>,

    /// Animations indexed by image ID
    animations: Tracked<HashMap<u32, Animation>>,

    /// Graphics in scrollback (keyed by scrollback row)
    scrollback: Tracked<Vec<TerminalGraphic>>,

    /// Distinct buffers of the four containers above
    ledger: PixelLedger,

    /// Current scrollback row counter (incremented when lines scroll off)
    scrollback_position: usize,

    /// Resource limits
    limits: GraphicsLimits,

    /// Count of graphics dropped due to limits
    dropped_count: usize,

    /// How often the ledger was rebuilt from all four containers
    #[cfg(test)]
    ledger_rebuilds: usize,

    /// How often the relative placements were gone through
    #[cfg(test)]
    relative_passes: usize,

    /// How often the families were indexed
    #[cfg(test)]
    link_builds: usize,

    /// Pixel bytes retained by `shared_images` plus `animations`, counted
    /// once per buffer (a frame sharing its image's `Arc` is not re-counted)
    kitty_bytes: usize,

    /// Budget bookkeeping per kitty image ID; the lowest `seq` is evicted first
    kitty_entries: HashMap<u32, KittyEntry>,

    /// Next insertion sequence handed out for `kitty_entries`
    kitty_seq: u64,

    /// Shared aggregate untrusted-output budget (ENH-062). `None` keeps the
    /// store-local caps as the only gates. When set, kitty admissions and
    /// placement insertions additionally require the aggregate to fit, and
    /// the store reconciles its slice to `retained_bytes()` after mutations.
    shared_budget: Option<std::sync::Arc<OutputMemoryBudget>>,
}

/// Budget bookkeeping for one kitty image ID (SEC-001).
#[derive(Debug, Clone, Copy)]
struct KittyEntry {
    /// Insertion sequence; lower is older
    seq: u64,
    /// Bytes this ID contributes to `GraphicsStore::kitty_bytes`
    bytes: usize,
}

impl GraphicsStore {
    /// Create a new graphics store with default limits
    pub fn new() -> Self {
        Self::default()
    }

    /// Create with custom limits
    pub fn with_limits(limits: GraphicsLimits) -> Self {
        Self {
            limits,
            ..Default::default()
        }
    }

    /// The budget untrusted output is charged to, when one is attached.
    pub(crate) fn shared_budget(&self) -> Option<std::sync::Arc<OutputMemoryBudget>> {
        self.shared_budget.clone()
    }

    /// Attach the shared aggregate untrusted-output budget (ENH-062).
    ///
    /// When set, kitty admissions and placement insertions additionally
    /// require the aggregate to fit, and the store reconciles its slice of
    /// the budget to [`retained_bytes`](Self::retained_bytes) after
    /// mutations. Call (again) whenever the store is replaced wholesale,
    /// e.g. after the RIS store swap.
    pub fn set_shared_budget(&mut self, budget: std::sync::Arc<OutputMemoryBudget>) {
        self.shared_budget = Some(budget);
    }

    /// Unique pixel bytes retained across shared kitty images, animation
    /// frames, visible placements, and scrollback graphics. Buffers shared
    /// between an image and its placements count once (SEC-001's dedup rule
    /// extended store-wide). This is the store's slice of the shared
    /// aggregate budget.
    pub fn retained_bytes(&self) -> usize {
        let mut seen = std::collections::HashSet::new();
        let mut total = 0usize;
        let mut count = |buf: &std::sync::Arc<Vec<u8>>| {
            if seen.insert(std::sync::Arc::as_ptr(buf)) {
                total = total.saturating_add(buf.len());
            }
        };
        for (_, _, pixels) in self.shared_images.values() {
            count(pixels);
        }
        for anim in self.animations.values() {
            for frame in anim.frames.values() {
                count(&frame.pixels);
            }
        }
        for g in self.placements.iter().chain(self.scrollback.iter()) {
            count(&g.pixels);
        }
        total
    }

    /// Reconcile the shared budget's graphics slice after a mutation.
    /// Admission checks run before growth, so the reservation always fits;
    /// the release direction saturates.
    pub(super) fn sync_shared_budget(&mut self) {
        if let Some(budget) = self.shared_budget.clone() {
            self.settle_ledger();
            let after = self.ledger.total();
            let current = budget.graphics_bytes();
            if after > current {
                budget.try_reserve(BudgetStore::Graphics, after - current);
            } else if after < current {
                budget.release(BudgetStore::Graphics, current - after);
            }
        }
    }

    /// Rebuild the running totals if a container changed without telling
    /// them.
    fn settle_ledger(&mut self) {
        if !(self.placements.stale
            || self.scrollback.stale
            || self.shared_images.stale
            || self.animations.stale)
        {
            return;
        }
        #[cfg(test)]
        {
            self.ledger_rebuilds += 1;
        }
        self.ledger.clear();
        for g in self.placements.iter().chain(self.scrollback.iter()) {
            self.ledger.place(&g.pixels);
        }
        for (_, _, pixels) in self.shared_images.values() {
            self.ledger.keep(pixels);
        }
        for anim in self.animations.values() {
            for frame in anim.frames.values() {
                self.ledger.keep(&frame.pixels);
            }
        }
        self.placements.stale = false;
        self.scrollback.stale = false;
        self.shared_images.stale = false;
        self.animations.stale = false;
    }

    #[cfg(test)]
    pub(crate) fn ledger_rebuilds(&self) -> usize {
        self.ledger_rebuilds
    }

    /// The placement of `screen` to evict for room, and whether a child hangs
    /// from it: the oldest that neither another placement nor `incoming`
    /// names as its parent, else the oldest. Never `spare`.
    fn eviction_victim(
        &self,
        screen: PlacementBuffer,
        incoming: Option<&TerminalGraphic>,
        spare: Option<u64>,
    ) -> Option<(usize, bool)> {
        let candidate = |g: &TerminalGraphic| g.placement.buffer == screen && Some(g.id) != spare;
        let oldest = self.placements.iter().position(candidate)?;
        // The names children give, each with whether its parent was met.
        let mut wanted: Vec<((u32, u32), bool)> = self
            .placements
            .iter()
            .chain(incoming)
            .filter(|g| g.placement.buffer == screen)
            .filter_map(|child| Some((relative::parent_key(child)?, false)))
            .collect();
        if wanted.is_empty() {
            return Some((oldest, false));
        }
        wanted.sort_unstable();
        wanted.dedup();
        // The first placement answering to a name is the parent.
        let mut first = |name: (u32, u32)| match wanted.binary_search_by_key(&name, |w| w.0) {
            Ok(at) => !std::mem::replace(&mut wanted[at].1, true),
            Err(_) => false,
        };
        for (at, g) in self.placements.iter().enumerate() {
            if g.placement.buffer != screen {
                continue;
            }
            let mut parent = false;
            if let Some(image) = g.kitty_image_id {
                parent = first((image, 0));
                if let Some(placement) = g.kitty_placement_id.filter(|&p| p != 0) {
                    parent |= first((image, placement));
                }
            }
            if !parent && candidate(g) {
                return Some((at, false));
            }
        }
        Some((oldest, true))
    }

    /// Remove [`Self::eviction_victim`], if there is one: whether a child
    /// hung from it.
    fn evict_placement(
        &mut self,
        screen: PlacementBuffer,
        incoming: Option<&TerminalGraphic>,
        spare: Option<u64>,
    ) -> Option<bool> {
        let (at, parent) = self.eviction_victim(screen, incoming, spare)?;
        self.settle_ledger();
        let removed = self.placements.recorded().remove(at);
        self.ledger.unplace(&removed.pixels);
        Some(parent)
    }

    /// Evict for the byte budget, which is store-wide: from the screen in
    /// use first, then from the hidden one, never the newest placement.
    fn evict_for_bytes(&mut self) -> Option<bool> {
        let newest = self.newest_placement();
        let hidden = match self.active_buffer {
            PlacementBuffer::Primary => PlacementBuffer::Alternate,
            PlacementBuffer::Alternate => PlacementBuffer::Primary,
        };
        self.evict_placement(self.active_buffer, None, newest)
            .or_else(|| self.evict_placement(hidden, None, newest))
    }

    fn screen_count(&self, screen: PlacementBuffer) -> usize {
        let of_screen = |g: &&TerminalGraphic| g.placement.buffer == screen;
        self.placements.iter().filter(of_screen).count()
    }

    /// Hold each screen to `max_graphics_count`, returning how many left.
    fn enforce_count_limit(&mut self) -> usize {
        let mut evicted = 0;
        for screen in [PlacementBuffer::Primary, PlacementBuffer::Alternate] {
            let excess = self
                .screen_count(screen)
                .saturating_sub(self.limits.max_graphics_count);
            for _ in 0..excess {
                evicted += usize::from(self.evict_placement(screen, None, None).is_some());
            }
        }
        evicted
    }

    /// Remove the one placement [`Self::evict_for_bytes`] leaves.
    fn remove_newest_placement(&mut self) {
        let newest = self.newest_placement();
        self.retain_placements(|g| Some(g.id) != newest);
    }

    /// The last placement made, which the byte budget never takes.
    fn newest_placement(&self) -> Option<u64> {
        self.placements.iter().map(|g| g.id).max()
    }

    /// Whether a child hung from it.
    fn remove_oldest_scrollback(&mut self) -> bool {
        self.settle_ledger();
        let removed = self.scrollback.recorded().remove(0);
        self.ledger.unplace(&removed.pixels);
        self.has_child(&removed)
    }

    /// Drop the placements `keep` refuses, entering each removal in the
    /// ledger so that the stored images are not recounted.
    fn retain_placements(&mut self, mut keep: impl FnMut(&mut TerminalGraphic) -> bool) {
        self.settle_ledger();
        let ledger = &mut self.ledger;
        // `keep` may move a placement but not rename it.
        let placements = self.placements.moved();
        let before = placements.len();
        placements.retain_mut(|g| {
            let kept = keep(g);
            if !kept {
                ledger.unplace(&g.pixels);
            }
            kept
        });
        if placements.len() < before {
            self.placements.reshaped = true;
            self.sync_shared_budget();
            self.settle_relatives();
        }
    }

    /// Drop the placements of either screen that start at or below row
    /// `rows`, whose lines a resize cut off.
    pub(crate) fn drop_placements_from_row(&mut self, rows: usize) {
        self.retain_placements(|g| g.position.1 < rows);
    }

    /// Drop the Sixel and iTerm2 placements of the screen in use whose
    /// visible cells `erased` covers. It is given the first and the last of
    /// them as `(row, col)` on a screen of `size` `(cols, rows)`. Kitty
    /// images are not tied to the cells: their protocol deletes them.
    pub(crate) fn erase_inline_placements(
        &mut self,
        (cols, rows): (usize, usize),
        erased: impl Fn((usize, usize), (usize, usize)) -> bool,
    ) {
        let screen = self.active_buffer;
        self.retain_placements(|g| {
            if g.protocol == GraphicProtocol::Kitty || g.placement.buffer != screen {
                return true;
            }
            let (col, row) = g.position;
            let (width, height) = g.cell_span(1, 2);
            let shown = height.saturating_sub(g.scroll_offset_rows);
            if shown == 0 || col >= cols || row >= rows {
                return true;
            }
            let last = (
                (row + shown - 1).min(rows - 1),
                (col + width.max(1) - 1).min(cols - 1),
            );
            !erased((row, col), last)
        });
    }

    /// [`Self::retain_placements`] for the scrollback.
    fn retain_scrollback(&mut self, mut keep: impl FnMut(&TerminalGraphic) -> bool) {
        self.settle_ledger();
        let ledger = &mut self.ledger;
        let scrollback = self.scrollback.recorded();
        let before = scrollback.len();
        scrollback.retain(|g| {
            let kept = keep(g);
            if !kept {
                ledger.unplace(&g.pixels);
            }
            kept
        });
        if scrollback.len() < before {
            self.sync_shared_budget();
            self.settle_relatives();
        }
    }

    /// Add a graphic placement.
    ///
    /// Kitty placements with explicit nonzero image and placement IDs are
    /// upserts: redisplaying the same pair replaces it in place. A zero
    /// placement ID is intentionally non-unique and always coexists.
    pub fn add_graphic(&mut self, graphic: TerminalGraphic) {
        // The upsert path swaps pixel buffers too, so the shared budget
        // reconciles there as well (ENH-062).
        if let (Some(image_id), Some(placement_id)) =
            (graphic.kitty_image_id, graphic.kitty_placement_id)
        {
            if image_id != 0 && placement_id != 0 {
                if let Some(index) = self.placements.iter().position(|existing| {
                    existing.kitty_image_id == Some(image_id)
                        && existing.kitty_placement_id == Some(placement_id)
                        && existing.placement.buffer == graphic.placement.buffer
                }) {
                    self.settle_ledger();
                    self.ledger.place(&graphic.pixels);
                    let old = std::mem::replace(&mut self.placements.recorded()[index], graphic);
                    self.ledger.unplace(&old.pixels);
                    self.sync_shared_budget();
                    // Not settled here: `Terminal::add_placement` calls
                    // `settle_children_of` next.
                    return;
                }
            }
        }

        let mut parted = false;
        // Herdr replay dedup is handled by the retransmit-delete in
        // store_kitty_image (spec-mandated); no position-based heuristic here.
        let screen = graphic.placement.buffer;
        if self.screen_count(screen) >= self.limits.max_graphics_count {
            parted = self.evict_placement(screen, Some(&graphic), None) == Some(true);
            self.dropped_count += 1;
        }
        self.settle_ledger();
        self.ledger.place(&graphic.pixels);
        let at = if graphic.placement.buffer == self.active_buffer {
            self.placements.len()
        } else {
            self.active_start()
        };
        self.placements.recorded().insert(at, graphic);
        parted |= self.enforce_placement_budget();
        self.sync_shared_budget();
        // Not otherwise: an import adds a child before its parent.
        if parted {
            self.settle_relatives();
        }
    }

    /// Pixel bytes held by visible and scrollback placements, counting a
    /// buffer shared by several placements once.
    pub fn placement_retained_bytes(&self) -> usize {
        let mut seen = std::collections::HashSet::new();
        self.placements
            .iter()
            .chain(self.scrollback.iter())
            .filter(|g| seen.insert(Arc::as_ptr(&g.pixels)))
            .fold(0usize, |acc, g| acc.saturating_add(g.pixels.len()))
    }

    /// Hold placement pixel bytes to `max_total_memory` (SEC-001): evict the
    /// oldest scrollback graphic first, then a visible placement as
    /// [`Self::evict_for_bytes`] picks it, never the newest placement. Kept separate from the kitty image budget,
    /// so the store's worst case is twice `max_total_memory`.
    fn enforce_placement_budget(&mut self) -> bool {
        let mut parted = false;
        let budget = self.limits.max_total_memory;
        self.settle_ledger();
        while self.ledger.placed() > budget {
            if !self.scrollback.is_empty() {
                parted |= self.remove_oldest_scrollback();
            } else {
                match self.evict_for_bytes() {
                    Some(parent) => parted |= parent,
                    None => break,
                }
            }
            self.dropped_count += 1;
        }
        // Aggregate gate (ENH-062): when other stores' bytes fill the shared
        // total, shed oldest scrollback then placements until it fits.
        if let Some(aggregate) = self.shared_budget.clone() {
            while !aggregate.admits(0) && self.placements.len() + self.scrollback.len() > 0 {
                if !self.scrollback.is_empty() {
                    parted |= self.remove_oldest_scrollback();
                } else {
                    match self.evict_for_bytes() {
                        Some(parent) => parted |= parent,
                        // Only the newest is left, and it does not fit either.
                        None => self.remove_newest_placement(),
                    }
                }
                self.dropped_count += 1;
                self.sync_shared_budget();
            }
        }
        parted
    }

    /// Remove a graphic by ID
    pub fn remove_graphic(&mut self, id: u64) {
        self.retain_placements(|g| g.id != id);
    }

    /// Remove a graphic by ID from the placements and the scrollback, for
    /// a host that enforces its own image storage limit and evicts the
    /// oldest images wherever they are ([`Self::remove_graphic`] only
    /// reaches the placements on screen).
    ///
    /// Kitty state keyed by that image id survives the removal: the shared
    /// image and any animation keep their pixels in the store (still
    /// counted against the budget) until the kitty delete path
    /// ([`Self::free_kitty_data`], the `a=d,d=I` handler) or budget
    /// eviction drops the id.
    pub fn remove_graphic_everywhere(&mut self, id: u64) {
        self.retain_scrollback(|g| g.id != id);
        self.retain_placements(|g| g.id != id);
    }

    /// Rebase scrollback graphics anchors after `excess` oldest scrollback
    /// lines were dropped at once (a scrollback-capacity shrink): graphics
    /// anchored on a dropped line are removed, survivors shift up by
    /// `excess`. The normal scroll path rebases these anchors one line at a
    /// time; this is its bulk counterpart.
    pub fn rebase_scrollback_after_shrink(&mut self, excess: usize) {
        if excess == 0 {
            return;
        }
        self.retain_scrollback(|g| g.scrollback_row.is_none_or(|row| row >= excess));
        for graphic in self.scrollback.recorded() {
            if let Some(row) = graphic.scrollback_row.as_mut() {
                *row -= excess;
            }
        }
    }

    /// Move each history image to where a reflow put its line: `follow` maps
    /// the old anchor to the new one, `None` when the line left the buffer.
    pub(crate) fn reflow_scrollback(&mut self, follow: impl Fn(usize) -> Option<usize>) {
        self.retain_scrollback(|g| g.scrollback_row.is_none_or(|row| follow(row).is_some()));
        for graphic in self.scrollback.recorded() {
            graphic.scrollback_row = graphic.scrollback_row.and_then(&follow);
        }
    }

    /// The `(row, rows)` each primary placement shows of a screen `screen`
    /// rows high.
    pub(crate) fn primary_rows(&self, screen: usize) -> Vec<(usize, usize)> {
        self.placements_of_both_screens()
            .iter()
            .filter(|g| g.placement.buffer == PlacementBuffer::Primary && g.position.1 < screen)
            .map(|g| {
                let row = g.position.1;
                let shown = g.height_in_rows(1, 2).saturating_sub(g.scroll_offset_rows);
                (row, shown.min(screen - row))
            })
            .collect()
    }

    /// Move the primary placements to where a reflow put the screen rows
    /// they start on: `rows[old]` is the new row, negative above the screen,
    /// which adds to the rows the image has already lost.
    pub(crate) fn follow_primary_rows(&mut self, rows: &[isize]) {
        for graphic in self.placements.recorded() {
            if graphic.placement.buffer != PlacementBuffer::Primary {
                continue;
            }
            let Some(&row) = rows.get(graphic.position.1) else {
                continue;
            };
            graphic.position.1 = row.max(0) as usize;
            graphic.scroll_offset_rows = graphic
                .scroll_offset_rows
                .saturating_add(row.min(0).unsigned_abs());
        }
        self.settle_relatives();
    }

    /// Move images between the screen and the history after a resize moved
    /// lines across that boundary. `history` is the primary scrollback
    /// length now, `keeps` whether departing lines are kept at all. An image
    /// with a row on screen is a placement, one wholly above it is history.
    pub(crate) fn exchange_with_history(&mut self, history: usize, keeps: bool) {
        self.settle_ledger();
        let mut returning = Vec::new();
        self.scrollback.recorded().retain_mut(|g| {
            let Some(anchor) = g.scrollback_row else {
                return true;
            };
            let top = anchor as isize - history as isize;
            if top + g.height_in_rows(1, 2) as isize <= 0 {
                return true;
            }
            let mut entry = g.clone();
            entry.position.1 = top.max(0) as usize;
            entry.scroll_offset_rows = (-top).max(0) as usize;
            entry.scrollback_row = None;
            returning.push(entry);
            false
        });
        let mut leaving = Vec::new();
        self.placements.recorded().retain_mut(|g| {
            let hidden = g.scroll_offset_rows;
            if g.placement.buffer != PlacementBuffer::Primary || hidden < g.height_in_rows(1, 2) {
                return true;
            }
            // A line trimmed off the history takes its image along.
            let anchor = (history + g.position.1).checked_sub(hidden);
            let mut entry = g.clone();
            entry.scrollback_row = anchor;
            leaving.push(entry);
            false
        });
        // A placement made again under the same ids replaces the old one.
        let ledger = &mut self.ledger;
        let placements = &self.placements;
        returning.retain(|g| {
            let pair = (g.kitty_image_id, g.kitty_placement_id);
            let replaced = matches!(pair, (Some(i), Some(p)) if i != 0 && p != 0)
                && placements.iter().any(|newer| {
                    newer.placement.buffer == PlacementBuffer::Primary
                        && (newer.kitty_image_id, newer.kitty_placement_id) == pair
                });
            if replaced {
                ledger.unplace(&g.pixels);
            }
            !replaced
        });
        if returning.is_empty() && leaving.is_empty() {
            self.sync_shared_budget();
            return;
        }
        // Older than what stayed on screen: ahead of the primary group.
        let at = if self.active_buffer == PlacementBuffer::Primary {
            self.active_start()
        } else {
            0
        };
        for entry in returning {
            let primary = |g: &TerminalGraphic| g.placement.buffer == PlacementBuffer::Primary;
            let behind = self.placements[at..]
                .iter()
                .position(|g| !primary(g) || g.id > entry.id)
                .map_or(self.placements.len(), |n| at + n);
            self.placements.recorded().insert(behind, entry);
        }
        for entry in leaving {
            if !keeps || (entry.scrollback_row.is_none() && !self.holds_child(&entry)) {
                self.ledger.unplace(&entry.pixels);
                continue;
            }
            self.scrollback.recorded().push(entry);
        }
        while self.scrollback.len() > self.limits.max_scrollback_graphics {
            self.remove_oldest_scrollback();
        }
        self.dropped_count += self.enforce_count_limit();
        self.sync_shared_budget();
        self.settle_relatives();
    }

    /// Move the on-screen placements with their lines after an xterm-style
    /// resize moved each buffer's lines (`Grid::resize_xterm`). Each placement
    /// follows its own buffer ([`ImagePlacement::buffer`]): `primary_row` maps
    /// a primary placement's top edge, `alternate_row` an alternate
    /// placement's — a screen row, negative while the image's top has
    /// scrolled above the screen, to its row after the resize.
    pub fn move_placements(
        &mut self,
        mut primary_row: impl FnMut(isize) -> isize,
        mut alternate_row: impl FnMut(isize) -> isize,
    ) {
        for graphic in self.placements.recorded() {
            let top = graphic.position.1 as isize - graphic.scroll_offset_rows as isize;
            let moved = match graphic.placement.buffer {
                PlacementBuffer::Primary => primary_row(top),
                PlacementBuffer::Alternate => alternate_row(top),
            };
            graphic.position.1 = moved.max(0) as usize;
            graphic.scroll_offset_rows = (-moved).max(0) as usize;
        }
        self.settle_relatives();
    }

    /// Where the active screen's placements start.
    fn active_start(&self) -> usize {
        self.placements
            .partition_point(|g| g.placement.buffer != self.active_buffer)
    }

    /// The screen whose placements are in use.
    pub(crate) fn active_buffer(&self) -> PlacementBuffer {
        self.active_buffer
    }

    /// Follow a screen switch.
    pub(crate) fn set_active_buffer(&mut self, buffer: PlacementBuffer) {
        self.active_buffer = buffer;
        // A stable sort, so each screen keeps its draw order.
        self.placements
            .recorded()
            .sort_by_key(|g| g.placement.buffer == buffer);
    }

    /// Drop the placements of one screen, which was erased.
    pub(crate) fn clear_buffer(&mut self, buffer: PlacementBuffer) {
        self.retain_placements(|g| g.placement.buffer != buffer);
    }

    /// The placements of both screens, those of the active one last.
    pub(crate) fn placements_of_both_screens(&self) -> &[TerminalGraphic] {
        &self.placements
    }

    /// The placement with internal id `id`, on either screen.
    pub fn placement_by_id(&self, id: u64) -> Option<&TerminalGraphic> {
        self.placements.iter().find(|g| g.id == id)
    }

    /// Get the active screen's graphics at a specific row
    pub fn graphics_at_row(&self, row: usize) -> Vec<&TerminalGraphic> {
        self.all_graphics()
            .iter()
            .filter(|g| {
                let start_row = g.position.1;
                let end_row =
                    start_row + g.height_in_rows(1, 2).saturating_sub(g.scroll_offset_rows);
                row >= start_row && row < end_row
            })
            .collect()
    }

    /// Get all graphics on the active screen
    pub fn all_graphics(&self) -> &[TerminalGraphic] {
        &self.placements[self.active_start()..]
    }

    /// All graphics promoted to scrollback, oldest first
    pub fn scrollback_entries(&self) -> &Vec<TerminalGraphic> {
        &self.scrollback
    }

    /// Get mutable access to the graphics of both screens. Leave each one's
    /// [`ImagePlacement::buffer`] as it is.
    pub fn all_graphics_mut(&mut self) -> &mut Vec<TerminalGraphic> {
        &mut self.placements
    }

    /// Get the number of graphics on the active screen
    pub fn graphics_count(&self) -> usize {
        self.all_graphics().len()
    }

    /// Get count of graphics dropped due to limits
    pub fn dropped_count(&self) -> usize {
        self.dropped_count
    }

    /// Get current limits
    pub fn limits(&self) -> &GraphicsLimits {
        &self.limits
    }

    /// Set maximum graphics count
    pub fn set_max_graphics(&mut self, max: usize) {
        self.limits.max_graphics_count = max;
        // Enforce new limit
        self.enforce_count_limit();
        self.settle_relatives();
    }

    /// Clear all graphics
    pub fn clear(&mut self) {
        self.retain_placements(|_| false);
    }

    // --- Kitty image management ---

    /// Store a Kitty image for later reuse
    ///
    /// The store-wide `max_total_memory` budget and the `MAX_KITTY_IMAGES`
    /// count cap are enforced here: older kitty image IDs are evicted to
    /// make room, and an image that cannot fit on its own is dropped
    /// (counted in [`dropped_count`](Self::dropped_count)).
    pub fn store_kitty_image(
        &mut self,
        image_id: u32,
        width: usize,
        height: usize,
        pixels: Vec<u8>,
    ) {
        self.store_kitty_image_shared(image_id, width, height, Arc::new(pixels));
    }

    /// [`store_kitty_image`](Self::store_kitty_image) for a buffer that is
    /// already shared (an animation's first frame), so it is retained and
    /// budgeted once.
    pub(crate) fn store_kitty_image_shared(
        &mut self,
        image_id: u32,
        width: usize,
        height: usize,
        pixels: Arc<Vec<u8>>,
    ) {
        // Kitty spec (lines 547-550): retransmitting an existing image ID
        // deletes the old image and all its placements before storing new data.
        if self.shared_images.contains_key(&image_id) {
            self.settle_ledger();
            let ledger = &mut self.ledger;
            let mut kept = |g: &TerminalGraphic| {
                let kept = g.kitty_image_id != Some(image_id);
                if !kept {
                    ledger.unplace(&g.pixels);
                }
                kept
            };
            self.placements.recorded().retain(&mut kept);
            self.scrollback.recorded().retain(&mut kept);
            self.virtual_placements
                .retain(|(img_id, _), _| *img_id != image_id);
            self.drop_animation(image_id);
            self.drop_shared_image(image_id);
            self.resync_kitty_entry(image_id);
            let names_it = |g: &TerminalGraphic| g.parent_image_id == Some(image_id);
            if self.placements.iter().any(names_it) {
                self.settle_relatives();
            }
        }
        let already_retained = self.animations.get(&image_id).is_some_and(|anim| {
            anim.frames
                .values()
                .any(|frame| Arc::ptr_eq(&frame.pixels, &pixels))
        });
        let incoming = if already_retained { 0 } else { pixels.len() };
        if !self.make_kitty_room(image_id, incoming) {
            self.dropped_count += 1;
            debug_log!(
                "GRAPHICS",
                "Dropped kitty image_id={}: {} bytes exceed the {} byte store budget",
                image_id,
                incoming,
                self.limits.max_total_memory
            );
            return;
        }
        self.settle_ledger();
        self.ledger.keep(&pixels);
        let old = self
            .shared_images
            .recorded()
            .insert(image_id, (width, height, pixels));
        if let Some((_, _, old)) = old {
            self.ledger.release(&old);
        }
        self.resync_kitty_entry(image_id);
        self.sync_shared_budget();
    }

    /// Get a stored Kitty image
    pub fn get_kitty_image(&self, image_id: u32) -> Option<(usize, usize, Arc<Vec<u8>>)> {
        self.shared_images.get(&image_id).cloned()
    }

    /// Take an image's stored data out of the store and the ledger.
    fn drop_shared_image(&mut self, image_id: u32) -> bool {
        self.settle_ledger();
        let Some((_, _, pixels)) = self.shared_images.recorded().remove(&image_id) else {
            return false;
        };
        self.ledger.release(&pixels);
        true
    }

    /// [`Self::drop_shared_image`] for its animation.
    fn drop_animation(&mut self, image_id: u32) -> bool {
        self.settle_ledger();
        let Some(animation) = self.animations.recorded().remove(&image_id) else {
            return false;
        };
        for frame in animation.frames.values() {
            self.ledger.release(&frame.pixels);
        }
        true
    }

    /// Remove a Kitty image
    pub fn remove_kitty_image(&mut self, image_id: u32) {
        self.drop_shared_image(image_id);
        self.resync_kitty_entry(image_id);
        self.sync_shared_budget();
    }

    /// Pixel bytes currently retained by stored kitty images and animation
    /// frames (the quantity bounded by `max_total_memory`).
    pub fn kitty_retained_bytes(&self) -> usize {
        self.kitty_bytes
    }

    /// Bytes one kitty image ID retains: its shared image plus every
    /// animation frame that does not share that image's buffer.
    fn kitty_id_bytes(&self, image_id: u32) -> usize {
        let shared = self.shared_images.get(&image_id).map(|(_, _, p)| p);
        let mut bytes = shared.map_or(0, |p| p.len());
        if let Some(anim) = self.animations.get(&image_id) {
            for frame in anim.frames.values() {
                if !shared.is_some_and(|p| Arc::ptr_eq(p, &frame.pixels)) {
                    bytes = bytes.saturating_add(frame.pixels.len());
                }
            }
        }
        bytes
    }

    /// Recompute one image ID's contribution to `kitty_bytes` after its
    /// shared image or animation changed (or vanished).
    fn resync_kitty_entry(&mut self, image_id: u32) {
        let old = self.kitty_entries.get(&image_id).map_or(0, |e| e.bytes);
        self.kitty_bytes = self.kitty_bytes.saturating_sub(old);
        if !self.shared_images.contains_key(&image_id) && !self.animations.contains_key(&image_id) {
            self.kitty_entries.remove(&image_id);
            return;
        }
        let bytes = self.kitty_id_bytes(image_id);
        self.kitty_bytes = self.kitty_bytes.saturating_add(bytes);
        let next_seq = &mut self.kitty_seq;
        self.kitty_entries
            .entry(image_id)
            .or_insert_with(|| {
                let seq = *next_seq;
                *next_seq += 1;
                KittyEntry { seq, bytes: 0 }
            })
            .bytes = bytes;
    }

    /// Drop a kitty image ID's shared image and animation. Placements keep
    /// their own `Arc` and stay visible until they are replaced or deleted.
    fn evict_kitty_id(&mut self, image_id: u32) {
        self.drop_shared_image(image_id);
        self.drop_animation(image_id);
        self.resync_kitty_entry(image_id);
        self.dropped_count += 1;
        debug_log!(
            "GRAPHICS",
            "Evicted kitty image_id={} to stay within the store budget",
            image_id
        );
    }

    /// Evict the oldest kitty image IDs (never `protect`) until `incoming`
    /// more bytes fit the memory budget and a new ID fits the count cap.
    /// Returns false when `protect`'s bytes plus `incoming` alone exceed
    /// the budget.
    fn make_kitty_room(&mut self, protect: u32, incoming: usize) -> bool {
        let budget = self.limits.max_total_memory;
        let protected_bytes = self.kitty_entries.get(&protect).map_or(0, |e| e.bytes);
        if protected_bytes.saturating_add(incoming) > budget {
            return false;
        }
        // Aggregate gate (ENH-062): the protected image plus the incoming
        // bytes must fit under the shared total even after every other
        // store releases, since other stores' bytes cannot be evicted here.
        if let Some(aggregate) = self.shared_budget.clone() {
            let foreign = aggregate.used() - aggregate.graphics_bytes();
            if protected_bytes.saturating_add(incoming) + foreign > aggregate.total() {
                return false;
            }
        }
        let is_new = !self.kitty_entries.contains_key(&protect);
        while self.kitty_bytes.saturating_add(incoming) > budget
            || (is_new && self.kitty_entries.len() >= MAX_KITTY_IMAGES)
        {
            let Some(oldest) = self
                .kitty_entries
                .iter()
                .filter(|(id, _)| **id != protect)
                .min_by_key(|(_, e)| e.seq)
                .map(|(id, _)| *id)
            else {
                break;
            };
            self.evict_kitty_id(oldest);
        }
        // Aggregate eviction loop: release kitty bytes until the incoming
        // bytes fit the shared total (ENH-062).
        if let Some(aggregate) = self.shared_budget.clone() {
            while !aggregate.admits(incoming) {
                let Some(oldest) = self
                    .kitty_entries
                    .iter()
                    .filter(|(id, _)| **id != protect)
                    .min_by_key(|(_, e)| e.seq)
                    .map(|(id, _)| *id)
                else {
                    break;
                };
                self.evict_kitty_id(oldest);
                self.sync_shared_budget();
            }
            if !aggregate.admits(incoming) {
                return false;
            }
        }
        true
    }

    /// Delete graphics by Kitty criteria
    pub fn delete_kitty_graphics(&mut self, image_id: Option<u32>, placement_id: Option<u32>) {
        self.retain_placements(|g| {
            if g.protocol != GraphicProtocol::Kitty {
                return true;
            }
            if let Some(iid) = image_id {
                if g.kitty_image_id != Some(iid) {
                    return true;
                }
            }
            if let Some(pid) = placement_id {
                if g.kitty_placement_id != Some(pid) {
                    return true;
                }
            }
            // Matches criteria, remove it
            false
        });

        // Also delete from virtual placements if criteria match
        if let Some(iid) = image_id {
            self.drop_virtual_placements(|img, pid| {
                img == iid && placement_id.is_none_or(|wanted| wanted == pid)
            });
        }
        self.sync_shared_budget();
    }

    /// Drop the virtual placements `gone` picks by image and placement id,
    /// and settle only when a placement names one of them as its parent.
    fn drop_virtual_placements(&mut self, gone: impl Fn(u32, u32) -> bool) {
        let mut removed = std::collections::HashSet::new();
        self.virtual_placements.retain(|&(image, placement), _| {
            let kept = !gone(image, placement);
            if !kept {
                // A child may name its parent by image alone.
                removed.extend([(image, placement), (image, 0)]);
            }
            kept
        });
        let orphaned = !removed.is_empty()
            && self.placements.iter().any(|child| {
                child.parent_image_id.is_some_and(|parent| {
                    removed.contains(&(parent, child.parent_placement_id.unwrap_or(0)))
                })
            });
        if orphaned {
            self.settle_relatives();
        }
    }

    /// Free the stored data of kitty image ids (shared image plus any
    /// animation), with memory-accounting resync. Placements keep their own
    /// pixel `Arc`s and stay visible until deleted or replaced, and
    /// scrollback copies keep theirs — the spec's "the stored image data is
    /// not deleted if it is still referenced, for example in the scrollback"
    /// falls out of the shared `Arc`. Returns the ids that actually had
    /// stored data.
    pub fn free_kitty_data(&mut self, ids: impl IntoIterator<Item = u32>) -> Vec<u32> {
        let mut freed = Vec::new();
        for id in ids {
            // Both removals run: `||` would keep the frames of a stored image.
            let image = self.drop_shared_image(id);
            let animation = self.drop_animation(id);
            if image || animation {
                freed.push(id);
                self.resync_kitty_entry(id);
            }
        }
        if !freed.is_empty() {
            self.sync_shared_budget();
        }
        freed
    }

    /// Drop an image's animation with all its frames, with memory-accounting
    /// resync. The shared image entry (the static image itself) is kept, so
    /// the image remains displayable — the lowercase `d=f` form. Its live
    /// placements go back to it. Returns whether an animation existed.
    pub fn remove_kitty_animation(&mut self, image_id: u32) -> bool {
        if self.drop_animation(image_id) {
            self.resync_kitty_entry(image_id);
            if let Some((_, _, root)) = self.shared_images.get(&image_id) {
                let root = root.clone();
                self.show_kitty_pixels(image_id, &root);
            }
            self.sync_shared_budget();
            true
        } else {
            false
        }
    }

    // --- Virtual placements ---

    /// Add or update a virtual placement
    pub fn add_virtual_placement(&mut self, mut graphic: TerminalGraphic) {
        graphic.is_virtual = true;
        let image_id = graphic.kitty_image_id.unwrap_or(0);
        let placement_id = graphic.kitty_placement_id.unwrap_or(0);
        let key = (image_id, placement_id);
        if !self.virtual_placements.contains_key(&key)
            && self.virtual_placements.len() >= MAX_VIRTUAL_PLACEMENTS
        {
            self.dropped_count += 1;
            debug_log!(
                "GRAPHICS",
                "Dropped virtual placement image_id={} placement_id={}: cap {} reached",
                image_id,
                placement_id,
                MAX_VIRTUAL_PLACEMENTS
            );
            return;
        }
        self.virtual_placements.insert(key, graphic);
    }

    /// Get a virtual placement
    pub fn get_virtual_placement(
        &self,
        image_id: u32,
        placement_id: u32,
    ) -> Option<&TerminalGraphic> {
        self.virtual_placements.get(&(image_id, placement_id))
    }

    /// Get all virtual placements
    pub fn all_virtual_placements(&self) -> &HashMap<(u32, u32), TerminalGraphic> {
        &self.virtual_placements
    }

    // --- Animation management ---

    /// Create or get animation for an image
    pub fn get_or_create_animation(
        &mut self,
        image_id: u32,
        default_delay_ms: u32,
    ) -> &mut Animation {
        self.animations
            .entry(image_id)
            .or_insert_with(|| Animation::new(image_id, default_delay_ms))
    }

    /// Get animation for an image
    pub fn get_animation(&self, image_id: u32) -> Option<&Animation> {
        self.animations.get(&image_id)
    }

    /// Get mutable animation for an image
    pub fn get_animation_mut(&mut self, image_id: u32) -> Option<&mut Animation> {
        self.animations.get_mut(&image_id)
    }

    /// Add a frame to an animation
    ///
    /// Bounded by `MAX_ANIMATION_FRAMES` per animation (a new frame number
    /// past the cap is dropped; an existing one is still replaced) and by
    /// the store-wide `max_total_memory` budget, which evicts older kitty
    /// image IDs first.
    pub fn add_animation_frame(&mut self, image_id: u32, frame: AnimationFrame) {
        let frame_num = frame.frame_number;
        if self.animations.get(&image_id).is_some_and(|anim| {
            anim.frames.len() >= MAX_ANIMATION_FRAMES && !anim.frames.contains_key(&frame_num)
        }) {
            self.dropped_count += 1;
            debug_log!(
                "GRAPHICS",
                "Dropped animation frame {} for image_id={}: {} frame cap reached",
                frame_num,
                image_id,
                MAX_ANIMATION_FRAMES
            );
            return;
        }
        if !self.make_kitty_room(image_id, frame.pixels.len()) {
            // Making room may have evicted other ids before giving up.
            self.sync_shared_budget();
            self.dropped_count += 1;
            debug_log!(
                "GRAPHICS",
                "Dropped animation frame {} for image_id={}: store budget {} exceeded",
                frame_num,
                image_id,
                self.limits.max_total_memory
            );
            return;
        }
        // The protocol default frame gap is 40 ms.
        let default_delay = frame.delay_ms.max(40);
        self.settle_ledger();
        let anim = self
            .animations
            .recorded()
            .entry(image_id)
            .or_insert_with(|| Animation::new(image_id, default_delay));
        if let Some(old) = anim.frames.get(&frame_num) {
            self.ledger.release(&old.pixels);
        }
        self.ledger.keep(&frame.pixels);
        anim.add_frame(frame);
        debug_info!(
            "GRAPHICS",
            "Added animation frame {} to image_id={} (total frames: {})",
            frame_num,
            image_id,
            anim.frame_count()
        );
        self.resync_kitty_entry(image_id);
        self.sync_shared_budget();
    }

    /// Apply animation control to an image
    pub fn control_animation(&mut self, image_id: u32, control: AnimationControl) {
        if let Some(anim) = self.animations.recorded().get_mut(&image_id) {
            anim.apply_control(control);
        }
    }

    /// Set loop count for an animation
    pub fn set_animation_loops(&mut self, image_id: u32, loop_count: u32) {
        if let Some(anim) = self.animations.recorded().get_mut(&image_id) {
            anim.set_loops(loop_count);
        }
    }

    /// Update all animations and return list of image IDs that changed frames
    ///
    /// This method advances animation frames based on timing and updates the pixel data
    /// in all placements associated with animated images.
    pub fn update_animations(&mut self) -> Vec<u32> {
        self.settle_ledger();
        let mut changed = Vec::new();
        // A tick moves playback state only; the buffers it swaps are entered
        // in the ledger here.
        for (image_id, anim) in self.animations.recorded().iter_mut() {
            if anim.update() {
                changed.push(*image_id);

                // Update pixel data in all placements for this animated image
                if let Some(current_frame) = anim.current_frame() {
                    for placement in self.placements.recorded().iter_mut() {
                        if placement.kitty_image_id == Some(*image_id) {
                            self.ledger.unplace(&placement.pixels);
                            placement.pixels = current_frame.pixels.clone();
                            self.ledger.place(&placement.pixels);
                            placement.width = current_frame.width;
                            placement.height = current_frame.height;
                        }
                    }
                }
            }
        }
        if !changed.is_empty() {
            self.sync_shared_budget();
        }
        changed
    }

    /// Remove animation for an image
    pub fn remove_animation(&mut self, image_id: u32) {
        self.drop_animation(image_id);
        self.resync_kitty_entry(image_id);
        self.sync_shared_budget();
    }

    /// Get all animations
    pub fn all_animations(&self) -> &HashMap<u32, Animation> {
        &self.animations
    }

    // --- Scrolling ---

    /// Notify that lines have been added to text scrollback
    /// This should be called when text scrolls off the screen
    pub fn notify_scrollback_advance(&mut self, lines: usize) {
        self.scrollback_position += lines;
    }

    /// Get current scrollback position
    pub fn scrollback_position(&self) -> usize {
        self.scrollback_position
    }

    /// Adjust graphics positions when scrolling up
    pub fn adjust_for_scroll_up(&mut self, lines: usize, top: usize, bottom: usize) {
        self.adjust_for_scroll_up_with_scrollback(lines, top, bottom, 0);
    }

    /// Adjust graphics positions when scrolling up, with scrollback tracking
    ///
    /// # Arguments
    /// * `lines` - Number of lines to scroll
    /// * `top` - Top of scroll region
    /// * `bottom` - Bottom of scroll region
    /// * `grid_scrollback_len` - Current length of text scrollback buffer
    pub fn adjust_for_scroll_up_with_scrollback(
        &mut self,
        lines: usize,
        top: usize,
        bottom: usize,
        grid_scrollback_len: usize,
    ) {
        self.scroll_up(lines, top, bottom, Some(grid_scrollback_len));
    }

    /// The active screen's placements follow their lines up. `history` is the
    /// scrollback length before the scroll, `None` when the departing lines
    /// are not kept, which drops their images.
    pub(crate) fn scroll_up(
        &mut self,
        lines: usize,
        top: usize,
        bottom: usize,
        history: Option<usize>,
    ) {
        let screen = self.active_buffer;
        self.scroll_up_placements(lines, top, bottom, history, screen);
    }

    /// One screen's placements follow a line leaving the top of that screen,
    /// as a resize takes it. `history` is as for [`Self::scroll_up`]; an
    /// alternate image that leaves is dropped.
    pub(crate) fn scroll_buffer_up(
        &mut self,
        buffer: PlacementBuffer,
        bottom: usize,
        history: Option<usize>,
    ) {
        self.scroll_up_placements(1, 0, bottom, history, buffer);
    }

    fn scroll_up_placements(
        &mut self,
        lines: usize,
        top: usize,
        bottom: usize,
        history: Option<usize>,
        only: PlacementBuffer,
    ) {
        let mut to_scrollback = Vec::new();
        let mut removed = false;
        let roots = self.take_root_rows();
        let mut at = 0;

        self.settle_ledger();
        let ledger = &mut self.ledger;
        self.placements.moved().retain_mut(|g| {
            let follows = roots.get(at).copied().flatten();
            at += 1;
            if g.placement.buffer != only {
                return true;
            }
            let graphic_row = g.position.1;
            let graphic_height_in_rows = g.height_in_rows(1, 2);
            let graphic_bottom = graphic_row + graphic_height_in_rows;

            let within = |row: usize| row >= top && row <= bottom;
            // Check if the graphic, or the parent it follows, is within the
            // scroll region
            if follows.map_or(graphic_bottom > top && within(graphic_row), within) {
                // Rows move up to the region's top margin, then the image
                // is cut from its top, as its text leaves there.
                // A child keeps its offset from a parent that leaves.
                let below_top = match follows {
                    Some(_) => graphic_row,
                    None => graphic_row - top,
                };
                let new_position = graphic_row - lines.min(below_top);
                let additional_scroll = lines.saturating_sub(below_top);
                let cut_before = g.scroll_offset_rows;
                g.scroll_offset_rows = cut_before.saturating_add(additional_scroll);
                g.position.1 = new_position;

                // Check if completely scrolled off
                if g.scroll_offset_rows >= graphic_height_in_rows {
                    // Text leaving below the screen's first row does not
                    // enter the scrollback, and neither does its image.
                    if let Some(len) = history {
                        if only != PlacementBuffer::Alternate && top == 0 {
                            // Beside the line its first row was on, which
                            // left with the rows already cut.
                            // A line no longer saved takes its image along.
                            let mut entry = g.clone();
                            entry.scrollback_row = (len + graphic_row).checked_sub(cut_before);
                            to_scrollback.push(entry);
                        }
                    }
                    removed = true;
                    // Counted again as it enters the scrollback below.
                    ledger.unplace(&g.pixels);
                    return false;
                }
            }
            true
        });

        // Add to scrollback (with limit)
        for g in to_scrollback {
            if g.scrollback_row.is_none() && !self.holds_child(&g) {
                continue;
            }
            if self.scrollback.len() >= self.limits.max_scrollback_graphics {
                self.remove_oldest_scrollback();
            }
            self.settle_ledger();
            self.ledger.place(&g.pixels);
            self.scrollback.recorded().push(g);
        }
        self.root_rows = roots;
        if removed {
            self.placements.reshaped = true;
            self.sync_shared_budget();
            // Only a removal can part a family: the rest moved together.
            self.settle_relatives();
        }
    }

    /// Whether `entry`, leaving above the first saved line, stays in the
    /// scrollback for the child that hangs from it. Only a placement that is
    /// relative itself does: its own parent put it up there.
    fn holds_child(&self, entry: &TerminalGraphic) -> bool {
        entry.parent_image_id.is_some() && self.has_child(entry)
    }

    /// Adjust graphics positions when scrolling down. An image whose line
    /// passes the bottom margin is dropped with it.
    pub fn adjust_for_scroll_down(&mut self, lines: usize, top: usize, bottom: usize) {
        let screen = self.active_buffer;
        let roots = self.take_root_rows();
        let within = |row: usize| row >= top && row <= bottom;
        let mut at = 0;
        self.retain_placements(|g| {
            let follows = roots.get(at).copied().flatten();
            at += 1;
            let row = g.position.1;
            if g.placement.buffer != screen {
                return true;
            }
            if let Some(root) = follows {
                // With its parent, so it gives back cut rows first. One
                // whose parent leaves stays, for the settle to judge.
                if within(root) && root.saturating_add(lines) <= bottom {
                    let uncut = g.scroll_offset_rows.min(lines);
                    g.scroll_offset_rows -= uncut;
                    g.position.1 = row.saturating_add(lines - uncut);
                }
                return true;
            }
            if !within(row) {
                return true;
            }
            g.position.1 = row.saturating_add(lines);
            g.position.1 <= bottom
        });
        self.root_rows = roots;
    }

    // --- Scrollback ---

    /// Get graphics in scrollback for a range of scrollback rows
    pub fn graphics_in_scrollback(
        &self,
        start_row: usize,
        end_row: usize,
    ) -> Vec<&TerminalGraphic> {
        self.scrollback
            .iter()
            .filter(|g| {
                if let Some(sb_row) = g.scrollback_row {
                    sb_row >= start_row && sb_row < end_row
                } else {
                    false
                }
            })
            .collect()
    }

    /// Get all scrollback graphics
    pub fn all_scrollback_graphics(&self) -> &[TerminalGraphic] {
        &self.scrollback
    }

    /// Clear scrollback graphics
    pub fn clear_scrollback_graphics(&mut self) {
        self.retain_scrollback(|_| false);
    }

    /// Get scrollback graphics count
    pub fn scrollback_count(&self) -> usize {
        self.scrollback.len()
    }
}

/// Graphics error types
#[derive(Debug, Clone)]
pub enum GraphicsError {
    /// Zero or otherwise invalid width/height.
    InvalidDimensions(u32, u32),
    /// Image exceeds the configured size limits.
    ImageTooLarge(usize, usize),
    /// Unrecognized image format.
    UnsupportedFormat(String),
    /// Image data could not be decoded.
    DecodeError(String),
    /// Base64 payload was malformed.
    Base64Error(String),
    /// Image library error.
    ImageError(String),
    /// Kitty protocol error.
    KittyError(String),
    /// Kitty protocol error: the command named an image/placement/frame id
    /// that does not exist. Answers `ENOENT` in the graphics reply (the
    /// plain [`GraphicsError::KittyError`] answers `EINVAL`).
    KittyNotFound(String),
    /// Kitty command refused with its own reply code (`ENOPARENT`, `ECYCLE`
    /// or `ETOODEEP` for a relative placement, `EINVAL`, or `ENOSPC` past a
    /// frame, memory or virtual placement limit) and why.
    KittyParent(&'static str, String),
    /// iTerm2 inline image protocol error.
    ITermError(String),
}

impl GraphicsError {
    /// The kitty graphics-protocol reply code for this error: `ENOENT` for
    /// unknown/missing ids, `EINVAL` for malformed or invalid commands.
    /// Other protocols' errors also carry `EINVAL` — the reply path is
    /// kitty-only.
    pub fn kitty_code(&self) -> &'static str {
        match self {
            GraphicsError::KittyNotFound(_) => "ENOENT",
            GraphicsError::KittyParent(code, _) => code,
            _ => "EINVAL",
        }
    }

    /// The message body for a kitty graphics reply, stripped of the Display
    /// prefix — the spec's reply shape is `<code>:<detailed message>`.
    pub fn kitty_message(&self) -> String {
        match self {
            GraphicsError::KittyNotFound(msg)
            | GraphicsError::KittyError(msg)
            | GraphicsError::KittyParent(_, msg) => msg.clone(),
            other => other.to_string(),
        }
    }
}

impl std::fmt::Display for GraphicsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GraphicsError::InvalidDimensions(w, h) => {
                write!(f, "Invalid image dimensions: {}x{}", w, h)
            }
            GraphicsError::ImageTooLarge(size, max) => {
                write!(f, "Image too large: {} bytes (max {})", size, max)
            }
            GraphicsError::UnsupportedFormat(fmt) => write!(f, "Unsupported format: {}", fmt),
            GraphicsError::DecodeError(msg) => write!(f, "Decode error: {}", msg),
            GraphicsError::Base64Error(msg) => write!(f, "Invalid base64: {}", msg),
            GraphicsError::ImageError(msg) => write!(f, "Image decode failed: {}", msg),
            GraphicsError::KittyError(msg) => write!(f, "Kitty protocol error: {}", msg),
            GraphicsError::KittyNotFound(msg) => write!(f, "Kitty image not found: {}", msg),
            GraphicsError::KittyParent(code, msg) => write!(f, "{}: {}", code, msg),
            GraphicsError::ITermError(msg) => write!(f, "iTerm protocol error: {}", msg),
        }
    }
}

impl std::error::Error for GraphicsError {}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shared-budget slice must track removals: without the
    /// reconciliation the stale reservation sheds scrollback graphics that
    /// actually fit on the next admission check.
    #[test]
    fn test_remove_graphic_everywhere_releases_shared_budget_bytes() {
        let budget = std::sync::Arc::new(OutputMemoryBudget::new(50_000));
        let mut store = GraphicsStore::with_limits(GraphicsLimits::default());
        store.set_shared_budget(budget.clone());
        let graphic =
            TerminalGraphic::new(1, GraphicProtocol::Sixel, (0, 0), 10, 1, vec![255u8; 40]);
        store.add_graphic(graphic.clone());
        let mut sb = graphic;
        sb.scrollback_row = Some(3);
        store.scrollback.push(sb);
        store.sync_shared_budget();
        let before = budget.graphics_bytes();
        assert!(before > 0, "the budget carries both copies before removal");
        store.remove_graphic_everywhere(1);
        assert_eq!(
            budget.graphics_bytes(),
            0,
            "the removal must release its budget slice, not strand it"
        );
    }

    #[test]
    fn test_graphic_protocol_as_str() {
        assert_eq!(GraphicProtocol::Sixel.as_str(), "sixel");
        assert_eq!(GraphicProtocol::ITermInline.as_str(), "iterm");
        assert_eq!(GraphicProtocol::Kitty.as_str(), "kitty");
    }

    #[test]
    fn test_terminal_graphic_new() {
        let pixels = vec![255u8; 40]; // 10 RGBA pixels
        let graphic = TerminalGraphic::new(1, GraphicProtocol::Sixel, (5, 10), 10, 1, pixels);
        assert_eq!(graphic.id, 1);
        assert_eq!(graphic.position, (5, 10));
        assert_eq!(graphic.width, 10);
        assert_eq!(graphic.height, 1);
        assert_eq!(graphic.original_width, 10);
        assert_eq!(graphic.original_height, 1);
    }

    #[test]
    fn test_original_dimensions_preserved_after_mutation() {
        let pixels = vec![0u8; 200 * 100 * 4];
        let mut graphic = TerminalGraphic::new(1, GraphicProtocol::Kitty, (0, 0), 200, 100, pixels);
        assert_eq!(graphic.original_width, 200);
        assert_eq!(graphic.original_height, 100);

        // Simulate animation frame changing dimensions
        graphic.width = 150;
        graphic.height = 75;

        // Original dimensions should remain unchanged
        assert_eq!(graphic.original_width, 200);
        assert_eq!(graphic.original_height, 100);
        assert_eq!(graphic.width, 150);
        assert_eq!(graphic.height, 75);
    }

    #[test]
    fn test_original_dimensions_with_shared_pixels() {
        let pixels = Arc::new(vec![0u8; 64 * 32 * 4]);
        let graphic =
            TerminalGraphic::with_shared_pixels(1, GraphicProtocol::Kitty, (0, 0), 64, 32, pixels);
        assert_eq!(graphic.original_width, 64);
        assert_eq!(graphic.original_height, 32);
        assert_eq!(graphic.width, 64);
        assert_eq!(graphic.height, 32);
    }

    #[test]
    fn test_terminal_graphic_pixel_at() {
        // 2x2 image, RGBA
        let pixels = vec![
            255, 0, 0, 255, // (0,0) red
            0, 255, 0, 255, // (1,0) green
            0, 0, 255, 255, // (0,1) blue
            255, 255, 0, 255, // (1,1) yellow
        ];
        let graphic = TerminalGraphic::new(1, GraphicProtocol::Sixel, (0, 0), 2, 2, pixels);

        assert_eq!(graphic.pixel_at(0, 0), Some((255, 0, 0, 255)));
        assert_eq!(graphic.pixel_at(1, 0), Some((0, 255, 0, 255)));
        assert_eq!(graphic.pixel_at(0, 1), Some((0, 0, 255, 255)));
        assert_eq!(graphic.pixel_at(1, 1), Some((255, 255, 0, 255)));
        assert_eq!(graphic.pixel_at(2, 0), None);
    }

    #[test]
    fn test_graphics_store_add_remove() {
        let mut store = GraphicsStore::new();
        let graphic = TerminalGraphic::new(1, GraphicProtocol::Sixel, (0, 0), 10, 10, vec![]);

        store.add_graphic(graphic);
        assert_eq!(store.graphics_count(), 1);

        store.remove_graphic(1);
        assert_eq!(store.graphics_count(), 0);
    }

    #[test]
    fn test_graphics_store_kitty_image() {
        let mut store = GraphicsStore::new();
        let pixels = vec![255u8; 16];

        store.store_kitty_image(42, 2, 2, pixels);

        let result = store.get_kitty_image(42);
        assert!(result.is_some());
        let (w, h, data) = result.unwrap();
        assert_eq!(w, 2);
        assert_eq!(h, 2);
        assert_eq!(data.len(), 16);

        store.remove_kitty_image(42);
        assert!(store.get_kitty_image(42).is_none());
    }

    #[test]
    fn test_image_display_mode() {
        assert_eq!(ImageDisplayMode::Inline.as_str(), "inline");
        assert_eq!(ImageDisplayMode::Download.as_str(), "download");
        assert_eq!(ImageDisplayMode::default(), ImageDisplayMode::Inline);
    }

    #[test]
    fn test_image_size_unit() {
        assert_eq!(ImageSizeUnit::Auto.as_str(), "auto");
        assert_eq!(ImageSizeUnit::Cells.as_str(), "cells");
        assert_eq!(ImageSizeUnit::Pixels.as_str(), "pixels");
        assert_eq!(ImageSizeUnit::Percent.as_str(), "percent");
    }

    #[test]
    fn test_image_dimension_constructors() {
        let auto = ImageDimension::auto();
        assert!(auto.is_auto());
        assert_eq!(auto.unit, ImageSizeUnit::Auto);

        let cells = ImageDimension::cells(10.0);
        assert!(!cells.is_auto());
        assert_eq!(cells.value, 10.0);
        assert_eq!(cells.unit, ImageSizeUnit::Cells);

        let pixels = ImageDimension::pixels(100.0);
        assert_eq!(pixels.value, 100.0);
        assert_eq!(pixels.unit, ImageSizeUnit::Pixels);

        let pct = ImageDimension::percent(50.0);
        assert_eq!(pct.value, 50.0);
        assert_eq!(pct.unit, ImageSizeUnit::Percent);
    }

    #[test]
    fn test_image_dimension_zero_is_auto() {
        let dim = ImageDimension::cells(0.0);
        assert!(dim.is_auto());
    }

    #[test]
    fn test_image_placement_defaults() {
        let placement = ImagePlacement::default();
        assert_eq!(placement.display_mode, ImageDisplayMode::Inline);
        assert!(placement.requested_width.is_auto());
        assert!(placement.requested_height.is_auto());
        assert!(!placement.preserve_aspect_ratio); // Default struct is false
        assert_eq!(placement.z_index, 0);
        assert_eq!(placement.x_offset, 0);
        assert_eq!(placement.source_x, 0);
        assert_eq!(placement.source_y, 0);
        assert_eq!(placement.source_width, 0);
        assert_eq!(placement.source_height, 0);
        assert!(placement.rows.is_none());
    }

    #[test]
    fn test_graphics_store_upserts_explicit_kitty_placement() {
        let mut store = GraphicsStore::new();
        let mut first = TerminalGraphic::new(1, GraphicProtocol::Kitty, (1, 0), 1, 1, vec![1; 4]);
        first.kitty_image_id = Some(42);
        first.kitty_placement_id = Some(7);
        store.add_graphic(first);
        let mut replacement =
            TerminalGraphic::new(2, GraphicProtocol::Kitty, (5, 0), 1, 1, vec![2; 4]);
        replacement.kitty_image_id = Some(42);
        replacement.kitty_placement_id = Some(7);
        store.add_graphic(replacement);
        assert_eq!(store.graphics_count(), 1);
        assert_eq!(store.all_graphics()[0].id, 2);
        assert_eq!(store.all_graphics()[0].position, (5, 0));
    }

    #[test]
    fn test_graphics_store_zero_kitty_placement_ids_coexist() {
        let mut store = GraphicsStore::new();
        for id in [1, 2] {
            let mut graphic = TerminalGraphic::new(
                id,
                GraphicProtocol::Kitty,
                (id as usize, 0),
                1,
                1,
                vec![1; 4],
            );
            graphic.kitty_image_id = Some(42);
            graphic.kitty_placement_id = Some(0);
            store.add_graphic(graphic);
        }
        assert_eq!(store.graphics_count(), 2);
        assert_eq!(
            store
                .all_graphics()
                .iter()
                .map(|g| g.id)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
    }

    /// `remove_graphic` reaches the placements on screen only;
    /// `remove_graphic_everywhere` also takes the graphic out of the
    /// scrollback, and leaves the others alone.
    #[test]
    fn remove_graphic_everywhere_reaches_the_scrollback() {
        let mut store = GraphicsStore::new();
        let on_screen =
            TerminalGraphic::new(1, GraphicProtocol::Sixel, (0, 0), 10, 10, vec![255; 400]);
        store.add_graphic(on_screen);
        for id in [2, 3] {
            let mut scrolled =
                TerminalGraphic::new(id, GraphicProtocol::Sixel, (0, 0), 10, 10, vec![255; 400]);
            scrolled.scrollback_row = Some(id as usize);
            store.scrollback.push(scrolled);
        }

        // The on-screen removal does not see a scrollback graphic.
        store.remove_graphic(2);
        assert_eq!((store.graphics_count(), store.scrollback_count()), (1, 2));

        store.remove_graphic_everywhere(2);
        assert_eq!((store.graphics_count(), store.scrollback_count()), (1, 1));
        assert_eq!(store.scrollback[0].id, 3);

        store.remove_graphic_everywhere(1);
        assert_eq!((store.graphics_count(), store.scrollback_count()), (0, 1));
    }

    /// A scrollback-capacity shrink that drops `excess` oldest lines removes
    /// the graphics anchored on those lines and shifts the survivors up, so
    /// anchors keep naming the line their image sits on.
    #[test]
    fn rebase_scrollback_after_shrink_drops_dropped_line_anchors_and_shifts() {
        let mut store = GraphicsStore::new();
        for id in [1u64, 2, 3] {
            let mut scrolled =
                TerminalGraphic::new(id, GraphicProtocol::Sixel, (0, 0), 10, 10, vec![255; 400]);
            scrolled.scrollback_row = Some(id as usize); // anchors 1, 2, 3
            store.scrollback.push(scrolled);
        }

        store.rebase_scrollback_after_shrink(2);
        assert_eq!(store.scrollback.len(), 2, "anchor 1 sat on a dropped line");
        assert_eq!(store.scrollback[0].id, 2);
        assert_eq!(store.scrollback[0].scrollback_row, Some(0));
        assert_eq!(store.scrollback[1].id, 3);
        assert_eq!(store.scrollback[1].scrollback_row, Some(1));

        store.rebase_scrollback_after_shrink(0);
        assert_eq!(store.scrollback.len(), 2, "a zero shrink changes nothing");
    }

    /// Retransmitting an existing image ID must delete all its placements
    /// (Kitty spec lines 547-550), so a transmit → display → retransmit →
    /// display cycle leaves exactly one placement.
    #[test]
    fn retransmit_deletes_old_placements_before_storing() {
        let mut store = GraphicsStore::new();

        // First transmit
        store.store_kitty_image(7, 10, 10, vec![255; 400]);

        // Display placement
        let mut g = TerminalGraphic::new(1, GraphicProtocol::Kitty, (0, 0), 10, 10, vec![255; 400]);
        g.kitty_image_id = Some(7);
        g.kitty_placement_id = Some(100);
        store.add_graphic(g);
        assert_eq!(store.graphics_count(), 1);

        // Simulate a scrollback placement for the same image
        let mut sb =
            TerminalGraphic::new(1, GraphicProtocol::Kitty, (0, 5), 10, 10, vec![255; 400]);
        sb.kitty_image_id = Some(7);
        sb.scrollback_row = Some(2);
        store.scrollback.push(sb);

        // Simulate an animation for the same image
        let frame = crate::graphics::animation::AnimationFrame::new(1, vec![0; 4], 1, 1);
        store.add_animation_frame(7, frame);

        // Retransmit with same image_id — must delete active, scrollback, and animation
        store.store_kitty_image(7, 10, 10, vec![0; 400]);
        assert_eq!(
            store.graphics_count(),
            0,
            "retransmit should clear active placements"
        );
        assert!(
            store.scrollback.is_empty(),
            "retransmit should clear scrollback placements"
        );
        assert!(
            store.get_animation(7).is_none(),
            "retransmit should clear animation state"
        );
        // New display placement
        let mut g2 = TerminalGraphic::new(2, GraphicProtocol::Kitty, (0, 0), 10, 10, vec![0; 400]);
        g2.kitty_image_id = Some(7);
        g2.kitty_placement_id = Some(200);
        store.add_graphic(g2);
        assert_eq!(store.graphics_count(), 1);
    }

    fn budget_store(max_total_memory: usize) -> GraphicsStore {
        GraphicsStore::with_limits(GraphicsLimits {
            max_total_memory,
            ..GraphicsLimits::default()
        })
    }

    /// SEC-001: transmitting with incrementing image IDs must stay within
    /// the store budget, evicting the oldest IDs first.
    #[test]
    fn kitty_store_budget_evicts_oldest_image_ids() {
        let mut store = budget_store(1000);
        for id in 1..=10u32 {
            store.store_kitty_image(id, 10, 10, vec![0; 400]);
            assert!(store.kitty_retained_bytes() <= 1000);
        }
        assert_eq!(store.kitty_retained_bytes(), 800);
        assert!(store.get_kitty_image(8).is_none());
        assert!(store.get_kitty_image(9).is_some());
        assert!(store.get_kitty_image(10).is_some());
        assert_eq!(store.dropped_count(), 8);
    }

    /// SEC-001: one image larger than the whole budget is dropped without
    /// evicting anything else.
    #[test]
    fn kitty_store_drops_image_larger_than_budget() {
        let mut store = budget_store(1000);
        store.store_kitty_image(1, 10, 10, vec![0; 400]);
        store.store_kitty_image(2, 20, 20, vec![0; 1600]);
        assert!(store.get_kitty_image(1).is_some());
        assert!(store.get_kitty_image(2).is_none());
        assert_eq!(store.kitty_retained_bytes(), 400);
    }

    /// SEC-001: retransmitting the same ID replaces its bytes rather than
    /// accumulating them.
    #[test]
    fn kitty_store_retransmit_replaces_budgeted_bytes() {
        let mut store = budget_store(1000);
        for _ in 0..5 {
            store.store_kitty_image(7, 10, 10, vec![0; 400]);
        }
        assert_eq!(store.kitty_retained_bytes(), 400);
        store.remove_kitty_image(7);
        assert_eq!(store.kitty_retained_bytes(), 0);
    }

    /// SEC-001: the image-ID count cap holds even for tiny images.
    #[test]
    fn kitty_store_caps_image_id_count() {
        let mut store = GraphicsStore::new();
        for id in 0..(MAX_KITTY_IMAGES as u32 + 10) {
            store.store_kitty_image(id, 1, 1, vec![0; 4]);
        }
        assert_eq!(store.kitty_entries.len(), MAX_KITTY_IMAGES);
        assert!(store.get_kitty_image(0).is_none());
        assert!(store.get_kitty_image(MAX_KITTY_IMAGES as u32 + 9).is_some());
    }

    /// SEC-001: animation frames count against the budget, and new IDs'
    /// animations evict older ones.
    #[test]
    fn kitty_store_budget_covers_animation_frames() {
        let mut store = budget_store(1000);
        for id in 1..=5u32 {
            for n in 1..=2u32 {
                store.add_animation_frame(id, AnimationFrame::new(n, vec![0; 200], 5, 10));
            }
            assert!(store.kitty_retained_bytes() <= 1000);
        }
        assert!(store.get_animation(3).is_none());
        assert_eq!(store.get_animation(4).map(|a| a.frame_count()), Some(2));
        assert_eq!(store.get_animation(5).map(|a| a.frame_count()), Some(2));
        assert_eq!(store.kitty_retained_bytes(), 800);
    }

    /// SEC-001: an animation never grows past MAX_ANIMATION_FRAMES, but an
    /// existing frame number can still be replaced.
    #[test]
    fn animation_frame_count_is_capped() {
        let mut store = GraphicsStore::new();
        for n in 1..=(MAX_ANIMATION_FRAMES as u32 + 5) {
            store.add_animation_frame(3, AnimationFrame::new(n, vec![0; 4], 1, 1));
        }
        let anim = store.get_animation(3).unwrap();
        assert_eq!(anim.frame_count(), MAX_ANIMATION_FRAMES);
        store.add_animation_frame(3, AnimationFrame::new(1, vec![9; 4], 1, 1));
        assert_eq!(
            store.get_animation(3).unwrap().get_frame(1).unwrap().pixels[0],
            9
        );
    }

    /// SEC-001: a frame's buffer shared with its stored image is budgeted
    /// once, and inserting an image never evicts its own animation.
    #[test]
    fn shared_first_frame_is_budgeted_once() {
        let mut store = budget_store(1000);
        let frame = AnimationFrame::new(1, vec![0; 600], 15, 10);
        let pixels = frame.pixels.clone();
        store.add_animation_frame(4, frame);
        store.store_kitty_image_shared(4, 15, 10, pixels);
        assert_eq!(store.kitty_retained_bytes(), 600);
        assert!(store.get_animation(4).is_some());
        assert!(store.get_kitty_image(4).is_some());
    }

    /// SEC-001: placements with distinct buffers (a=T with incrementing IDs,
    /// iTerm2 inline images) are held to the byte budget, oldest first.
    #[test]
    fn placement_bytes_are_budgeted_oldest_first() {
        let mut store = budget_store(1000);
        for id in 1..=10u64 {
            store.add_graphic(TerminalGraphic::new(
                id,
                GraphicProtocol::Kitty,
                (0, 0),
                10,
                10,
                vec![0; 400],
            ));
            assert!(store.placement_retained_bytes() <= 1000);
        }
        let ids: Vec<u64> = store.all_graphics().iter().map(|g| g.id).collect();
        assert_eq!(ids, vec![9, 10]);
        assert_eq!(store.dropped_count(), 8);
    }

    /// SEC-001: one buffer displayed many times is counted once.
    #[test]
    fn shared_placement_buffer_is_counted_once() {
        let mut store = budget_store(1000);
        let pixels = Arc::new(vec![0u8; 600]);
        for id in 1..=10u64 {
            store.add_graphic(TerminalGraphic::with_shared_pixels(
                id,
                GraphicProtocol::Kitty,
                (0, 0),
                15,
                10,
                pixels.clone(),
            ));
        }
        assert_eq!(store.graphics_count(), 10);
        assert_eq!(store.placement_retained_bytes(), 600);
    }

    /// SEC-001: distinct virtual placements are capped; an existing key
    /// still updates in place.
    #[test]
    fn virtual_placements_are_capped() {
        let mut store = GraphicsStore::new();
        for pid in 0..(MAX_VIRTUAL_PLACEMENTS as u32 + 3) {
            let mut g = TerminalGraphic::new(1, GraphicProtocol::Kitty, (0, 0), 1, 1, vec![]);
            g.kitty_image_id = Some(1);
            g.kitty_placement_id = Some(pid);
            store.add_virtual_placement(g);
        }
        assert_eq!(store.all_virtual_placements().len(), MAX_VIRTUAL_PLACEMENTS);
        let mut g = TerminalGraphic::new(2, GraphicProtocol::Kitty, (3, 3), 1, 1, vec![]);
        g.kitty_image_id = Some(1);
        g.kitty_placement_id = Some(0);
        store.add_virtual_placement(g);
        assert_eq!(store.get_virtual_placement(1, 0).unwrap().position, (3, 3));
    }

    #[test]
    fn test_image_placement_inline() {
        let placement = ImagePlacement::inline();
        assert_eq!(placement.display_mode, ImageDisplayMode::Inline);
        assert!(placement.preserve_aspect_ratio);
    }

    #[test]
    fn test_image_placement_download() {
        let placement = ImagePlacement::download();
        assert_eq!(placement.display_mode, ImageDisplayMode::Download);
    }

    #[test]
    fn test_terminal_graphic_has_default_placement() {
        let graphic = TerminalGraphic::new(1, GraphicProtocol::Sixel, (0, 0), 10, 10, vec![]);
        assert_eq!(graphic.placement.display_mode, ImageDisplayMode::Inline);
        assert!(graphic.placement.preserve_aspect_ratio);
    }

    fn make_graphics_test_graphic(
        width: usize,
        height: usize,
        col: usize,
        row: usize,
    ) -> TerminalGraphic {
        let pixels = vec![128u8; width * height * 4];
        TerminalGraphic::new(1, GraphicProtocol::Sixel, (col, row), width, height, pixels)
    }

    #[test]
    fn test_cell_span_exact_fit() {
        let graphic = make_graphics_test_graphic(100, 50, 0, 0);
        let (cols, rows) = graphic.cell_span(10, 10);
        assert_eq!(cols, 10);
        assert_eq!(rows, 5);
    }

    #[test]
    fn test_cell_span_ceiling_division() {
        let graphic = make_graphics_test_graphic(101, 51, 0, 0);
        let (cols, rows) = graphic.cell_span(10, 10);
        assert_eq!(cols, 11, "should ceil column count");
        assert_eq!(rows, 6, "should ceil row count");
    }

    #[test]
    fn test_cell_span_uses_stored_dimensions_when_set() {
        let mut graphic = make_graphics_test_graphic(100, 50, 0, 0);
        graphic.set_cell_dimensions(20, 25);
        let (cols, rows) = graphic.cell_span(10, 10);
        assert_eq!(cols, 5);
        assert_eq!(rows, 2);
    }

    #[test]
    fn test_height_in_rows_exact() {
        let graphic = make_graphics_test_graphic(100, 50, 0, 0);
        assert_eq!(graphic.height_in_rows(1, 10), 5);
    }

    #[test]
    fn test_height_in_rows_ceiling() {
        let graphic = make_graphics_test_graphic(100, 51, 0, 0);
        assert_eq!(graphic.height_in_rows(1, 10), 6);
    }

    #[test]
    fn test_height_in_rows_uses_stored_cell_height() {
        let mut graphic = make_graphics_test_graphic(100, 50, 0, 0);
        graphic.set_cell_dimensions(10, 25);
        assert_eq!(graphic.height_in_rows(1, 10), 2);
    }

    #[test]
    fn test_set_cell_dimensions_affects_cell_span() {
        let mut graphic = make_graphics_test_graphic(100, 50, 0, 0);
        graphic.set_cell_dimensions(8, 16);
        let (cols, rows) = graphic.cell_span(10, 10);
        assert_eq!(cols, 13); // ceil(100/8) = 13
        assert_eq!(rows, 4); // ceil(50/16) = 4
    }

    #[test]
    fn test_graphics_at_row_includes_graphic() {
        let mut store = GraphicsStore::new();
        let graphic = make_graphics_test_graphic(80, 20, 0, 2);
        store.add_graphic(graphic);
        let at_row2 = store.graphics_at_row(2);
        assert_eq!(at_row2.len(), 1, "should find graphic at row 2");
    }

    #[test]
    fn test_graphics_at_row_empty_store() {
        let store = GraphicsStore::new();
        assert!(store.graphics_at_row(0).is_empty());
    }

    #[test]
    fn test_graphics_at_row_out_of_range() {
        let mut store = GraphicsStore::new();
        let graphic = make_graphics_test_graphic(80, 10, 0, 5);
        store.add_graphic(graphic);
        assert!(
            store.graphics_at_row(0).is_empty(),
            "row 0 should not find graphic at row 5"
        );
        assert!(
            !store.graphics_at_row(5).is_empty(),
            "row 5 should find the graphic"
        );
    }

    #[test]
    fn test_sample_half_block_returns_colors() {
        let graphic = make_graphics_test_graphic(20, 20, 0, 0);
        let result = graphic.sample_half_block(0, 0, 10, 10);
        assert!(
            result.is_some(),
            "sample_half_block should return Some for in-bounds cell"
        );
        let (_top, _bottom) = result.unwrap();
    }

    #[test]
    fn test_sample_half_block_out_of_bounds_returns_none() {
        let graphic = make_graphics_test_graphic(10, 10, 0, 0);
        let result = graphic.sample_half_block(100, 100, 10, 10);
        assert!(result.is_none(), "out-of-bounds cell should return None");
    }

    /// 100×100 source, cell 10×20, c-only=5: dest_w=50px,
    /// dest_h=50px (1:1 aspect), rows=ceil(50/20)=3.
    #[test]
    fn cell_span_c_only_computes_rows_from_aspect() {
        let mut graphic = make_graphics_test_graphic(100, 100, 0, 0);
        graphic.placement.columns = Some(5);
        let (cols, rows) = graphic.cell_span(10, 20);
        assert_eq!(cols, 5);
        assert_eq!(rows, 3);
    }

    /// 100×100 source, cell 10×20, r-only=2: dest_h=40px,
    /// dest_w=40px (1:1 aspect), cols=ceil(40/10)=4.
    #[test]
    fn cell_span_r_only_computes_cols_from_aspect() {
        let mut graphic = make_graphics_test_graphic(100, 100, 0, 0);
        graphic.placement.rows = Some(2);
        let (cols, rows) = graphic.cell_span(10, 20);
        assert_eq!(cols, 4);
        assert_eq!(rows, 2);
    }

    /// 100×50 (2:1) cropped to 50×50 (1:1), cell 10×20, c-only=5:
    /// effective source is 50×50, dest_w=50, dest_h=50, rows=3.
    #[test]
    fn cell_span_c_only_uses_cropped_source_aspect() {
        let mut graphic = make_graphics_test_graphic(100, 50, 0, 0);
        graphic.placement.columns = Some(5);
        graphic.placement.source_width = 50;
        graphic.placement.source_height = 50;
        let (cols, rows) = graphic.cell_span(10, 20);
        assert_eq!(cols, 5);
        assert_eq!(rows, 3);
    }

    /// Crop exceeding image bounds is clamped: source_x=80 on 100px image
    /// with source_width=0 (extend to edge) gives src_w=20.
    #[test]
    fn effective_source_dims_clamps_to_image_bounds() {
        let mut graphic = make_graphics_test_graphic(100, 100, 0, 0);
        graphic.placement.source_x = 80;
        graphic.placement.source_y = 60;
        graphic.placement.source_width = 0;
        graphic.placement.source_height = 0;
        let (sw, sh) = graphic.effective_source_dims();
        assert_eq!(sw, 20);
        assert_eq!(sh, 40);
    }

    /// 100×100 source cropped to 20×20 at (0,0), cell 10×20, no c/r:
    /// footprint should be 2×1 cells (from 20×20), not 10×5 (from 100×100).
    #[test]
    fn cell_span_no_placement_uses_cropped_source_dims() {
        let mut graphic = make_graphics_test_graphic(100, 100, 0, 0);
        graphic.placement.source_width = 20;
        graphic.placement.source_height = 20;
        let (cols, rows) = graphic.cell_span(10, 20);
        assert_eq!(cols, 2);
        assert_eq!(rows, 1);
    }

    /// A one-pixel placement of image `id`, a child of image `parent` if given.
    fn member(id: u32, parent: Option<u32>) -> TerminalGraphic {
        let mut g = make_graphics_test_graphic(1, 1, 0, 0);
        g.id = next_graphic_id();
        g.kitty_image_id = Some(id);
        g.kitty_placement_id = Some(1);
        g.parent_image_id = parent;
        g
    }

    fn images(store: &GraphicsStore) -> Vec<u32> {
        let ids = store.placements_of_both_screens().iter();
        ids.filter_map(|g| g.kitty_image_id).collect()
    }

    fn limited(count: usize, bytes: usize) -> GraphicsStore {
        GraphicsStore::with_limits(GraphicsLimits {
            max_graphics_count: count,
            max_total_memory: bytes,
            ..GraphicsLimits::default()
        })
    }

    #[test]
    fn eviction_spares_the_parent_of_a_family() {
        let unbounded = DEFAULT_MAX_GRAPHICS_MEMORY_BYTES;
        for (count, bytes) in [(3, unbounded), (100, 12)] {
            let mut store = limited(count, bytes);
            store.add_graphic(member(1, None));
            for child in 2..=4 {
                store.add_graphic(member(child, Some(1)));
            }
            assert_eq!(images(&store), [1, 3, 4], "{count} {bytes}");
        }

        let mut store = limited(100, unbounded);
        store.add_graphic(member(1, None));
        for child in 2..=4 {
            store.add_graphic(member(child, Some(1)));
        }
        store.set_max_graphics(2);
        assert_eq!(images(&store), [1, 4]);
    }

    #[test]
    fn eviction_of_unrelated_images_is_oldest_first() {
        let mut store = limited(3, DEFAULT_MAX_GRAPHICS_MEMORY_BYTES);
        for id in 1..=5 {
            store.add_graphic(member(id, None));
        }
        assert_eq!(images(&store), [3, 4, 5]);
        store.set_max_graphics(1);
        assert_eq!(images(&store), [5]);
    }

    #[test]
    fn the_limits_hold_each_screen_on_its_own() {
        let on = |buffer, id| {
            let mut g = member(id, None);
            g.placement.buffer = buffer;
            g
        };
        let kept = |store: &GraphicsStore, buffer| {
            let placements = store.placements_of_both_screens().iter();
            placements.filter(|g| g.placement.buffer == buffer).count()
        };
        use PlacementBuffer::{Alternate, Primary};
        // By count, then by bytes (four per image).
        for (count, bytes, alternate) in [(20, 1000, 20), (1000, 80, 10)] {
            let mut store = limited(count, bytes);
            for id in 1..=10 {
                store.add_graphic(on(Primary, id));
            }
            store.set_active_buffer(Alternate);
            for id in 11..=110 {
                store.add_graphic(on(Alternate, id));
            }
            assert_eq!(kept(&store, Primary), 10, "{count} {bytes}");
            assert_eq!(kept(&store, Alternate), alternate, "{count} {bytes}");
            store.set_max_graphics(3);
            assert_eq!(kept(&store, Primary), 3);
            assert_eq!(kept(&store, Alternate), 3);
        }
    }
}

#[cfg(test)]
mod ledger_tests {
    use super::*;

    fn placement(image: u32, placement: u32, pixels: Arc<Vec<u8>>) -> TerminalGraphic {
        let mut graphic = TerminalGraphic::new(
            next_graphic_id(),
            GraphicProtocol::Kitty,
            (0, (image % 7) as usize),
            1,
            1,
            (*pixels).clone(),
        );
        graphic.pixels = pixels;
        graphic.kitty_image_id = Some(image);
        graphic.kitty_placement_id = Some(placement);
        graphic
    }

    /// Animation commands enter their own changes, so nothing is recounted.
    #[test]
    fn animation_commands_do_not_rebuild_the_ledger() {
        let mut store = GraphicsStore::new();
        store.set_shared_budget(Arc::new(OutputMemoryBudget::new(1 << 20)));
        let run = |store: &mut GraphicsStore, command: &str| {
            let mut parser = kitty::KittyParser::new();
            parser.parse_chunk(command).unwrap();
            if let kitty::KittyGraphicResult::Graphic(graphic) =
                parser.build_graphic((0, 0), store).unwrap()
            {
                store.add_graphic(graphic);
            }
        };
        run(&mut store, "a=T,f=32,s=1,v=1,i=1,p=1;/wAA/w==");
        run(&mut store, "a=f,f=32,s=1,v=1,i=1,z=-1;AP8A/w==");
        run(&mut store, "a=a,i=1,s=3");
        store.settle_ledger();
        let before = store.ledger_rebuilds();
        for i in 0..1000u32 {
            run(&mut store, "a=f,f=32,s=1,v=1,i=1,r=1;/wAA/w==");
            run(&mut store, "a=f,f=32,s=1,v=1,i=1,r=2,x=0;AP8A/w==");
            run(&mut store, &format!("a=a,i=1,c={},r=2,z=-1", 1 + i % 2));
            run(&mut store, "a=d,d=i,i=99");
            run(&mut store, "a=d,d=I,i=99");
            run(&mut store, "a=d,d=p,x=50,y=20");
            run(&mut store, "a=d,d=z,z=7");
            run(&mut store, "a=d,d=r,x=50,y=60");
            run(&mut store, "a=a,i=1,s=3,v=1");
            store.update_animations();
            run(&mut store, "a=a,i=1,s=1");
            store.update_animations();
            run(&mut store, "a=a,i=1,s=3");
        }
        run(&mut store, "a=d,d=f,i=1");
        run(&mut store, "a=f,f=32,s=1,v=1,i=1;AP8A/w==");
        run(&mut store, "a=d,d=I,i=1");
        assert_eq!(store.ledger_rebuilds(), before);
        assert_eq!(store.retained_bytes(), 0);
    }

    /// The running totals must be what a recount of everything gives, and
    /// the limits must hold.
    #[test]
    fn running_totals_match_a_recount_through_random_changes() {
        let mut store = GraphicsStore::with_limits(GraphicsLimits {
            max_total_memory: 160,
            max_graphics_count: 8,
            max_scrollback_graphics: 5,
            ..GraphicsLimits::default()
        });
        // Another store holds part of the shared total, so it binds too.
        let budget = Arc::new(OutputMemoryBudget::new(400));
        assert!(budget.try_reserve(BudgetStore::Multipart, 100));
        store.set_shared_budget(budget.clone());
        let mut seed = 0x2545_f491_u64;
        let mut next = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let (mut evicted_by_adds, mut evicted_by_images, mut frames) = (0, 0, 0);
        let mut animated = 0;
        let (mut edited, mut shown) = (0, 0);
        for step in 0..20_000 {
            let image = 1 + next(20) as u32;
            let size = 4 * (1 + next(12)) as usize;
            let dropped = store.dropped_count;
            let op = next(20);
            match op {
                12 | 13 => {
                    // Half of the frames share their image's buffer.
                    let pixels = store
                        .get_kitty_image(image)
                        .filter(|_| op == 12)
                        .map_or_else(|| Arc::new(vec![2; size]), |(_, _, p)| p);
                    let mut frame = AnimationFrame::new(1 + next(4) as u32, Vec::new(), 1, 1);
                    frame.pixels = pixels;
                    store.add_animation_frame(image, frame);
                    frames += 1;
                }
                0 | 1 => store.store_kitty_image(image, 1, 1, vec![0; size]),
                2..=4 => {
                    let pixels = store
                        .get_kitty_image(image)
                        .map_or_else(|| Arc::new(vec![1; size]), |(_, _, p)| p);
                    store.add_graphic(placement(image, next(3) as u32, pixels));
                }
                14 => {
                    let edit = FrameEdit {
                        frame: Some(next(4) as u32).filter(|number| *number > 0),
                        base: None,
                        x: 0,
                        y: 0,
                        width: 1,
                        height: 1,
                        pixels: vec![3; 4],
                        replace: next(2) == 0,
                        background: 0,
                        gap_ms: Some(-1),
                    };
                    // Refusals are expected: no image, no such frame, no room.
                    edited += usize::from(store.edit_kitty_frame(image, edit).is_ok());
                }
                15 => store.set_kitty_frame_gap(image, 1 + next(4) as u32, -1),
                16 => store.set_kitty_current_frame(image, 1 + next(4) as u32),
                17 => {
                    store.control_animation(image, AnimationControl::EnableLooping);
                    store.set_animation_loops(image, next(3) as u32);
                }
                18 => {
                    // A gapless current frame is left at once, so ticks move.
                    for number in 1..=2 {
                        let frame = AnimationFrame::new(number, vec![4; 4], 1, 1);
                        store.add_animation_frame(image, frame);
                    }
                    let current = store.get_animation(image).map_or(1, |a| a.current_frame);
                    store.set_kitty_frame_gap(image, current, -1);
                    store.control_animation(image, AnimationControl::EnableLooping);
                    shown += store.update_animations().len();
                }
                19 => {
                    store.remove_kitty_animation(image);
                }
                5 => store.delete_kitty_graphics(Some(image), None),
                6 => store.remove_kitty_image(image),
                7 => {
                    store.adjust_for_scroll_up_with_scrollback(1 + next(4) as usize, 0, 23, step);
                }
                8 => {
                    store.free_kitty_data([image]);
                }
                9 => store.set_max_graphics(3 + next(6) as usize),
                10 => store.clear_scrollback_graphics(),
                _ => {
                    if next(8) == 0 {
                        store.clear();
                    } else {
                        store.remove_animation(image);
                    }
                }
            }
            match op {
                2..=4 => evicted_by_adds += store.dropped_count - dropped,
                0 | 1 | 12 | 13 | 14 => evicted_by_images += store.dropped_count - dropped,
                _ => {}
            }
            animated += usize::from(!store.animations.is_empty());
            store.settle_ledger();
            assert_eq!(store.ledger.total(), store.retained_bytes(), "step {step}");
            assert_eq!(
                store.ledger.placed(),
                store.placement_retained_bytes(),
                "step {step}"
            );
            assert!(store.placements.len() <= 8, "step {step}");
        }
        assert!(evicted_by_adds > 100, "{evicted_by_adds}");
        assert!(evicted_by_images > 100, "{evicted_by_images}");
        assert!(frames > 100 && animated > 100, "{frames} {animated}");
        assert!(edited > 50 && shown > 50, "{edited} {shown}");
        // Every change above was entered in the ledger as it was made.
        assert_eq!(store.ledger_rebuilds(), 0);
        store.clear();
        store.clear_scrollback_graphics();
        assert_eq!(budget.graphics_bytes(), store.retained_bytes());
    }

    /// r7-graphics-02: the rows cut off above the screen are not sampled.
    #[test]
    fn half_block_sampling_skips_the_rows_scrolled_off() {
        let colors = [
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
            [9, 9, 9, 255],
        ];
        let pixels: Vec<u8> = colors.iter().flat_map(|c| c.repeat(2)).collect();
        let mut graphic = TerminalGraphic::new(1, GraphicProtocol::Sixel, (0, 0), 1, 8, pixels);
        let pair = |i: usize| {
            let [r, g, b, a] = colors[i];
            Some(((r, g, b, a), (r, g, b, a)))
        };
        graphic.scroll_offset_rows = 2;
        assert_eq!(graphic.sample_half_block(0, 0, 1, 2), pair(2));
        assert_eq!(graphic.sample_half_block(0, 1, 1, 2), pair(3));
        assert_eq!(graphic.sample_half_block(0, 2, 1, 2), None);
        graphic.scroll_offset_rows = usize::MAX;
        assert_eq!(graphic.sample_half_block(0, 0, 1, 2), None);
    }
}
