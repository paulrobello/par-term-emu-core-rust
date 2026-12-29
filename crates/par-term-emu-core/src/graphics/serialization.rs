//! Image metadata serialization for session persistence
//!
//! Provides serializable representations of image metadata that can be persisted
//! and restored with terminal sessions. Supports both embedded image data (base64)
//! and external file references for compact on-disk storage.
//!
//! # Design
//!
//! The serialization layer introduces `SerializableGraphic` as a serde-compatible
//! mirror of `TerminalGraphic`. Raw pixel data is handled via `ImageDataRef` which
//! supports either inline base64 or a file path reference. Animation frame data
//! uses the same approach.
//!
//! A `GraphicsSnapshot` captures the full graphics state (active placements,
//! scrollback, stored Kitty images, virtual placements and animations) for
//! round-trip persistence. Pixels that several of them share are written once,
//! in `GraphicsSnapshot::buffers`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use base64::Engine;
use serde::{Deserialize, Serialize};

use super::animation::{Animation, AnimationFrame, AnimationState, CompositionMode};
use super::{
    next_graphic_id, GraphicProtocol, GraphicsStore, ImagePlacement, SharedImages, TerminalGraphic,
};

/// Reference to image data - either inline base64 or an external file path
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "value")]
pub enum ImageDataRef {
    /// Base64-encoded RGBA pixel data (portable but larger)
    Inline(String),
    /// Path to external file containing raw RGBA pixel data
    File(String),
    /// Index into [`GraphicsSnapshot::buffers`], for pixels that several
    /// entries of one snapshot share
    Buffer(usize),
}

/// A stored Kitty image, whether or not any placement shows it
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SerializableImage {
    /// Kitty image id.
    pub id: u32,
    /// Width in pixels.
    pub width: usize,
    /// Height in pixels.
    pub height: usize,
    /// Where the pixels live.
    pub data: ImageDataRef,
}

/// Serializable animation frame metadata
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SerializableAnimationFrame {
    /// Frame index within the animation.
    pub frame_number: u32,
    /// Frame width in pixels.
    pub width: usize,
    /// Frame height in pixels.
    pub height: usize,
    /// Delay before the next frame in milliseconds.
    pub delay_ms: u32,
    /// Never displayed by playback.
    #[serde(default)]
    pub gapless: bool,
    /// Horizontal offset within the canvas.
    pub x_offset: u32,
    /// Vertical offset within the canvas.
    pub y_offset: u32,
    /// How the frame composes onto the previous canvas.
    pub composition: CompositionMode,
    /// Where the frame pixels live.
    pub data: ImageDataRef,
}

/// Serializable animation metadata
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SerializableAnimation {
    /// Kitty image id the animation belongs to.
    pub image_id: u32,
    /// Animation frames in order.
    pub frames: Vec<SerializableAnimationFrame>,
    /// Delay applied to frames without their own, in milliseconds.
    pub default_delay_ms: u32,
    /// Playback state.
    pub state: AnimationState,
    /// Index of the frame currently shown.
    pub current_frame: u32,
    /// Total loops requested (0 = infinite).
    pub loop_count: u32,
    /// Loops completed so far.
    pub loops_completed: u32,
    /// Waiting at the last frame for more frames (kitty `s=2`).
    #[serde(default)]
    pub loading: bool,
}

/// Serializable representation of a terminal graphic
///
/// This captures all metadata needed to restore an image placement,
/// including protocol-specific fields and pixel data.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SerializableGraphic {
    /// Unique placement ID
    pub id: u64,
    /// Graphics protocol used
    pub protocol: GraphicProtocol,
    /// Position in terminal (col, row)
    pub position: (usize, usize),
    /// Width in pixels
    pub width: usize,
    /// Height in pixels
    pub height: usize,
    /// Original width in pixels as decoded from source image
    pub original_width: usize,
    /// Original height in pixels as decoded from source image
    pub original_height: usize,
    /// Cell dimensions (cell_width, cell_height) for rendering
    pub cell_dimensions: Option<(u32, u32)>,
    /// Rows scrolled off visible area
    pub scroll_offset_rows: usize,
    /// Row in scrollback buffer
    pub scrollback_row: Option<usize>,

    // Kitty-specific fields
    /// Kitty image id.
    pub kitty_image_id: Option<u32>,
    /// Kitty placement id.
    pub kitty_placement_id: Option<u32>,
    /// Whether this is a virtual (Unicode placeholder) placement.
    pub is_virtual: bool,
    /// Parent image id for relative placements.
    pub parent_image_id: Option<u32>,
    /// Parent placement id for relative placements.
    pub parent_placement_id: Option<u32>,
    /// Horizontal offset relative to the parent, in cells.
    pub relative_x_offset: i32,
    /// Vertical offset relative to the parent, in cells.
    pub relative_y_offset: i32,
    /// Whether the source payload was zlib-compressed.
    pub was_compressed: bool,

    /// Unified placement metadata
    pub placement: ImagePlacement,

    /// Unix time in milliseconds when the graphic entered the store
    /// (0 when unknown, for exports produced before this field existed)
    #[serde(default)]
    pub added_at: u64,

    /// Image pixel data reference
    pub data: ImageDataRef,
}

/// Complete snapshot of graphics state for session persistence
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphicsSnapshot {
    /// Schema version for forward compatibility
    pub version: u32,
    /// Active placements (visible area)
    pub placements: Vec<SerializableGraphic>,
    /// Graphics in scrollback
    pub scrollback: Vec<SerializableGraphic>,
    /// Animations indexed by image ID
    pub animations: Vec<SerializableAnimation>,
    /// Pixel data that several entries share, named by
    /// [`ImageDataRef::Buffer`]
    #[serde(default)]
    pub buffers: Vec<ImageDataRef>,
    /// Stored Kitty images, oldest first
    #[serde(default)]
    pub images: Vec<SerializableImage>,
    /// Virtual (Unicode placeholder) placements
    #[serde(default)]
    pub virtual_placements: Vec<SerializableGraphic>,
}

impl GraphicsSnapshot {
    /// Current schema version
    pub const CURRENT_VERSION: u32 = 1;
}

// --- Conversion: TerminalGraphic -> SerializableGraphic ---

impl From<&TerminalGraphic> for SerializableGraphic {
    fn from(g: &TerminalGraphic) -> Self {
        Self::with_data(g, inline(&g.pixels))
    }
}

impl SerializableGraphic {
    fn with_data(g: &TerminalGraphic, data: ImageDataRef) -> Self {
        Self {
            id: g.id,
            protocol: g.protocol,
            position: g.position,
            width: g.width,
            height: g.height,
            original_width: g.original_width,
            original_height: g.original_height,
            cell_dimensions: g.cell_dimensions,
            scroll_offset_rows: g.scroll_offset_rows,
            scrollback_row: g.scrollback_row,
            kitty_image_id: g.kitty_image_id,
            kitty_placement_id: g.kitty_placement_id,
            is_virtual: g.is_virtual,
            parent_image_id: g.parent_image_id,
            parent_placement_id: g.parent_placement_id,
            relative_x_offset: g.relative_x_offset,
            relative_y_offset: g.relative_y_offset,
            was_compressed: g.was_compressed,
            placement: g.placement.clone(),
            added_at: g.added_at,
            data,
        }
    }

    /// Reject values no placement can hold: callers divide by the cell size,
    /// index the pixels by the image size and add to the position.
    fn validate(&self, pixel_bytes: usize) -> Result<(), GraphicsSerializationError> {
        let limit = u32::MAX as usize;
        let expected = self
            .width
            .checked_mul(self.height)
            .and_then(|pixels| pixels.checked_mul(4));
        if matches!(self.cell_dimensions, Some((0, _) | (_, 0)))
            // A placement without pixel data draws nothing; a short buffer would
            // be read past its end.
            || expected.is_none_or(|bytes| pixel_bytes != 0 && bytes != pixel_bytes)
            || self.position.0 > limit
            || self.position.1 > limit
            || self.scroll_offset_rows > limit
        {
            return Err(GraphicsSerializationError::SerdeError(format!(
                "graphic {} has an invalid size or position",
                self.id
            )));
        }
        Ok(())
    }

    /// Convert back to a TerminalGraphic by resolving the image data reference
    ///
    /// For `ImageDataRef::Inline`, decodes the base64 data directly.
    /// For `ImageDataRef::File`, reads the file contents.
    ///
    /// Returns an error if the data cannot be resolved.
    pub fn to_terminal_graphic(&self) -> Result<TerminalGraphic, GraphicsSerializationError> {
        self.graphic_with(Arc::new(resolve(&self.data)?))
    }

    fn graphic_with(
        &self,
        pixels: Arc<Vec<u8>>,
    ) -> Result<TerminalGraphic, GraphicsSerializationError> {
        self.validate(pixels.len())?;
        Ok(TerminalGraphic {
            id: self.id,
            protocol: self.protocol,
            position: self.position,
            width: self.width,
            height: self.height,
            original_width: self.original_width,
            original_height: self.original_height,
            pixels,
            cell_dimensions: self.cell_dimensions,
            scroll_offset_rows: self.scroll_offset_rows,
            scrollback_row: self.scrollback_row,
            kitty_image_id: self.kitty_image_id,
            kitty_placement_id: self.kitty_placement_id,
            is_virtual: self.is_virtual,
            parent_image_id: self.parent_image_id,
            parent_placement_id: self.parent_placement_id,
            relative_x_offset: self.relative_x_offset,
            relative_y_offset: self.relative_y_offset,
            was_compressed: self.was_compressed,
            placement: self.placement.clone(),
            added_at: self.added_at,
        })
    }

    /// Create a SerializableGraphic with a file reference instead of inline data.
    ///
    /// This writes the pixel data to the given path and stores a reference.
    pub fn with_file_ref(
        graphic: &TerminalGraphic,
        path: &str,
    ) -> Result<Self, GraphicsSerializationError> {
        std::fs::write(path, graphic.pixels.as_ref())
            .map_err(|e| GraphicsSerializationError::FileWrite(path.to_string(), e.to_string()))?;

        let mut sg = SerializableGraphic::from(graphic);
        sg.data = ImageDataRef::File(path.to_string());
        Ok(sg)
    }
}

// --- Conversion: AnimationFrame -> SerializableAnimationFrame ---

impl From<&AnimationFrame> for SerializableAnimationFrame {
    fn from(f: &AnimationFrame) -> Self {
        Self::with_data(f, inline(&f.pixels))
    }
}

impl SerializableAnimationFrame {
    fn with_data(f: &AnimationFrame, data: ImageDataRef) -> Self {
        Self {
            frame_number: f.frame_number,
            width: f.width,
            height: f.height,
            delay_ms: f.delay_ms,
            gapless: f.gapless,
            x_offset: f.x_offset,
            y_offset: f.y_offset,
            composition: f.composition,
            data,
        }
    }

    /// Convert back to an AnimationFrame
    pub fn to_animation_frame(&self) -> Result<AnimationFrame, GraphicsSerializationError> {
        self.frame_with(Arc::new(resolve(&self.data)?))
    }

    /// Composing indexes the buffer by the frame's size, so it must fill it.
    fn frame_with(
        &self,
        pixels: Arc<Vec<u8>>,
    ) -> Result<AnimationFrame, GraphicsSerializationError> {
        check_filled(self.width, self.height, pixels.len(), "animation frame")?;
        Ok(AnimationFrame {
            frame_number: self.frame_number,
            pixels,
            width: self.width,
            height: self.height,
            delay_ms: self.delay_ms,
            gapless: self.gapless,
            x_offset: self.x_offset,
            y_offset: self.y_offset,
            composition: self.composition,
        })
    }
}

// --- Pixel data ---

fn inline(pixels: &[u8]) -> ImageDataRef {
    ImageDataRef::Inline(base64::engine::general_purpose::STANDARD.encode(pixels))
}

/// The bytes of a reference that stands on its own.
fn resolve(data: &ImageDataRef) -> Result<Vec<u8>, GraphicsSerializationError> {
    match data {
        ImageDataRef::Inline(b64) => base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| GraphicsSerializationError::Base64Decode(e.to_string())),
        ImageDataRef::File(path) => std::fs::read(path)
            .map_err(|e| GraphicsSerializationError::FileRead(path.clone(), e.to_string())),
        ImageDataRef::Buffer(index) => Err(GraphicsSerializationError::SerdeError(format!(
            "buffer {index} only resolves as part of its snapshot"
        ))),
    }
}

fn check_filled(
    width: usize,
    height: usize,
    bytes: usize,
    what: &str,
) -> Result<(), GraphicsSerializationError> {
    if width.checked_mul(height).and_then(|p| p.checked_mul(4)) != Some(bytes) {
        return Err(GraphicsSerializationError::SerdeError(format!(
            "{what} of {width}x{height} has {bytes} bytes of pixels"
        )));
    }
    Ok(())
}

/// Writes each buffer with several holders once.
#[derive(Default)]
struct BufferWriter {
    holders: HashMap<*const Vec<u8>, usize>,
    written: HashMap<*const Vec<u8>, usize>,
    buffers: Vec<ImageDataRef>,
}

impl BufferWriter {
    fn hold(&mut self, pixels: &Arc<Vec<u8>>) {
        *self.holders.entry(Arc::as_ptr(pixels)).or_default() += 1;
    }

    fn data(&mut self, pixels: &Arc<Vec<u8>>) -> ImageDataRef {
        let key = Arc::as_ptr(pixels);
        if self.holders.get(&key).is_none_or(|&holders| holders < 2) {
            return inline(pixels);
        }
        let buffers = &mut self.buffers;
        ImageDataRef::Buffer(*self.written.entry(key).or_insert_with(|| {
            buffers.push(inline(pixels));
            buffers.len() - 1
        }))
    }
}

/// The decoded buffers of a snapshot, each shared by all that name it.
struct Buffers {
    listed: Vec<Arc<Vec<u8>>>,
    /// A file named by several entries is read once: all of them are resolved
    /// before the store's limits apply.
    files: HashMap<String, Arc<Vec<u8>>>,
}

impl Buffers {
    fn get(&mut self, data: &ImageDataRef) -> Result<Arc<Vec<u8>>, GraphicsSerializationError> {
        match data {
            ImageDataRef::Buffer(index) => self.listed.get(*index).cloned().ok_or_else(|| {
                GraphicsSerializationError::SerdeError(format!(
                    "buffer {index} is not in the snapshot's {} buffers",
                    self.listed.len()
                ))
            }),
            ImageDataRef::File(path) => {
                if let Some(read) = self.files.get(path) {
                    return Ok(read.clone());
                }
                let read = Arc::new(resolve(data)?);
                self.files.insert(path.clone(), read.clone());
                Ok(read)
            }
            own => resolve(own).map(Arc::new),
        }
    }

    fn graphics(
        &mut self,
        entries: &[SerializableGraphic],
    ) -> Result<Vec<TerminalGraphic>, GraphicsSerializationError> {
        entries
            .iter()
            .map(|sg| sg.graphic_with(self.get(&sg.data)?))
            .collect()
    }
}

// --- GraphicsStore export/import ---

impl GraphicsStore {
    /// Export all graphics state as a serializable snapshot
    ///
    /// This captures active placements, scrollback graphics, stored Kitty
    /// images, virtual placements and animation state. Pixel data is encoded
    /// as base64 inline, once for each buffer.
    pub fn export_snapshot(&self) -> GraphicsSnapshot {
        let placements = self.placements_of_both_screens();
        let scrollback = self.all_scrollback_graphics();
        let mut virtuals: Vec<_> = self.virtual_placements.iter().collect();
        virtuals.sort_by_key(|(key, _)| **key);
        // Oldest first, so that an import evicts in the same order.
        let age = |id: &u32| (self.kitty_entries.get(id).map(|e| e.seq), *id);
        let shared: &SharedImages = &self.shared_images;
        let mut images: Vec<_> = shared.iter().collect();
        images.sort_by_key(|(id, _)| age(id));
        let mut animations: Vec<_> = self.all_animations().values().collect();
        animations.sort_by_key(|anim| age(&anim.image_id));
        let frames = |anim: &Animation| {
            let mut frames: Vec<AnimationFrame> = anim.frames.values().cloned().collect();
            frames.sort_by_key(|f| f.frame_number);
            frames
        };

        let mut writer = BufferWriter::default();
        for g in placements
            .iter()
            .chain(scrollback)
            .chain(virtuals.iter().map(|(_, g)| *g))
        {
            writer.hold(&g.pixels);
        }
        for (_, (_, _, pixels)) in &images {
            writer.hold(pixels);
        }
        for frame in animations.iter().flat_map(|anim| anim.frames.values()) {
            writer.hold(&frame.pixels);
        }

        let mut graphic =
            |g: &TerminalGraphic| SerializableGraphic::with_data(g, writer.data(&g.pixels));
        let placements = placements.iter().map(&mut graphic).collect();
        let scrollback = scrollback.iter().map(&mut graphic).collect();
        let virtual_placements = virtuals.iter().map(|(_, g)| graphic(g)).collect();
        let images = images
            .into_iter()
            .map(|(&id, (width, height, pixels))| SerializableImage {
                id,
                width: *width,
                height: *height,
                data: writer.data(pixels),
            })
            .collect();
        let animations = animations
            .into_iter()
            .map(|anim| SerializableAnimation {
                image_id: anim.image_id,
                frames: frames(anim)
                    .iter()
                    .map(|f| SerializableAnimationFrame::with_data(f, writer.data(&f.pixels)))
                    .collect(),
                default_delay_ms: anim.default_delay_ms,
                state: anim.state,
                current_frame: anim.current_frame,
                loop_count: anim.loop_count,
                loops_completed: anim.loops_completed,
                loading: anim.loading,
            })
            .collect();

        GraphicsSnapshot {
            version: GraphicsSnapshot::CURRENT_VERSION,
            placements,
            scrollback,
            animations,
            buffers: writer.buffers,
            images,
            virtual_placements,
        }
    }

    /// Import graphics state from a serialized snapshot
    ///
    /// This clears existing graphics, stored images, animations and virtual
    /// placements, and restores from the snapshot within the store's limits.
    /// Every graphic gets a new internal id. Returns the number of placements
    /// and scrollback graphics in the store afterwards. A snapshot with
    /// invalid data is an error and changes nothing.
    pub fn import_snapshot(
        &mut self,
        snapshot: &GraphicsSnapshot,
    ) -> Result<usize, GraphicsSerializationError> {
        if snapshot.version > GraphicsSnapshot::CURRENT_VERSION {
            return Err(GraphicsSerializationError::UnsupportedVersion(
                snapshot.version,
                GraphicsSnapshot::CURRENT_VERSION,
            ));
        }

        // Everything is resolved before the store is touched.
        let mut buffers = Buffers {
            listed: snapshot
                .buffers
                .iter()
                .map(|data| resolve(data).map(Arc::new))
                .collect::<Result<_, _>>()?,
            files: HashMap::new(),
        };
        let mut images = Vec::new();
        let mut sizes = HashMap::new();
        for image in &snapshot.images {
            let pixels = buffers.get(&image.data)?;
            check_filled(image.width, image.height, pixels.len(), "image")?;
            sizes.insert(image.id, (image.width, image.height));
            images.push((image.id, image.width, image.height, pixels));
        }
        let mut virtuals = buffers.graphics(&snapshot.virtual_placements)?;
        let mut placements = buffers.graphics(&snapshot.placements)?;
        let mut scrollback = buffers.graphics(&snapshot.scrollback)?;
        let mut animations = Vec::new();
        for sa in &snapshot.animations {
            let mut frames = HashMap::new();
            for sf in &sa.frames {
                let frame = sf.frame_with(buffers.get(&sf.data)?)?;
                if sizes
                    .get(&sa.image_id)
                    .is_some_and(|&size| size != (frame.width, frame.height))
                {
                    return Err(GraphicsSerializationError::SerdeError(format!(
                        "animation frame {} of image {} is not the image's size",
                        frame.frame_number, sa.image_id
                    )));
                }
                frames.insert(frame.frame_number, frame);
            }
            animations.push((sa, frames));
        }

        // The saved ids come from another process and would collide. Their
        // order is kept, as the highest id is the newest placement.
        let mut graphics: Vec<&mut TerminalGraphic> = virtuals
            .iter_mut()
            .chain(&mut placements)
            .chain(&mut scrollback)
            .collect();
        graphics.sort_by_key(|g| g.id);
        for g in graphics {
            g.id = next_graphic_id();
        }

        self.remove_all_graphics();
        for (id, width, height, pixels) in images {
            self.store_kitty_image_shared(id, width, height, pixels);
        }
        for graphic in virtuals {
            self.add_virtual_placement(graphic);
        }
        for graphic in placements {
            self.add_graphic(graphic);
        }
        for graphic in scrollback {
            self.add_scrollback_graphic(graphic);
        }
        for (sa, frames) in animations {
            self.restore_animation(sa, frames);
        }
        self.sync_shared_budget();

        Ok(self.placements.len() + self.scrollback.len())
    }

    /// Everything an import replaces.
    fn remove_all_graphics(&mut self) {
        self.clear();
        self.clear_scrollback_graphics();
        self.virtual_placements.clear();
        let stored: HashSet<u32> = self
            .shared_images
            .keys()
            .chain(self.animations.keys())
            .copied()
            .collect();
        self.free_kitty_data(stored);
    }

    /// Serialize the graphics snapshot to JSON
    pub fn export_json(&self) -> Result<String, GraphicsSerializationError> {
        let snapshot = self.export_snapshot();
        serde_json::to_string(&snapshot)
            .map_err(|e| GraphicsSerializationError::SerdeError(e.to_string()))
    }

    /// Import graphics state from JSON
    pub fn import_json(&mut self, json: &str) -> Result<usize, GraphicsSerializationError> {
        let snapshot: GraphicsSnapshot = serde_json::from_str(json)
            .map_err(|e| GraphicsSerializationError::SerdeError(e.to_string()))?;
        self.import_snapshot(&snapshot)
    }

    /// Add a graphic directly to scrollback storage
    fn add_scrollback_graphic(&mut self, graphic: TerminalGraphic) {
        let max = self.limits().max_scrollback_graphics;
        if self.scrollback.len() >= max {
            self.scrollback.remove(0);
        }
        self.scrollback.push(graphic);
        self.enforce_placement_budget();
    }

    /// Restore a complete animation from serialized state
    fn restore_animation(
        &mut self,
        sa: &SerializableAnimation,
        frames: HashMap<u32, AnimationFrame>,
    ) {
        let mut anim = Animation::new(sa.image_id, sa.default_delay_ms);
        for (_, frame) in frames {
            anim.add_frame(frame);
        }
        anim.state = sa.state;
        anim.current_frame = sa.current_frame;
        anim.loop_count = sa.loop_count;
        anim.loops_completed = sa.loops_completed;
        anim.loading = sa.loading;
        // The frame's time is not saved, and playback never advances without one.
        if anim.state == AnimationState::Playing {
            anim.frame_start_time = Some(std::time::Instant::now());
        }

        // A restored animation counts against the same store budget as a
        // live one (SEC-001): replace any prior state, then make room.
        self.remove_animation(sa.image_id);
        let image = self.shared_images.get(&sa.image_id).map(|(_, _, p)| p);
        let bytes = anim
            .frames
            .values()
            .filter(|f| !image.is_some_and(|p| Arc::ptr_eq(p, &f.pixels)))
            .fold(0usize, |acc, f| acc.saturating_add(f.pixels.len()));
        if !self.make_kitty_room(sa.image_id, bytes) {
            return;
        }
        self.animations.insert(sa.image_id, anim);
        self.resync_kitty_entry(sa.image_id);
    }
}

/// Errors that can occur during graphics serialization/deserialization
#[derive(Debug, Clone)]
pub enum GraphicsSerializationError {
    /// Base64 decoding failed
    Base64Decode(String),
    /// Failed to read external image file
    FileRead(String, String),
    /// Failed to write external image file
    FileWrite(String, String),
    /// JSON serialization/deserialization error
    SerdeError(String),
    /// Unsupported snapshot version
    UnsupportedVersion(u32, u32),
}

impl std::fmt::Display for GraphicsSerializationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Base64Decode(msg) => write!(f, "Base64 decode error: {}", msg),
            Self::FileRead(path, msg) => {
                write!(f, "Failed to read image file '{}': {}", path, msg)
            }
            Self::FileWrite(path, msg) => {
                write!(f, "Failed to write image file '{}': {}", path, msg)
            }
            Self::SerdeError(msg) => write!(f, "Serialization error: {}", msg),
            Self::UnsupportedVersion(got, max) => {
                write!(
                    f,
                    "Unsupported snapshot version {} (max supported: {})",
                    got, max
                )
            }
        }
    }
}

impl std::error::Error for GraphicsSerializationError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graphics::{next_graphic_id, GraphicProtocol, ImagePlacement};

    fn create_test_graphic() -> TerminalGraphic {
        // 2x2 RGBA image
        let pixels = vec![
            255, 0, 0, 255, // red
            0, 255, 0, 255, // green
            0, 0, 255, 255, // blue
            255, 255, 0, 255, // yellow
        ];
        let mut g = TerminalGraphic::new(
            next_graphic_id(),
            GraphicProtocol::Kitty,
            (5, 10),
            2,
            2,
            pixels,
        );
        g.kitty_image_id = Some(42);
        g.kitty_placement_id = Some(1);
        g.was_compressed = true;
        g.placement = ImagePlacement {
            z_index: 3,
            preserve_aspect_ratio: true,
            ..Default::default()
        };
        g
    }

    #[test]
    fn test_serializable_graphic_round_trip() {
        let original = create_test_graphic();
        let serializable = SerializableGraphic::from(&original);

        // Check metadata preserved
        assert_eq!(serializable.id, original.id);
        assert_eq!(serializable.protocol, GraphicProtocol::Kitty);
        assert_eq!(serializable.position, (5, 10));
        assert_eq!(serializable.width, 2);
        assert_eq!(serializable.height, 2);
        assert_eq!(serializable.kitty_image_id, Some(42));
        assert!(serializable.was_compressed);
        assert_eq!(serializable.placement.z_index, 3);

        // Convert back
        let restored = serializable.to_terminal_graphic().unwrap();
        assert_eq!(restored.id, original.id);
        assert_eq!(restored.protocol, original.protocol);
        assert_eq!(restored.position, original.position);
        assert_eq!(restored.width, original.width);
        assert_eq!(restored.height, original.height);
        assert_eq!(restored.original_width, original.original_width);
        assert_eq!(restored.original_height, original.original_height);
        assert_eq!(restored.pixels.as_ref(), original.pixels.as_ref());
        assert_eq!(restored.kitty_image_id, original.kitty_image_id);
        assert_eq!(restored.kitty_placement_id, original.kitty_placement_id);
        assert_eq!(restored.was_compressed, original.was_compressed);
        assert_eq!(restored.placement, original.placement);
    }

    #[test]
    fn test_serializable_graphic_json_round_trip() {
        let original = create_test_graphic();
        let serializable = SerializableGraphic::from(&original);

        let json = serde_json::to_string(&serializable).unwrap();
        let deserialized: SerializableGraphic = serde_json::from_str(&json).unwrap();
        let restored = deserialized.to_terminal_graphic().unwrap();

        assert_eq!(restored.id, original.id);
        assert_eq!(restored.pixels.as_ref(), original.pixels.as_ref());
        assert_eq!(restored.placement.z_index, 3);
    }

    #[test]
    fn test_graphics_store_snapshot_round_trip() {
        let mut store = GraphicsStore::new();

        // Add some graphics
        let g1 = create_test_graphic();
        let g2 = TerminalGraphic::new(
            next_graphic_id(),
            GraphicProtocol::Sixel,
            (0, 0),
            4,
            1,
            vec![128u8; 16],
        );
        store.add_graphic(g1.clone());
        store.add_graphic(g2.clone());

        // Export
        let snapshot = store.export_snapshot();
        assert_eq!(snapshot.version, GraphicsSnapshot::CURRENT_VERSION);
        assert_eq!(snapshot.placements.len(), 2);
        assert_eq!(snapshot.scrollback.len(), 0);

        // Import into a new store
        let mut store2 = GraphicsStore::new();
        let count = store2.import_snapshot(&snapshot).unwrap();
        assert_eq!(count, 2);
        assert_eq!(store2.graphics_count(), 2);

        // Verify first graphic
        let restored = &store2.all_graphics()[0];
        assert_eq!(restored.protocol, GraphicProtocol::Kitty);
        assert_eq!(restored.position, (5, 10));
        assert_eq!(restored.pixels.as_ref(), g1.pixels.as_ref());
    }

    #[test]
    fn test_graphics_store_json_round_trip() {
        let mut store = GraphicsStore::new();
        store.add_graphic(create_test_graphic());

        let json = store.export_json().unwrap();
        assert!(!json.is_empty());

        let mut store2 = GraphicsStore::new();
        let count = store2.import_json(&json).unwrap();
        assert_eq!(count, 1);
        assert_eq!(store2.graphics_count(), 1);
    }

    #[test]
    fn test_graphics_store_export_with_scrollback() {
        let mut store = GraphicsStore::new();

        // Add active graphic
        store.add_graphic(create_test_graphic());

        // Simulate scrollback: add graphic, scroll it off
        let mut g = TerminalGraphic::new(
            next_graphic_id(),
            GraphicProtocol::Sixel,
            (0, 0),
            10,
            4,
            vec![0u8; 160],
        );
        g.set_cell_dimensions(8, 2);
        store.add_graphic(g);

        // Scroll up enough to push it to scrollback
        store.adjust_for_scroll_up_with_scrollback(10, 0, 23, 0);

        let snapshot = store.export_snapshot();
        // One active graphic remains, the other went to scrollback
        assert_eq!(snapshot.placements.len(), 1);
        assert_eq!(snapshot.scrollback.len(), 1);

        // Round trip
        let mut store2 = GraphicsStore::new();
        let count = store2.import_snapshot(&snapshot).unwrap();
        assert_eq!(count, 2);
        assert_eq!(store2.graphics_count(), 1);
        assert_eq!(store2.scrollback_count(), 1);
    }

    #[test]
    fn test_graphics_store_export_with_animations() {
        let mut store = GraphicsStore::new();

        // Add animated graphic
        let g = create_test_graphic();
        let image_id = g.kitty_image_id.unwrap();
        store.add_graphic(g);

        // Add animation frames
        let frame1 = AnimationFrame::new(1, vec![255u8; 16], 2, 2).with_delay(100);
        let frame2 = AnimationFrame::new(2, vec![128u8; 16], 2, 2).with_delay(200);
        store.add_animation_frame(image_id, frame1);
        store.add_animation_frame(image_id, frame2);

        let snapshot = store.export_snapshot();
        assert_eq!(snapshot.animations.len(), 1);
        assert_eq!(snapshot.animations[0].image_id, image_id);
        assert_eq!(snapshot.animations[0].frames.len(), 2);

        // Round trip
        let mut store2 = GraphicsStore::new();
        store2.import_snapshot(&snapshot).unwrap();
        let anim = store2.get_animation(image_id).unwrap();
        assert_eq!(anim.frame_count(), 2);
        assert_eq!(anim.default_delay_ms, 100);
    }

    /// The running totals must equal a recount of what the store holds.
    fn assert_counts_exact(store: &mut GraphicsStore) {
        let kitty: usize = store
            .kitty_entries
            .keys()
            .map(|&id| store.kitty_id_bytes(id))
            .sum();
        assert_eq!(store.kitty_retained_bytes(), kitty);
        store.settle_ledger();
        assert_eq!(store.ledger.total(), store.retained_bytes());
        assert_eq!(store.ledger.placed(), store.placement_retained_bytes());
    }

    #[test]
    fn test_import_counts_shared_buffers_once() {
        let mut store = GraphicsStore::new();
        store.store_kitty_image(42, 2, 2, vec![7u8; 16]);
        let (_, _, root) = store.get_kitty_image(42).unwrap();
        store.add_animation_frame(42, AnimationFrame::new_shared(1, root.clone(), 2, 2));
        store.add_animation_frame(42, AnimationFrame::new(2, vec![9u8; 16], 2, 2));
        let mut shown = create_test_graphic();
        shown.pixels = root;
        store.add_graphic(shown);

        // Room for the two buffers and no more: counting the image's frame
        // again would drop the animation.
        let mut restored = GraphicsStore::with_limits(crate::graphics::GraphicsLimits {
            max_total_memory: 32,
            ..Default::default()
        });
        restored.store_kitty_image(5, 2, 2, vec![1u8; 16]);
        assert_eq!(
            restored.import_snapshot(&store.export_snapshot()).unwrap(),
            1
        );
        assert!(restored.get_kitty_image(5).is_none());
        assert_eq!(restored.get_animation(42).unwrap().frame_count(), 2);
        assert_eq!(restored.kitty_retained_bytes(), 32);
        assert_counts_exact(&mut restored);
    }

    #[test]
    fn test_import_past_the_memory_limit_returns_what_is_left() {
        let mut store = GraphicsStore::new();
        for _ in 0..10 {
            store.add_graphic(create_test_graphic_unnamed());
        }
        let mut restored = GraphicsStore::with_limits(crate::graphics::GraphicsLimits {
            max_total_memory: 48,
            ..Default::default()
        });
        assert_eq!(
            restored.import_snapshot(&store.export_snapshot()).unwrap(),
            3
        );
        assert_eq!(restored.graphics_count(), 3);
        assert_counts_exact(&mut restored);
    }

    fn create_test_graphic_unnamed() -> TerminalGraphic {
        let mut g = create_test_graphic();
        g.kitty_image_id = None;
        g.kitty_placement_id = None;
        g
    }

    #[test]
    fn test_unsupported_version() {
        let snapshot = GraphicsSnapshot {
            version: 999,
            placements: vec![],
            scrollback: vec![],
            animations: vec![],
            buffers: vec![],
            images: vec![],
            virtual_placements: vec![],
        };

        let mut store = GraphicsStore::new();
        let result = store.import_snapshot(&snapshot);
        assert!(result.is_err());
        match result.unwrap_err() {
            GraphicsSerializationError::UnsupportedVersion(got, max) => {
                assert_eq!(got, 999);
                assert_eq!(max, GraphicsSnapshot::CURRENT_VERSION);
            }
            _ => panic!("Expected UnsupportedVersion error"),
        }
    }

    #[test]
    fn test_empty_snapshot() {
        let mut store = GraphicsStore::new();
        store.add_graphic(create_test_graphic());
        assert_eq!(store.graphics_count(), 1);

        // Import empty snapshot should clear existing
        let empty = GraphicsSnapshot {
            version: 1,
            placements: vec![],
            scrollback: vec![],
            animations: vec![],
            buffers: vec![],
            images: vec![],
            virtual_placements: vec![],
        };
        let count = store.import_snapshot(&empty).unwrap();
        assert_eq!(count, 0);
        assert_eq!(store.graphics_count(), 0);
    }

    #[test]
    fn test_file_ref_round_trip() {
        let graphic = create_test_graphic();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test_image.rgba");
        let path_str = path.to_str().unwrap();

        let sg = SerializableGraphic::with_file_ref(&graphic, path_str).unwrap();
        assert!(matches!(sg.data, ImageDataRef::File(_)));

        // Verify file was written
        let file_data = std::fs::read(&path).unwrap();
        assert_eq!(file_data, graphic.pixels.as_ref().as_slice());

        // Restore from file ref
        let restored = sg.to_terminal_graphic().unwrap();
        assert_eq!(restored.pixels.as_ref(), graphic.pixels.as_ref());
    }

    #[test]
    fn test_image_data_ref_serialization() {
        let inline = ImageDataRef::Inline("dGVzdA==".to_string());
        let json = serde_json::to_string(&inline).unwrap();
        let deserialized: ImageDataRef = serde_json::from_str(&json).unwrap();
        match deserialized {
            ImageDataRef::Inline(data) => assert_eq!(data, "dGVzdA=="),
            _ => panic!("Expected Inline variant"),
        }

        let file_ref = ImageDataRef::File("/tmp/test.rgba".to_string());
        let json = serde_json::to_string(&file_ref).unwrap();
        let deserialized: ImageDataRef = serde_json::from_str(&json).unwrap();
        match deserialized {
            ImageDataRef::File(path) => assert_eq!(path, "/tmp/test.rgba"),
            _ => panic!("Expected File variant"),
        }
    }

    #[test]
    fn test_all_protocols_serialize() {
        for protocol in [
            GraphicProtocol::Sixel,
            GraphicProtocol::ITermInline,
            GraphicProtocol::Kitty,
        ] {
            let g = TerminalGraphic::new(
                next_graphic_id(),
                protocol,
                (0, 0),
                1,
                1,
                vec![255, 0, 0, 255],
            );
            let sg = SerializableGraphic::from(&g);
            let json = serde_json::to_string(&sg).unwrap();
            let deserialized: SerializableGraphic = serde_json::from_str(&json).unwrap();
            let restored = deserialized.to_terminal_graphic().unwrap();
            assert_eq!(restored.protocol, protocol);
        }
    }

    #[test]
    fn test_placement_metadata_preserved() {
        let mut g = create_test_graphic();
        g.placement = ImagePlacement {
            display_mode: crate::graphics::ImageDisplayMode::Download,
            requested_width: crate::graphics::ImageDimension::pixels(100.0),
            requested_height: crate::graphics::ImageDimension::cells(5.0),
            preserve_aspect_ratio: false,
            columns: Some(10),
            rows: Some(5),
            z_index: -1,
            x_offset: 2,
            y_offset: 3,
            source_x: 4,
            source_y: 5,
            source_width: 80,
            source_height: 40,
            buffer: crate::graphics::PlacementBuffer::Primary,
        };

        let sg = SerializableGraphic::from(&g);
        let json = serde_json::to_string(&sg).unwrap();
        let deserialized: SerializableGraphic = serde_json::from_str(&json).unwrap();
        let restored = deserialized.to_terminal_graphic().unwrap();

        assert_eq!(
            restored.placement.display_mode,
            crate::graphics::ImageDisplayMode::Download
        );
        assert_eq!(restored.placement.requested_width.value, 100.0);
        assert_eq!(
            restored.placement.requested_width.unit,
            crate::graphics::ImageSizeUnit::Pixels
        );
        assert_eq!(restored.placement.requested_height.value, 5.0);
        assert_eq!(
            restored.placement.requested_height.unit,
            crate::graphics::ImageSizeUnit::Cells
        );
        assert!(!restored.placement.preserve_aspect_ratio);
        assert_eq!(restored.placement.columns, Some(10));
        assert_eq!(restored.placement.rows, Some(5));
        assert_eq!(restored.placement.z_index, -1);
        assert_eq!(restored.placement.x_offset, 2);
        assert_eq!(restored.placement.y_offset, 3);
        assert_eq!(restored.placement.source_x, 4);
        assert_eq!(restored.placement.source_y, 5);
        assert_eq!(restored.placement.source_width, 80);
        assert_eq!(restored.placement.source_height, 40);
    }

    #[test]
    fn test_placement_json_without_source_fields_uses_defaults() {
        // Snapshots written before the source-crop fields existed must still
        // deserialize: #[serde(default)] fills 0 (full-image crop) values.
        let mut g = create_test_graphic();
        g.placement.x_offset = 2;
        let sg = SerializableGraphic::from(&g);
        let mut value = serde_json::to_value(&sg).unwrap();
        let placement = value.get_mut("placement").expect("placement field");
        for key in ["source_x", "source_y", "source_width", "source_height"] {
            placement.as_object_mut().unwrap().remove(key);
        }
        let deserialized: SerializableGraphic = serde_json::from_value(value).unwrap();
        let restored = deserialized.to_terminal_graphic().unwrap();
        assert_eq!(restored.placement.source_x, 0);
        assert_eq!(restored.placement.source_y, 0);
        assert_eq!(restored.placement.source_width, 0);
        assert_eq!(restored.placement.source_height, 0);
        assert_eq!(restored.placement.x_offset, 2);
    }

    #[test]
    fn test_placement_buffer_marker_survives_a_round_trip() {
        // The buffer-ownership marker serializes with the placement, so a
        // restored snapshot keeps following its own buffer's reflow.
        let mut g = create_test_graphic();
        g.placement.buffer = crate::graphics::PlacementBuffer::Alternate;
        let sg = SerializableGraphic::from(&g);
        let deserialized: SerializableGraphic =
            serde_json::from_str(&serde_json::to_string(&sg).unwrap()).unwrap();
        let restored = deserialized.to_terminal_graphic().unwrap();
        assert_eq!(
            restored.placement.buffer,
            crate::graphics::PlacementBuffer::Alternate
        );
    }

    #[test]
    fn test_placement_json_without_buffer_marker_defaults_to_primary() {
        // Snapshots written before the marker existed must still deserialize:
        // #[serde(default)] fills Primary, the only buffer placements
        // followed then.
        let mut g = create_test_graphic();
        g.placement.buffer = crate::graphics::PlacementBuffer::Alternate;
        let sg = SerializableGraphic::from(&g);
        let mut value = serde_json::to_value(&sg).unwrap();
        let placement = value.get_mut("placement").expect("placement field");
        placement.as_object_mut().unwrap().remove("buffer");
        let deserialized: SerializableGraphic = serde_json::from_value(value).unwrap();
        let restored = deserialized.to_terminal_graphic().unwrap();
        assert_eq!(
            restored.placement.buffer,
            crate::graphics::PlacementBuffer::Primary
        );
    }
}
