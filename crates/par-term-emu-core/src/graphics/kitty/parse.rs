//! Kitty APC parsing: chunk accumulation, key/value parsing, payload
//! assembly and decompression, and placement/graphic construction.

use super::*;

/// Accessor selecting the parser field a control key writes to.
type ParamSlot<T> = fn(&mut KittyParser) -> &mut Option<T>;

/// Control keys whose value is a plain unsigned integer stored in one
/// field, independent of the action: `i=`/`p=` image and placement ids,
/// `x=`/`y=`/`w=`/`h=` the source rectangle, `P=`/`Q=` the parent ids.
const UNSIGNED_PARAMS: &[(&str, ParamSlot<u32>)] = &[
    ("i", |p| &mut p.image_id),
    ("p", |p| &mut p.placement_id),
    ("x", |p| &mut p.source_x),
    ("y", |p| &mut p.source_y),
    ("w", |p| &mut p.source_width),
    ("h", |p| &mut p.source_height),
    ("P", |p| &mut p.parent_image_id),
    ("Q", |p| &mut p.parent_placement_id),
];

/// Signed counterparts: `H=`/`V=` relative offsets in cells. `V=` is
/// parsed unconditionally (like `H=`); the offset is only *applied* when a
/// parent (`P=`) is set (see build_graphic), so storing it early removes
/// the asymmetry where `V=` was dropped unless `P=` had already been
/// parsed. Not to be confused with `v=` (height).
const SIGNED_PARAMS: &[(&str, ParamSlot<i32>)] = &[
    ("H", |p| &mut p.relative_x_offset),
    ("V", |p| &mut p.relative_y_offset),
];

impl KittyParser {
    /// Create a new parser
    pub fn new() -> Self {
        Self::default()
    }

    /// Reset parser state for new transmission
    pub fn reset(&mut self) {
        let retain_temp_files = self.retain_temp_files;
        let allow_file_media = self.allow_file_media;
        let parked = std::mem::take(&mut self.parked);
        *self = Self::default();
        self.retain_temp_files = retain_temp_files;
        self.allow_file_media = allow_file_media;
        self.parked = parked;
    }

    /// Make the transmission `payload` continues the live one, before the
    /// caller parses `payload` into it. A payload carrying `i=` continues
    /// the open transmission with that id; one without continues the most
    /// recently fed open transmission — a bare `m=` frame, or kitty-doom's
    /// final `a=f` chunk that names no image. A payload whose `a=` action
    /// differs from the matched transmission's is a command of its own
    /// (a probe or put between chunks) and resumes nothing, so the caller's
    /// own park-and-run applies. No match leaves the live parser as is.
    pub(crate) fn resume_transmission(&mut self, payload: &str) {
        let (mut action, mut image_id) = (None, None);
        let params = payload
            .split_once(';')
            .map_or(payload, |(params, _)| params);
        for (key, value) in params.split(',').filter_map(|pair| pair.split_once('=')) {
            match key {
                "a" => {
                    if let Some(c) = value.chars().next() {
                        action = Some(KittyAction::from_char(c).unwrap_or_default());
                    }
                }
                "i" => image_id = Some(value.parse::<u32>().ok().filter(|&id| id != 0)),
                _ => {}
            }
        }

        // The list is oldest first, so its last entry is the transmission
        // fed most recently: the only one a chunk naming no image can mean.
        let index = match image_id {
            Some(id) => self.parked.iter().position(|p| p.image_id == id),
            None => self.parked.len().checked_sub(1),
        };
        if let Some(index) =
            index.filter(|&index| action.is_none_or(|a| a == self.parked[index].action))
        {
            let mut resumed = self.parked.remove(index);
            resumed.allow_file_media = self.allow_file_media;
            resumed.retain_temp_files = self.retain_temp_files;
            resumed.parked = std::mem::take(&mut self.parked);
            *self = resumed;
        }
    }

    /// After parsing a chunk, file the live transmission away if it still
    /// has chunks outstanding, leaving a fresh live parser for the next
    /// payload — so every open transmission is parked between its chunks
    /// and none is privileged. It replaces a parked one with its image id
    /// (the id would otherwise name two streams), and at the cap the one fed
    /// least recently is dropped. A transmission that completed or failed
    /// has already been reset and is left alone.
    pub(crate) fn park_transmission(&mut self) {
        if !self.more_chunks {
            return;
        }
        // The live parser owns the list; the one being filed away must not
        // carry it, or the next lift would hand it a stale copy.
        let mut parked = std::mem::take(&mut self.parked);
        parked.retain(|p| p.image_id != self.image_id);
        if parked.len() >= MAX_OPEN_KITTY_TRANSMISSIONS {
            parked.remove(0);
        }
        let open = std::mem::replace(
            self,
            Self {
                retain_temp_files: self.retain_temp_files,
                allow_file_media: self.allow_file_media,
                ..Self::default()
            },
        );
        parked.push(open);
        self.parked = parked;
    }

    /// Drop every parked transmission, as any delete command does.
    pub(crate) fn abort_transmissions(&mut self) {
        self.parked.clear();
    }

    #[cfg(test)]
    pub(crate) fn open_transmissions(&self) -> usize {
        self.parked.len()
    }

    /// Parse a Kitty graphics payload
    ///
    /// Format: `key=value,key=value,...;base64data`
    pub fn parse_chunk(&mut self, payload: &str) -> Result<bool, GraphicsError> {
        // Split into params and data
        let (params_str, data_str) = payload.split_once(';').unwrap_or((payload, ""));

        // m= defaults to 0: a command without it ends its transmission.
        self.more_chunks = false;

        // Parse key=value pairs
        // The protocol gives key order no meaning, and `a=` decides what
        // other keys mean, so it goes first.
        let pairs = || params_str.split(',').filter_map(|p| p.split_once('='));
        let action = pairs().filter(|(key, _)| *key == "a");
        for (key, value) in action.chain(pairs().filter(|(key, _)| *key != "a")) {
            self.apply_param(key, value);
        }

        // Resolve delete criteria after the whole key=value list has been
        // parsed: emitters disagree on key order (Herdr sends `d=` before
        // `i=`/`p=`, e.g. `a=d,d=I,i=<id>`), so resolving while scanning
        // would see `image_id`/`placement_id` still unset and silently
        // no-op the delete. `delete_spec` lasts across chunks, so a `d=`
        // seen in an earlier chunk re-resolves once later params arrive.
        if let Some(spec) = self.delete_spec.clone() {
            self.parse_delete_target(&spec);
        }

        if !data_str.is_empty() {
            self.accumulate_data(data_str)?;
        }

        // Return true if more chunks expected
        Ok(self.more_chunks)
    }

    /// Apply one `key=value` control parameter. Overloaded keys (`s`, `v`,
    /// `c`, `r`, `z`, `X`, `Y`) read `self.action`, so [`Self::parse_chunk`]
    /// applies `a=` before them.
    fn apply_param(&mut self, key: &str, value: &str) {
        if let Some((_, slot)) = UNSIGNED_PARAMS.iter().find(|(k, _)| *k == key) {
            // In kitty an id of 0 is no id, for the image and for the parent.
            let zero_is_none = matches!(key, "i" | "P");
            *slot(self) = value.parse().ok().filter(|&v| v != 0 || !zero_is_none);
            return;
        }
        if let Some((_, slot)) = SIGNED_PARAMS.iter().find(|(k, _)| *k == key) {
            *slot(self) = value.parse().ok();
            return;
        }
        match key {
            "a" => {
                if let Some(c) = value.chars().next() {
                    self.action = KittyAction::from_char(c).unwrap_or_default();
                }
            }
            "f" => {
                if let Ok(code) = value.parse::<u32>() {
                    self.format = KittyFormat::from_code(code).unwrap_or_default();
                }
            }
            "t" => {
                if let Some(c) = value.chars().next() {
                    self.medium = KittyMedium::from_char(c).unwrap_or_default();
                }
            }
            "s" => {
                // Animation control state (for AnimationControl action) takes priority
                if self.action == KittyAction::AnimationControl {
                    self.animation_control = AnimationControl::from_value(value);
                    debug_log!(
                        "KITTY",
                        "Parsed animation control: s={} -> {:?}",
                        value,
                        self.animation_control
                    );
                } else {
                    // Otherwise it's width
                    self.width = value.parse().ok();
                }
            }
            "v" => {
                // v= is overloaded: height for images, num_plays for animation control
                if self.action == KittyAction::AnimationControl {
                    // Number of times to play animation (v= for animation control)
                    // Per Kitty spec: v=0 ignored, v=1 infinite, v=N means play N times total
                    self.num_plays = value.parse().ok();
                } else {
                    // Height for image transmission/display
                    self.height = value.parse().ok();
                }
            }
            // `c=` is the base frame of a new frame (`a=f`) and the frame to show
            // (`a=a`); the composition mode is `X=`.
            "c" => match self.action {
                KittyAction::Frame => self.base_frame = value.parse().ok(),
                KittyAction::AnimationControl => self.current_frame = value.parse().ok(),
                _ => self.columns = value.parse().ok(),
            },
            "r" => {
                // Frame number (for Frame action) takes priority
                if matches!(
                    self.action,
                    KittyAction::Frame | KittyAction::AnimationControl
                ) {
                    self.frame_number = value.parse().ok();
                } else {
                    // Otherwise it's rows
                    self.rows = value.parse().ok();
                }
            }
            // On `a=f`, `X=` is the composition mode and `Y=` the background color.
            "X" => {
                if self.action == KittyAction::Frame {
                    self.frame_composition =
                        value.chars().next().and_then(CompositionMode::from_char);
                } else {
                    self.x_offset = value.parse().ok();
                }
            }
            "Y" => {
                if self.action == KittyAction::Frame {
                    self.background_color = value.parse().ok();
                } else {
                    self.y_offset = value.parse().ok();
                }
            }
            "m" => {
                self.more_chunks = value == "1";
            }
            "d" => {
                // Resolved after the full key=value list is parsed, so
                // `d=` may precede its identifying params (see parse_chunk).
                self.delete_spec = Some(value.to_string());
            }
            "U" => {
                // Virtual placement
                self.is_virtual = value == "1";
            }
            "o" => {
                // Compression format
                if let Some(c) = value.chars().next() {
                    if let Some(comp) = KittyCompression::from_char(c) {
                        self.compression = comp;
                    }
                }
            }
            "z" => {
                // z= is overloaded, and the two meanings are separate fields
                // with separate parse paths. Image commands (t/T/p and the
                // delete forms) take a SIGNED z-index — per the spec's
                // layout section, "negative z-index values mean that the
                // images will be drawn under the text". Animation commands
                // (a=f, a=a) take the frame gap, also signed per the spec's
                // animation section: positive sets the gap in ms, z=0 is
                // ignored, and negative creates a gapless frame.
                if matches!(
                    self.action,
                    KittyAction::Frame | KittyAction::AnimationControl
                ) {
                    self.frame_gap_ms = value.parse().ok();
                } else {
                    self.z_index = value.parse().ok();
                }
            }
            "q" => {
                // Quietness level (0 = reply, 1 = suppress OK, 2 = suppress all)
                if let Ok(level) = value.parse::<u8>() {
                    self.quietness = level;
                }
            }
            "C" => {
                // C=1: do not move the cursor after display; C=0 or
                // omitted keeps the default (cursor advances below
                // the image) — terminal layer applies the move.
                self.suppress_cursor_move = value == "1";
            }
            _ => {}
        }
    }

    /// Decode one chunk's base64 payload and append it to the transmission,
    /// charging it to the one [`MAX_KITTY_PAYLOAD_BYTES`] budget every open
    /// transmission shares.
    fn accumulate_data(&mut self, data_str: &str) -> Result<(), GraphicsError> {
        let decoded = base64::Engine::decode(&crate::graphics::IMAGE_BASE64, data_str)
            .map_err(|e| GraphicsError::Base64Error(e.to_string()))?;
        let parked_bytes: usize = self.parked.iter().map(|p| p.data_bytes).sum();
        if parked_bytes + self.data_bytes + decoded.len() > MAX_KITTY_PAYLOAD_BYTES {
            // Over the cap: drop this transmission entirely, so a later
            // chunk of it starts from zero rather than the overflow, and
            // its bytes return to the budget the others still share.
            // The keys stay, so the error reply can name the image.
            self.data = Vec::new();
            self.data_bytes = 0;
            self.more_chunks = false;
            return Err(GraphicsError::KittyError(format!(
                "payload exceeds {} bytes",
                MAX_KITTY_PAYLOAD_BYTES
            )));
        }
        self.data_bytes += decoded.len();
        if self.data.is_empty() {
            self.data = decoded;
        } else {
            self.data.extend_from_slice(&decoded);
        }
        Ok(())
    }

    /// Resolve delete target specification after all parameters are parsed.
    ///
    /// The letters are the spec's deleting-section grammar (each has a
    /// lowercase form that keeps stored data and an uppercase form that
    /// frees it): `a`/`A` every placement on screen, `c`/`C` intersecting
    /// the cursor, `f`/`F` the animation frames of image `i=`, `i`/`I` the
    /// image `i=` names (with `p=` only that placement), `p`/`P` the cell
    /// at `x=`,`y=`, `q`/`Q` that cell with z-index `z=`, `r`/`R` ids in
    /// `x=`..`y=` (kitty 0.33+), `x`/`X` column `x=`, `y`/`Y` row `y=`,
    /// `z`/`Z` z-index `z=`. Identifying parameters may follow `d=` (as in
    /// Herdr's `a=d,d=I,i=<id>` / `a=d,d=i,i=<id>,p=<pid>` ordering).
    pub(super) fn parse_delete_target(&mut self, value: &str) {
        self.delete_frees_data = false;
        let Some(c) = value.chars().next() else {
            self.delete_target = None;
            return;
        };
        self.delete_frees_data = c.is_ascii_uppercase();
        self.delete_target = match c.to_ascii_lowercase() {
            'a' => Some(KittyDeleteTarget::All),
            'c' => Some(KittyDeleteTarget::AtCursor),
            'f' => Some(KittyDeleteTarget::Frames),
            // `p=0` names no placement, as an absent `p` does.
            'i' => self
                .image_id
                .map(|iid| KittyDeleteTarget::ById(iid, self.placement_id.filter(|&p| p != 0))),
            'p' => match (self.source_x, self.source_y) {
                (Some(x), Some(y)) => Some(KittyDeleteTarget::ByCell(x, y)),
                _ => None,
            },
            'q' => match (self.source_x, self.source_y, self.z_index) {
                (Some(x), Some(y), Some(z)) => Some(KittyDeleteTarget::ByCellZ(x, y, z)),
                _ => None,
            },
            'r' => match (self.source_x, self.source_y) {
                (Some(x), Some(y)) => Some(KittyDeleteTarget::ByIdRange(x, y)),
                _ => None,
            },
            'x' => self.source_x.map(KittyDeleteTarget::ByColumn),
            'y' => self.source_y.map(KittyDeleteTarget::ByRow),
            'z' => self.z_index.map(KittyDeleteTarget::ByZIndex),
            _ => None,
        };
    }

    /// Get accumulated data, decompressing if necessary.
    ///
    /// Decompression failures propagate (SEC-116): the old raw-bytes
    /// fallback fed compressed bytes to the pixel decoder on a limit
    /// error — garbage at best, an attack surface at worst.
    pub fn get_data(&self) -> Result<Vec<u8>, GraphicsError> {
        let raw = self.data.clone();
        if self.compression == KittyCompression::Zlib {
            Self::decompress_zlib(&raw, self.decompression_limit())
        } else {
            Ok(raw)
        }
    }

    /// The zlib output bound for this transmission: with the pixel
    /// geometry known (`f=24`/`f=32` carrying `s=` and `v=`), exactly
    /// width × height × bytes-per-pixel; otherwise the global RGBA worst
    /// case. Either way clamped by [`MAX_KITTY_DECOMPRESSED_BYTES`], so a
    /// lying `s=`/`v=` pair cannot raise the ceiling.
    pub(super) fn decompression_limit(&self) -> usize {
        let bytes_per_pixel = match self.format {
            KittyFormat::Rgb => 3,
            KittyFormat::Rgba => 4,
            KittyFormat::Png => return MAX_KITTY_DECOMPRESSED_BYTES,
        };
        match (self.width, self.height) {
            (Some(width), Some(height)) => (width as usize)
                .saturating_mul(height as usize)
                .saturating_mul(bytes_per_pixel)
                .min(MAX_KITTY_DECOMPRESSED_BYTES),
            _ => MAX_KITTY_DECOMPRESSED_BYTES,
        }
    }

    /// Decompress zlib-compressed data, bounding the output at `limit`
    /// while inflating (SEC-116): `take(limit + 1)` stops the decoder
    /// after one byte past the bound, so an over-limit stream is detected
    /// without ever allocating its full size.
    pub(super) fn decompress_zlib(data: &[u8], limit: usize) -> Result<Vec<u8>, GraphicsError> {
        // Empty input is not a valid zlib stream, but this API treats it as
        // empty output; flate2 versions differ here and callers rely on
        // zero-length payloads not being an error.
        if data.is_empty() {
            return Ok(Vec::new());
        }
        let mut decompressed = Vec::new();
        ZlibDecoder::new(data)
            .take(limit as u64 + 1)
            .read_to_end(&mut decompressed)
            .map_err(|e| GraphicsError::KittyError(format!("Zlib decompression failed: {}", e)))?;
        if decompressed.len() > limit {
            return Err(GraphicsError::KittyError(format!(
                "Decompressed size {} exceeds limit {}",
                decompressed.len(),
                limit
            )));
        }
        Ok(decompressed)
    }

    /// Check if data was compressed
    pub fn is_compressed(&self) -> bool {
        self.compression != KittyCompression::None
    }

    /// Build an ImagePlacement from the parsed Kitty parameters
    pub fn build_placement(&self) -> ImagePlacement {
        let mut placement = ImagePlacement::inline();

        if let Some(cols) = self.columns {
            placement.columns = Some(cols);
            placement.requested_width = ImageDimension::cells(cols as f64);
        }

        if let Some(rows) = self.rows {
            placement.rows = Some(rows);
            placement.requested_height = ImageDimension::cells(rows as f64);
        }

        if let Some(z) = self.z_index {
            placement.z_index = z;
        }

        if let Some(x) = self.source_x {
            placement.source_x = x;
        }
        if let Some(y) = self.source_y {
            placement.source_y = y;
        }
        if let Some(width) = self.source_width {
            placement.source_width = width;
        }
        if let Some(height) = self.source_height {
            placement.source_height = height;
        }
        if let Some(x) = self.x_offset {
            placement.x_offset = x;
        }
        if let Some(y) = self.y_offset {
            placement.y_offset = y;
        }

        placement
    }

    /// Build a TerminalGraphic from parsed data
    pub fn build_graphic(
        &self,
        position: (usize, usize),
        store: &mut GraphicsStore,
    ) -> Result<KittyGraphicResult, GraphicsError> {
        match self.action {
            KittyAction::Delete => self.apply_delete_command(position, store),

            KittyAction::Query => {
                // Query doesn't create a graphic
                Ok(KittyGraphicResult::None)
            }

            KittyAction::Put => self.apply_placement(position, store),

            KittyAction::Transmit | KittyAction::TransmitDisplay => {
                self.apply_transmit_command(position, store)
            }

            KittyAction::Frame => self.apply_frame_command(store),

            KittyAction::AnimationControl => self.apply_animation_control(store),

            KittyAction::Compose => Err(GraphicsError::KittyError(
                "Compose (a=c) is not supported".to_string(),
            )),
        }
    }
}
