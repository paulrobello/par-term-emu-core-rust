//! Graphics management
//!
//! Handles graphics storage, retrieval, and position adjustments during scrolling.
//! Supports Sixel, iTerm2, and Kitty graphics protocols via unified GraphicsStore.

use crate::debug;
use crate::graphics::{
    GraphicsStore, ImageDimension, ImageSizeUnit, TerminalGraphic, MAX_IMAGE_DIMENSION,
};
use crate::grid::Grid;
use crate::terminal::Terminal;

pub(super) fn adjust_graphics_for_scroll_up(
    grid: &mut Grid,
    graphics: &mut GraphicsStore,
    n: usize,
    top: usize,
    bottom: usize,
) {
    let pushed = n.min(bottom.saturating_sub(top) + 1);
    adjust_graphics(grid, graphics, n, pushed, top, bottom, false);
}

/// [`adjust_graphics_for_scroll_up`] after `n` single-line scrolls of which
/// `pushed` entered the scrollback, which may exceed the region's height. The
/// images end as if adjusted after each line.
pub(super) fn adjust_graphics_for_scrolled_lines(
    grid: &mut Grid,
    graphics: &mut GraphicsStore,
    n: usize,
    pushed: usize,
    top: usize,
    bottom: usize,
) {
    adjust_graphics(grid, graphics, n, pushed, top, bottom, true);
}

fn adjust_graphics(
    grid: &mut Grid,
    graphics: &mut GraphicsStore,
    n: usize,
    pushed: usize,
    top: usize,
    bottom: usize,
    by_departures: bool,
) {
    // The grid has already scrolled. The store wants the scrollback length
    // from before, counted as if nothing had been evicted: at capacity the
    // scrollback did not grow, and each eviction moved the lines up one.
    let evictions = grid.take_scrollback_evictions();
    let scrollback_len = grid.scrollback_len();
    let old_scrollback_len = (scrollback_len + evictions).saturating_sub(pushed);
    let history = (grid.max_scrollback() > 0).then_some(old_scrollback_len);
    let mut done = 0;
    while done < n {
        // A departing image takes the cut and the place in the history it
        // has at its own line, so a run of lines stops there.
        let next = by_departures
            .then(|| graphics.lines_to_next_departure(top, bottom))
            .flatten();
        let step = next.map_or(n - done, |next| next.min(n - done));
        graphics.scroll_up(step, top, bottom, history.map(|len| len + done));
        done += step;
    }

    // Then every scrollback graphic moves up with its line, and the evicted
    // lines' graphics leave the store.
    if evictions > 0 {
        graphics.rebase_scrollback_after_shrink(evictions);
    }

    // Guard before formatting: this runs on every scrolled line feed, and
    // `debug::log` would otherwise format + lock the logger per scroll.
    if debug::is_enabled(debug::DebugLevel::Debug) {
        debug::log(
            debug::DebugLevel::Debug,
            "GRAPHICS",
            &format!(
                "Adjusted graphics for scroll_up: n={}, top={}, bottom={}, remaining graphics={}, scrollback={}, old_scrollback_len={} (current={})",
                n,
                top,
                bottom,
                graphics.graphics_count(),
                graphics.scrollback_count(),
                old_scrollback_len,
                scrollback_len
            ),
        );
    }
}

/// Adjust graphics positions when scrolling down within a region
///
/// When text scrolls down, graphics should scroll down with it.
///
/// # Arguments
/// * `n` - Number of lines scrolled
/// * `top` - Top of scroll region (0-indexed)
/// * `bottom` - Bottom of scroll region (0-indexed)
pub(super) fn adjust_graphics_for_scroll_down(
    graphics: &mut GraphicsStore,
    n: usize,
    top: usize,
    bottom: usize,
) {
    graphics.adjust_for_scroll_down(n, top, bottom);

    if debug::is_enabled(debug::DebugLevel::Debug) {
        debug::log(
            debug::DebugLevel::Debug,
            "GRAPHICS",
            &format!(
                "Adjusted graphics for scroll_down: n={}, top={}, bottom={}",
                n, top, bottom
            ),
        );
    }
}

impl Terminal {
    /// Get graphics at a specific row
    pub fn graphics_at_row(&self, row: usize) -> Vec<&TerminalGraphic> {
        self.graphics.graphics_store.graphics_at_row(row)
    }

    /// Get all graphics
    pub fn all_graphics(&self) -> &[TerminalGraphic] {
        self.graphics.graphics_store.all_graphics()
    }

    /// Get total graphics count
    pub fn graphics_count(&self) -> usize {
        self.graphics.graphics_store.graphics_count()
    }

    /// Get graphics in scrollback for a range of rows
    pub fn scrollback_graphics(&self, start_row: usize, end_row: usize) -> Vec<&TerminalGraphic> {
        self.graphics
            .graphics_store
            .graphics_in_scrollback(start_row, end_row)
    }

    /// Get all scrollback graphics
    pub fn all_scrollback_graphics(&self) -> &[TerminalGraphic] {
        self.graphics.graphics_store.all_scrollback_graphics()
    }

    /// Get scrollback graphics count
    pub fn scrollback_graphics_count(&self) -> usize {
        self.graphics.graphics_store.scrollback_count()
    }

    /// Clear all graphics
    pub fn clear_graphics(&mut self) {
        self.graphics.graphics_store.clear();
    }

    /// The buffer a placement made now belongs to: the alternate screen's
    /// while it is shown, the primary's otherwise. Stamped onto every
    /// placement when it enters the store, so an xterm-style resize moves
    /// it with its own buffer's reflow.
    pub(crate) fn placement_buffer(&self) -> crate::graphics::PlacementBuffer {
        if self.alt_screen_active {
            crate::graphics::PlacementBuffer::Alternate
        } else {
            crate::graphics::PlacementBuffer::Primary
        }
    }

    /// Move the cursor `line_feeds` lines down from an image just placed, and
    /// to the line start. Every protocol advances through the ordinary
    /// newline path, so the image scrolls with its line and the scroll region
    /// and scrollback rules of text apply.
    pub(crate) fn advance_past_image(&mut self, line_feeds: usize) {
        let mut left = line_feeds.min(crate::graphics::MAX_PLACEMENT_LINE_FEEDS);
        while left > 0 {
            // A feed from the bottom margin that moves whole rows: the rest
            // do the same, so they scroll together and the images, whose
            // cost grows with their number, move once.
            let (top, bottom) = (
                self.margins.scroll_region_top,
                self.margins.scroll_region_bottom,
            );
            let scrolls = self.cursor.row == bottom
                && !self.margins.excludes_col(self.cursor.col)
                && self
                    .margins
                    .partial_columns(self.active_grid().cols())
                    .is_none();
            self.write_char('\n');
            left -= 1;
            if scrolls && left > 0 {
                super::damage::row_operation_ctx(self)
                    .scroll
                    .feed_lines_tracked(left, top, bottom);
                break;
            }
        }
        self.write_char('\r');
    }

    /// The screen row of a placement after the cursor moved past it.
    pub(crate) fn placement_row(&self, id: u64) -> usize {
        self.graphics
            .graphics_store
            .placement_by_id(id)
            .map_or(0, |g| g.position.1)
    }

    /// Blank the alternate screen: its text and its images.
    pub(crate) fn clear_alternate_screen(&mut self) {
        self.alt_grid.clear();
        self.graphics
            .graphics_store
            .clear_buffer(crate::graphics::PlacementBuffer::Alternate);
    }

    /// Stamp a placement's owning buffer from the screen state and add it
    /// to the store. Every protocol path goes through this, so ownership
    /// can never be left at its default.
    pub(crate) fn add_placement(&mut self, mut graphic: TerminalGraphic) {
        graphic.placement.buffer = self.placement_buffer();
        let id = graphic.id;
        self.graphics.graphics_store.add_graphic(graphic);
        self.graphics.graphics_store.settle_children_of(id);
    }

    /// Get immutable access to graphics store
    pub fn graphics_store(&self) -> &crate::graphics::GraphicsStore {
        &self.graphics.graphics_store
    }

    /// Export all graphics state as JSON
    pub fn export_json_graphics(&self) -> String {
        self.graphics
            .graphics_store
            .export_json()
            .unwrap_or_default()
    }

    /// Import graphics state from JSON
    pub fn import_json_graphics(&mut self, json: &str) -> Result<usize, String> {
        self.graphics
            .graphics_store
            .import_json(json)
            .map_err(|e| e.to_string())
    }

    /// Get mutable access to graphics store
    pub fn graphics_store_mut(&mut self) -> &mut crate::graphics::GraphicsStore {
        &mut self.graphics.graphics_store
    }

    /// Handle iTerm2 inline image (OSC 1337)
    ///
    /// Supports:
    /// - Single-sequence: `File=name=<b64>;size=<bytes>;inline=1:<base64 data>`
    /// - Multi-part: `MultipartFile=...` followed by `FilePart=<chunk>` sequences
    ///   and `FileEnd`
    /// - File downloads (inline=0 or absent): tracked via FileTransferManager
    pub(crate) fn handle_iterm_image(&mut self, data: &str) {
        // Handle MultipartFile (start of chunked transfer)
        if let Some(params) = data.strip_prefix("MultipartFile=") {
            self.handle_multipart_file_start(params);
            return;
        }

        // Handle FilePart (chunk of data in multipart transfer)
        if let Some(chunk) = data.strip_prefix("FilePart=") {
            self.handle_file_part(chunk);
            return;
        }

        // FileEnd closes the open transfer. A sized one finishes as it reaches
        // its size, so one still open here fell short of it.
        if data == "FileEnd" {
            let short = self
                .graphics
                .iterm_multipart_buffer
                .as_ref()
                .and_then(|state| {
                    let declared = state.total_size?;
                    (state.accumulated_size < declared)
                        .then_some((state.accumulated_size, declared))
                });
            match short {
                Some((received, declared)) => self.fail_multipart_transfer(format!(
                    "FileEnd after {received} of the declared {declared} bytes"
                )),
                None => self.finalize_multipart_transfer(),
            }
            return;
        }

        // Handle single-sequence File= transfer
        self.handle_single_file_transfer(data);
    }

    /// Report an inline image dropped by the OSC length limit. `params` hold
    /// the sequence's head; what the limit cut off is gone.
    pub(crate) fn report_oversize_iterm_image(&mut self, params: &[&[u8]]) {
        let [b"1337", head, ..] = params else {
            return;
        };
        let Some(key) = ["File", "MultipartFile", "FilePart"]
            .into_iter()
            .find(|key| {
                head.strip_prefix(key.as_bytes())
                    .is_some_and(|rest| rest.starts_with(b"="))
            })
        else {
            return;
        };
        // Every command named above is blocked, so is the report of it.
        if self.security_state.disable_insecure_sequences {
            return;
        }

        let reason = format!(
            "{key}= dropped: the sequence is over the {}-byte OSC length limit",
            self.security_state.max_osc_data_length
        );
        self.events
            .push(crate::terminal::TerminalEvent::InlineImageDropped {
                reason: reason.clone(),
            });

        // A lost part ends its transfer, as its other failures do.
        if key == "FilePart" {
            let download = self
                .graphics
                .iterm_multipart_buffer
                .as_ref()
                .and_then(|state| state.transfer_id);
            if let Some(id) = download {
                let _ = self
                    .graphics
                    .file_transfer_manager
                    .fail_transfer(id, reason.clone());
                self.events
                    .push(crate::terminal::TerminalEvent::FileTransferFailed { id, reason });
            }
            self.clear_multipart_buffer();
        }
    }

    /// End the open multipart transfer as failed: a download as
    /// `FileTransferFailed`, an inline image as `InlineImageDropped`.
    pub(super) fn fail_multipart_transfer(&mut self, reason: String) {
        let Some(state) = self.graphics.iterm_multipart_buffer.as_ref() else {
            return;
        };
        let event = match state.transfer_id {
            Some(id) => {
                let _ = self
                    .graphics
                    .file_transfer_manager
                    .fail_transfer(id, reason.clone());
                crate::terminal::TerminalEvent::FileTransferFailed { id, reason }
            }
            None => crate::terminal::TerminalEvent::InlineImageDropped { reason },
        };
        self.events.push(event);
        self.clear_multipart_buffer();
    }

    /// Release a multipart buffer's aggregate-budget reservation and clear
    /// it (ENH-062). File-transfer multipart buffers reserve nothing here —
    /// their payload bytes are accounted by `FileTransferManager` — so only
    /// inline buffers' `accumulated_size` is released.
    fn clear_multipart_buffer(&mut self) {
        if let Some(state) = self.graphics.iterm_multipart_buffer.take() {
            if !state.is_file_transfer && state.accumulated_size > 0 {
                self.output_budget.budget.release(
                    crate::graphics::budget::BudgetStore::Multipart,
                    state.accumulated_size,
                );
            }
        }
    }

    /// Decode a base64-encoded filename from iTerm2 `name=` parameter
    fn decode_iterm_filename(params: &std::collections::HashMap<String, String>) -> String {
        params
            .get("name")
            .and_then(|encoded| {
                base64::Engine::decode(&crate::graphics::IMAGE_BASE64, encoded.as_bytes()).ok()
            })
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .unwrap_or_default()
    }

    fn report_graphics_disabled(&mut self) {
        self.events
            .push(crate::terminal::TerminalEvent::InlineImageDropped {
                reason: "inline graphics are disabled".to_string(),
            });
    }

    /// Handle MultipartFile command (start of chunked transfer)
    fn handle_multipart_file_start(&mut self, params_str: &str) {
        use std::collections::HashMap;

        // Parse parameters: inline=1;size=280459;name=...
        let mut params = HashMap::new();
        for part in params_str.split(';') {
            if let Some((key, value)) = part.split_once('=') {
                params.insert(key.to_string(), value.to_string());
            }
        }

        let is_inline = params.get("inline").map(|v| v == "1").unwrap_or(false);
        let total_size = params.get("size").and_then(|s| s.parse::<usize>().ok());

        if is_inline {
            if !self.security_state.graphics_enabled {
                // Its parts must not reach a download that was open.
                self.fail_multipart_transfer("superseded by MultipartFile restart".to_string());
                self.report_graphics_disabled();
                return;
            }
            // Inline image path: check graphics limits
            if let Some(size) = total_size {
                let limits = self.graphics.graphics_store.limits();
                if size > limits.max_total_memory {
                    crate::debug_log!(
                        "ITERM",
                        "MultipartFile rejected: size {} exceeds graphics limit {}",
                        size,
                        limits.max_total_memory
                    );
                    self.events
                        .push(crate::terminal::TerminalEvent::InlineImageDropped {
                            reason: format!(
                                "MultipartFile rejected: size {} exceeds graphics limit {}",
                                size, limits.max_total_memory
                            ),
                        });
                    self.output_budget.report_exceeded(
                        &mut self.events,
                        crate::graphics::budget::BudgetStore::Multipart,
                        size,
                    );
                    return;
                }
            }

            // Initialize multipart state for inline image. An inline restart
            // supersedes any in-flight buffer; release its aggregate
            // reservation first (ENH-062).
            self.clear_multipart_buffer();
            self.graphics.iterm_multipart_buffer = Some(crate::terminal::ITermMultipartState {
                params,
                chunks: Vec::new(),
                total_size,
                accumulated_size: 0,
                is_file_transfer: false,
                transfer_id: None,
            });
        } else {
            // File transfer path: check file transfer size limits
            if let Some(size) = total_size {
                let max_size = self.graphics.file_transfer_manager.max_transfer_size();
                if size > max_size {
                    crate::debug_log!(
                        "ITERM",
                        "MultipartFile file transfer rejected: size {} exceeds limit {}",
                        size,
                        max_size
                    );
                    self.events
                        .push(crate::terminal::TerminalEvent::InlineImageDropped {
                            reason: format!(
                                "MultipartFile file transfer rejected: size {} exceeds limit {}",
                                size, max_size
                            ),
                        });
                    self.output_budget.report_exceeded(
                        &mut self.events,
                        crate::graphics::budget::BudgetStore::FileTransfer,
                        size,
                    );
                    return;
                }
            }

            // Decode filename from base64 name= param
            let filename = Self::decode_iterm_filename(&params);

            // A restart supersedes any in-progress multipart transfer: the
            // buffer below is replaced, so the old manager entry becomes
            // unreachable (FilePart appends only to the current buffer) —
            // fail it here so it lands in the bounded completed ring.
            if let Some(old) = self.graphics.iterm_multipart_buffer.take() {
                if old.is_file_transfer {
                    if let Some(old_id) = old.transfer_id {
                        let _ = self.graphics.file_transfer_manager.fail_transfer(
                            old_id,
                            "superseded by MultipartFile restart".to_string(),
                        );
                    }
                } else {
                    // The superseded inline buffer's aggregate reservation
                    // releases with it (ENH-062).
                    self.output_budget.budget.release(
                        crate::graphics::budget::BudgetStore::Multipart,
                        old.accumulated_size,
                    );
                }
            }

            // Start a download in the file transfer manager
            let transfer_id = self.graphics.file_transfer_manager.start_download(
                filename.clone(),
                total_size,
                params.clone(),
            );

            // Emit FileTransferStarted event
            self.events
                .push(crate::terminal::TerminalEvent::FileTransferStarted {
                    id: transfer_id,
                    direction: crate::terminal::TransferDirection::Download,
                    filename: if filename.is_empty() {
                        None
                    } else {
                        Some(filename)
                    },
                    total_bytes: total_size,
                });

            // Initialize multipart state for file transfer
            self.graphics.iterm_multipart_buffer = Some(crate::terminal::ITermMultipartState {
                params,
                chunks: Vec::new(),
                total_size,
                accumulated_size: 0,
                is_file_transfer: true,
                transfer_id: Some(transfer_id),
            });
        }
    }

    /// Handle FilePart command (chunk of data in multipart transfer)
    fn handle_file_part(&mut self, base64_chunk: &str) {
        // Check if we have an active multipart transfer
        let state = match self.graphics.iterm_multipart_buffer.as_mut() {
            Some(s) => s,
            // The parts of an inline image already reported as dropped.
            None if !self.security_state.graphics_enabled => return,
            None => {
                debug::log(
                    debug::DebugLevel::Debug,
                    "ITERM",
                    "FilePart received without MultipartFile",
                );
                self.events
                    .push(crate::terminal::TerminalEvent::InlineImageDropped {
                        reason: "FilePart received without MultipartFile".to_string(),
                    });
                return;
            }
        };

        // Decode the chunk
        let decoded =
            match base64::Engine::decode(&crate::graphics::IMAGE_BASE64, base64_chunk.as_bytes()) {
                Ok(d) => d,
                Err(e) => {
                    crate::debug_log!("ITERM", "FilePart base64 decode failed: {}", e);
                    // If this is a file transfer, emit failure event
                    if state.is_file_transfer {
                        if let Some(transfer_id) = state.transfer_id {
                            let _ = self
                                .graphics
                                .file_transfer_manager
                                .fail_transfer(transfer_id, format!("base64 decode error: {}", e));
                            self.events
                                .push(crate::terminal::TerminalEvent::FileTransferFailed {
                                    id: transfer_id,
                                    reason: format!("base64 decode error: {}", e),
                                });
                        }
                    } else {
                        self.events
                            .push(crate::terminal::TerminalEvent::InlineImageDropped {
                                reason: format!("FilePart base64 decode failed: {}", e),
                            });
                    }
                    self.clear_multipart_buffer();
                    return;
                }
            };
        let decoded_size = decoded.len();

        // Aggregate gate (ENH-062): refuse chunks that would push the
        // shared untrusted-output budget past its total, whichever path
        // the multipart transfer takes.
        if !self.output_budget.budget.admits(decoded_size) {
            if state.is_file_transfer {
                if let Some(transfer_id) = state.transfer_id {
                    let _ = self.graphics.file_transfer_manager.fail_transfer(
                        transfer_id,
                        "aggregate output memory budget exceeded".to_string(),
                    );
                    self.events
                        .push(crate::terminal::TerminalEvent::FileTransferFailed {
                            id: transfer_id,
                            reason: "aggregate output memory budget exceeded".to_string(),
                        });
                }
                self.output_budget.report_exceeded(
                    &mut self.events,
                    crate::graphics::budget::BudgetStore::FileTransfer,
                    decoded_size,
                );
            } else {
                self.events
                    .push(crate::terminal::TerminalEvent::InlineImageDropped {
                        reason: "aggregate output memory budget exceeded".to_string(),
                    });
                self.output_budget.report_exceeded(
                    &mut self.events,
                    crate::graphics::budget::BudgetStore::Multipart,
                    decoded_size,
                );
            }
            self.clear_multipart_buffer();
            return;
        }

        if state.is_file_transfer {
            // File transfer path: append decoded data to transfer manager
            if let Some(transfer_id) = state.transfer_id {
                if let Err(e) = self
                    .graphics
                    .file_transfer_manager
                    .append_data(transfer_id, &decoded)
                {
                    crate::debug_log!("ITERM", "File transfer append failed: {}", e);
                    self.events
                        .push(crate::terminal::TerminalEvent::FileTransferFailed {
                            id: transfer_id,
                            reason: e,
                        });
                    self.clear_multipart_buffer();
                    return;
                }

                // Emit progress event
                let new_accumulated = state.accumulated_size + decoded_size;
                self.events
                    .push(crate::terminal::TerminalEvent::FileTransferProgress {
                        id: transfer_id,
                        bytes_transferred: new_accumulated,
                        total_bytes: state.total_size,
                    });
            }
        }

        // Check if adding this chunk would exceed size limit (inline images only)
        let new_accumulated = state.accumulated_size + decoded_size;
        if !state.is_file_transfer {
            // An unsized transfer is bounded by what the store could hold.
            let expected_size = state
                .total_size
                .unwrap_or_else(|| self.graphics.graphics_store.limits().max_total_memory);
            if new_accumulated > expected_size {
                crate::debug_log!(
                    "ITERM",
                    "FilePart rejected: accumulated {} + chunk {} > expected {}",
                    state.accumulated_size,
                    decoded_size,
                    expected_size
                );
                self.events
                    .push(crate::terminal::TerminalEvent::InlineImageDropped {
                        reason: format!(
                            "FilePart rejected: accumulated {} + chunk {} > expected {}",
                            state.accumulated_size, decoded_size, expected_size
                        ),
                    });
                self.clear_multipart_buffer();
                return;
            }
        }

        // For inline images: accumulate base64 chunks
        if !state.is_file_transfer {
            state.chunks.push(base64_chunk.to_string());
            // Inline multipart bytes reserve against the aggregate budget
            // (ENH-062); the admission check above guarantees this fits.
            self.output_budget.budget.try_reserve(
                crate::graphics::budget::BudgetStore::Multipart,
                decoded_size,
            );
        }
        state.accumulated_size = new_accumulated;

        // Without size= only FileEnd completes the transfer.
        if state
            .total_size
            .is_some_and(|expected| state.accumulated_size >= expected)
        {
            self.finalize_multipart_transfer();
        }
    }

    /// Finalize multipart transfer and process the complete data
    fn finalize_multipart_transfer(&mut self) {
        // Take the buffer state
        let state = match self.graphics.iterm_multipart_buffer.take() {
            Some(s) => s,
            None => return,
        };
        // The inline buffer's aggregate reservation releases as it finalizes
        // (ENH-062); file-transfer bytes stay accounted by the manager.
        if !state.is_file_transfer && state.accumulated_size > 0 {
            self.output_budget.budget.release(
                crate::graphics::budget::BudgetStore::Multipart,
                state.accumulated_size,
            );
        }

        if state.is_file_transfer {
            // File transfer path: complete the transfer
            if let Some(transfer_id) = state.transfer_id {
                // Get the filename and size before completing
                let filename = Self::decode_iterm_filename(&state.params);
                let size = self
                    .graphics
                    .file_transfer_manager
                    .get_transfer(transfer_id)
                    .map(|t| t.data.len())
                    .unwrap_or(0);

                match self
                    .graphics
                    .file_transfer_manager
                    .complete_transfer(transfer_id)
                {
                    Ok(()) => {
                        self.events
                            .push(crate::terminal::TerminalEvent::FileTransferCompleted {
                                id: transfer_id,
                                filename: if filename.is_empty() {
                                    None
                                } else {
                                    Some(filename)
                                },
                                size,
                            });
                    }
                    Err(e) => {
                        crate::debug_log!("ITERM", "File transfer complete failed: {}", e);
                        self.events
                            .push(crate::terminal::TerminalEvent::FileTransferFailed {
                                id: transfer_id,
                                reason: e,
                            });
                    }
                }
            }
        } else {
            // Inline image path: join chunks and delegate to handle_single_file_transfer
            let complete_data = state.chunks.join("");

            // Reconstruct File= format string with params
            let mut params_parts = Vec::new();
            for (key, value) in &state.params {
                params_parts.push(format!("{}={}", key, value));
            }
            let params_str = params_parts.join(";");
            let file_data = format!("File={}:{}", params_str, complete_data);

            // Process as single-file transfer (inline image)
            self.handle_single_file_transfer(&file_data);
        }
    }

    /// Turn an image's `width=` and `height=` into the cells it covers. With
    /// one of them the other follows the aspect ratio (`cell_span`); with both
    /// the image is fitted inside the box unless `preserveAspectRatio=0`.
    fn apply_requested_size(&self, graphic: &mut TerminalGraphic) {
        let (cell_w, cell_h) = self.graphics.cell_dimensions;
        let (cell_w, cell_h) = (f64::from(cell_w.max(1)), f64::from(cell_h.max(1)));
        let (grid_cols, grid_rows) = self.size();
        // `None` is "auto", which a value that is not above zero also means.
        let pixels = |requested: ImageDimension, cell: f64, grid: usize| {
            let pixels = match requested.unit {
                ImageSizeUnit::Auto => return None,
                ImageSizeUnit::Cells => requested.value * cell,
                ImageSizeUnit::Pixels => requested.value,
                ImageSizeUnit::Percent => requested.value / 100.0 * grid as f64 * cell,
            };
            (pixels > 0.0).then(|| pixels.min(MAX_IMAGE_DIMENSION as f64 * cell))
        };
        let width = pixels(graphic.placement.requested_width, cell_w, grid_cols);
        let height = pixels(graphic.placement.requested_height, cell_h, grid_rows);
        let cells = |pixels: f64, cell: f64| ((pixels / cell).ceil() as u32).max(1);

        let mut columns = width.map(|w| cells(w, cell_w));
        let mut rows = height.map(|h| cells(h, cell_h));
        if let (Some(w), Some(h)) = (width, height) {
            if graphic.placement.preserve_aspect_ratio {
                let (src_w, src_h) = (graphic.width.max(1) as f64, graphic.height.max(1) as f64);
                let scale = (w / src_w).min(h / src_h);
                // The box bounds the fit: rounding error must not add a cell.
                columns = columns.map(|c| c.min(cells(src_w * scale, cell_w)));
                rows = rows.map(|r| r.min(cells(src_h * scale, cell_h)));
            }
        }
        graphic.placement.columns = columns;
        graphic.placement.rows = rows;
    }

    /// Handle single-sequence File= transfer
    ///
    /// Routes to either inline image display (inline=1) or file download
    /// tracking (inline=0 or absent) based on the parsed parameters.
    fn handle_single_file_transfer(&mut self, data: &str) {
        use crate::graphics::iterm::ITermParser;

        // Split into params and image data at the colon
        let (params_str, image_data) = match data.split_once(':') {
            Some((p, d)) => (p, d),
            None => {
                debug::log(
                    debug::DebugLevel::Debug,
                    "ITERM",
                    "No colon separator in File= format",
                );
                self.events
                    .push(crate::terminal::TerminalEvent::InlineImageDropped {
                        reason: "File= missing ':' separator between parameters and payload"
                            .to_string(),
                    });
                return;
            }
        };

        // Must start with "File="
        if !params_str.starts_with("File=") {
            crate::debug_log!("ITERM", "Unsupported OSC 1337 command: {}", params_str);
            self.events
                .push(crate::terminal::TerminalEvent::InlineImageDropped {
                    reason: format!(
                        "unsupported OSC 1337 command (expected File=): {}",
                        params_str
                    ),
                });
            return;
        }

        let params_str = &params_str[5..]; // Remove "File=" prefix

        let mut parser = ITermParser::new();

        // Parse parameters
        if let Err(e) = parser.parse_params(params_str) {
            crate::debug_log!("ITERM", "Failed to parse iTerm params: {}", e);
            return;
        }

        if parser.is_inline() && !self.security_state.graphics_enabled {
            self.report_graphics_disabled();
        } else if parser.is_inline() {
            // ===== Inline image path (UNCHANGED from original) =====
            // Set the base64 image data
            parser.set_data(image_data.as_bytes());

            // Get cursor position for graphic placement
            let position = (self.cursor.col, self.cursor.row);

            // Decode and create graphic
            match parser.decode_image_charged(position, Some(&self.output_budget.budget)) {
                Ok(mut graphic) => {
                    // Set cell dimensions
                    let (cell_w, cell_h) = self.graphics.cell_dimensions;
                    graphic.set_cell_dimensions(cell_w, cell_h);
                    self.apply_requested_size(&mut graphic);

                    // The cursor goes to the line below the image.
                    let graphic_height_in_rows = graphic.cell_span(cell_w, cell_h).1;
                    let id = graphic.id;
                    let (width, height) = (graphic.width, graphic.height);

                    // Add to graphics store (limit enforced internally)
                    self.add_placement(graphic);
                    self.advance_past_image(graphic_height_in_rows);

                    // Announce placement like the Sixel path (dcs) does so
                    // graphics subscribers hear iTerm2 images too.
                    self.events
                        .push(crate::terminal::TerminalEvent::GraphicsAdded {
                            image_id: id,
                            row: self.placement_row(id),
                        });

                    crate::debug_log!(
                        "ITERM",
                        "Added iTerm image at ({}, {}), size {}x{}, cursor moved to ({}, {})",
                        position.0,
                        position.1,
                        width,
                        height,
                        self.cursor.col,
                        self.cursor.row
                    );
                }
                Err(e) => {
                    let mut reason = format!("File= image decode failed: {}", e);
                    if image_data.contains(':') {
                        reason.push_str(
                            " (payload contains ':' — arguments must be ';' separated; iTerm2 ends the params section at the first ':')",
                        );
                    }
                    debug::log(debug::DebugLevel::Debug, "ITERM", &reason);
                    self.events
                        .push(crate::terminal::TerminalEvent::InlineImageDropped { reason });
                    if let crate::graphics::GraphicsError::ImageTooLarge(pixels, _) = e {
                        self.output_budget.report_exceeded(
                            &mut self.events,
                            crate::graphics::budget::BudgetStore::Graphics,
                            pixels.saturating_mul(4),
                        );
                    }
                }
            }
        } else {
            // ===== File download path =====
            // Decode the base64 data
            let decoded = match base64::Engine::decode(
                &crate::graphics::IMAGE_BASE64,
                image_data.as_bytes(),
            ) {
                Ok(d) => d,
                Err(e) => {
                    let mut reason = format!("File= payload base64 decode failed: {}", e);
                    if image_data.contains(':') {
                        reason.push_str(
                            " (payload contains ':' — arguments must be ';' separated; iTerm2 ends the params section at the first ':')",
                        );
                    }
                    debug::log(debug::DebugLevel::Debug, "ITERM", &reason);
                    self.events
                        .push(crate::terminal::TerminalEvent::InlineImageDropped { reason });
                    return;
                }
            };

            let filename = Self::decode_iterm_filename(parser.params());
            let total_bytes = Some(decoded.len());

            // Start, append data, and complete in one go
            let transfer_id = self.graphics.file_transfer_manager.start_download(
                filename.clone(),
                total_bytes,
                parser.params().clone(),
            );

            // Emit started event
            self.events
                .push(crate::terminal::TerminalEvent::FileTransferStarted {
                    id: transfer_id,
                    direction: crate::terminal::TransferDirection::Download,
                    filename: if filename.is_empty() {
                        None
                    } else {
                        Some(filename.clone())
                    },
                    total_bytes,
                });

            // Append the full data
            if let Err(e) = self
                .graphics
                .file_transfer_manager
                .append_data(transfer_id, &decoded)
            {
                debug::log(
                    debug::DebugLevel::Debug,
                    "ITERM",
                    &format!("File transfer append failed: {}", e),
                );
                self.events
                    .push(crate::terminal::TerminalEvent::FileTransferFailed {
                        id: transfer_id,
                        reason: e,
                    });
                return;
            }

            // Complete the transfer
            let size = decoded.len();
            match self
                .graphics
                .file_transfer_manager
                .complete_transfer(transfer_id)
            {
                Ok(()) => {
                    self.events
                        .push(crate::terminal::TerminalEvent::FileTransferCompleted {
                            id: transfer_id,
                            filename: if filename.is_empty() {
                                None
                            } else {
                                Some(filename)
                            },
                            size,
                        });
                }
                Err(e) => {
                    self.events
                        .push(crate::terminal::TerminalEvent::FileTransferFailed {
                            id: transfer_id,
                            reason: e,
                        });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graphics::{next_graphic_id, GraphicProtocol, TerminalGraphic};
    use crate::terminal::TerminalEvent;

    fn create_test_terminal() -> Terminal {
        Terminal::new(80, 24)
    }

    fn create_test_graphic(col: usize, row: usize, width: usize, height: usize) -> TerminalGraphic {
        TerminalGraphic::new(
            next_graphic_id(),
            GraphicProtocol::Sixel,
            (col, row),
            width,
            height,
            vec![], // Empty pixels for tests
        )
    }

    #[test]
    fn test_graphics_at_row_empty() {
        let term = create_test_terminal();
        let graphics = term.graphics_at_row(0);
        assert_eq!(graphics.len(), 0);
    }

    #[test]
    fn test_graphics_at_row_single_graphic() {
        let mut term = create_test_terminal();
        // Graphic at row 5 with height 4 pixels (occupies 2 terminal rows: 5 and 6)
        let graphic = create_test_graphic(0, 5, 10, 4);
        term.graphics.graphics_store.add_graphic(graphic);

        let graphics_row_5 = term.graphics_at_row(5);
        assert_eq!(graphics_row_5.len(), 1);

        let graphics_row_6 = term.graphics_at_row(6);
        assert_eq!(graphics_row_6.len(), 1);

        let graphics_row_7 = term.graphics_at_row(7);
        assert_eq!(graphics_row_7.len(), 0);
    }

    #[test]
    fn test_graphics_at_row_multiple_graphics() {
        let mut term = create_test_terminal();
        // Graphic 1: row 5, height 4 pixels (rows 5-6)
        term.graphics
            .graphics_store
            .add_graphic(create_test_graphic(0, 5, 10, 4));
        // Graphic 2: row 10, height 6 pixels (rows 10-12)
        term.graphics
            .graphics_store
            .add_graphic(create_test_graphic(0, 10, 10, 6));
        // Graphic 3: row 5, height 2 pixels (rows 5-5)
        term.graphics
            .graphics_store
            .add_graphic(create_test_graphic(20, 5, 10, 2));

        let graphics_row_5 = term.graphics_at_row(5);
        assert_eq!(graphics_row_5.len(), 2); // Graphics 1 and 3

        let graphics_row_10 = term.graphics_at_row(10);
        assert_eq!(graphics_row_10.len(), 1); // Only graphic 2

        let graphics_row_8 = term.graphics_at_row(8);
        assert_eq!(graphics_row_8.len(), 0); // No graphics
    }

    #[test]
    fn test_graphics_at_row_odd_height() {
        let mut term = create_test_terminal();
        // Graphic with height 5 pixels (occupies 3 terminal rows due to div_ceil)
        term.graphics
            .graphics_store
            .add_graphic(create_test_graphic(0, 10, 10, 5));

        assert_eq!(term.graphics_at_row(10).len(), 1);
        assert_eq!(term.graphics_at_row(11).len(), 1);
        assert_eq!(term.graphics_at_row(12).len(), 1);
        assert_eq!(term.graphics_at_row(13).len(), 0);
    }

    #[test]
    fn test_graphics_count() {
        let mut term = create_test_terminal();
        assert_eq!(term.graphics_count(), 0);

        term.graphics
            .graphics_store
            .add_graphic(create_test_graphic(0, 0, 10, 10));
        assert_eq!(term.graphics_count(), 1);

        term.graphics
            .graphics_store
            .add_graphic(create_test_graphic(0, 5, 10, 10));
        assert_eq!(term.graphics_count(), 2);
    }

    #[test]
    fn test_clear_graphics() {
        let mut term = create_test_terminal();
        term.graphics
            .graphics_store
            .add_graphic(create_test_graphic(0, 0, 10, 10));
        term.graphics
            .graphics_store
            .add_graphic(create_test_graphic(0, 5, 10, 10));
        assert_eq!(term.graphics_count(), 2);

        term.clear_graphics();
        assert_eq!(term.graphics_count(), 0);
        assert_eq!(term.all_graphics().len(), 0);
    }

    #[test]
    fn test_adjust_graphics_for_scroll_up_basic() {
        let mut term = create_test_terminal();
        // Graphic at row 10
        term.graphics
            .graphics_store
            .add_graphic(create_test_graphic(0, 10, 10, 4));

        // Scroll up 3 lines in region 0-23
        adjust_graphics_for_scroll_up(&mut term.grid, &mut term.graphics.graphics_store, 3, 0, 23);

        assert_eq!(term.graphics.graphics_store.graphics_count(), 1);
        assert_eq!(term.graphics.graphics_store.all_graphics()[0].position.1, 7);
        // Moved from 10 to 7
    }

    #[test]
    fn test_adjust_graphics_for_scroll_up_remove() {
        let mut term = create_test_terminal();
        // Graphic at row 2 will scroll off when scrolling up 5 lines
        term.graphics
            .graphics_store
            .add_graphic(create_test_graphic(0, 2, 10, 4));

        adjust_graphics_for_scroll_up(&mut term.grid, &mut term.graphics.graphics_store, 5, 0, 23);

        assert_eq!(term.graphics.graphics_store.graphics_count(), 0); // Graphic removed
    }

    #[test]
    fn test_adjust_graphics_for_scroll_up_partial_region() {
        let mut term = create_test_terminal();
        // Graphic at row 5 (inside scroll region 3-15)
        term.graphics
            .graphics_store
            .add_graphic(create_test_graphic(0, 5, 10, 4));
        // Graphic at row 20 (outside scroll region)
        term.graphics
            .graphics_store
            .add_graphic(create_test_graphic(0, 20, 10, 4));

        adjust_graphics_for_scroll_up(&mut term.grid, &mut term.graphics.graphics_store, 2, 3, 15);

        assert_eq!(term.graphics.graphics_store.graphics_count(), 2);
        assert_eq!(term.graphics.graphics_store.all_graphics()[0].position.1, 3); // Moved from 5 to 3
        assert_eq!(
            term.graphics.graphics_store.all_graphics()[1].position.1,
            20
        ); // Unchanged
    }

    #[test]
    fn test_adjust_graphics_for_scroll_up_overlapping() {
        let mut term = create_test_terminal();
        // Graphic starts above scroll region but extends into it
        // Row 2, height 6 pixels (3 terminal rows: 2, 3, 4)
        // Scroll region is 3-15
        term.graphics
            .graphics_store
            .add_graphic(create_test_graphic(0, 2, 10, 6));

        adjust_graphics_for_scroll_up(&mut term.grid, &mut term.graphics.graphics_store, 2, 3, 15);

        // Graphic starts above region, so it stays at same position
        assert_eq!(term.graphics.graphics_store.graphics_count(), 1);
        assert_eq!(term.graphics.graphics_store.all_graphics()[0].position.1, 2);
    }

    #[test]
    fn test_adjust_graphics_for_scroll_down_basic() {
        let mut term = create_test_terminal();
        // Graphic at row 10
        term.graphics
            .graphics_store
            .add_graphic(create_test_graphic(0, 10, 10, 4));

        // Scroll down 3 lines in region 0-23
        adjust_graphics_for_scroll_down(&mut term.graphics.graphics_store, 3, 0, 23);

        assert_eq!(term.graphics.graphics_store.graphics_count(), 1);
        assert_eq!(
            term.graphics.graphics_store.all_graphics()[0].position.1,
            13
        ); // Moved from 10 to 13
    }

    #[test]
    fn test_adjust_graphics_for_scroll_down_at_bottom() {
        let mut term = create_test_terminal();
        // Graphic at row 22 in region 0-23
        term.graphics
            .graphics_store
            .add_graphic(create_test_graphic(0, 22, 10, 4));

        // Scroll down 5 lines: the graphic's line leaves at the bottom
        adjust_graphics_for_scroll_down(&mut term.graphics.graphics_store, 5, 0, 23);

        assert_eq!(term.graphics.graphics_store.graphics_count(), 0);
    }

    #[test]
    fn test_adjust_graphics_for_scroll_down_partial_region() {
        let mut term = create_test_terminal();
        // Graphic at row 5 (inside scroll region 3-15)
        term.graphics
            .graphics_store
            .add_graphic(create_test_graphic(0, 5, 10, 4));
        // Graphic at row 20 (outside scroll region)
        term.graphics
            .graphics_store
            .add_graphic(create_test_graphic(0, 20, 10, 4));

        adjust_graphics_for_scroll_down(&mut term.graphics.graphics_store, 2, 3, 15);

        assert_eq!(term.graphics.graphics_store.graphics_count(), 2);
        assert_eq!(term.graphics.graphics_store.all_graphics()[0].position.1, 7); // Moved from 5 to 7
        assert_eq!(
            term.graphics.graphics_store.all_graphics()[1].position.1,
            20
        ); // Unchanged
    }

    #[test]
    fn test_adjust_graphics_for_scroll_down_beyond_bottom() {
        let mut term = create_test_terminal();
        // Graphic at row 14 in scroll region 0-15
        term.graphics
            .graphics_store
            .add_graphic(create_test_graphic(0, 14, 10, 4));

        // Scroll down 3 lines - would go to row 17 which is beyond bottom (15)
        adjust_graphics_for_scroll_down(&mut term.graphics.graphics_store, 3, 0, 15);

        assert_eq!(term.graphics.graphics_store.graphics_count(), 0);
    }

    #[test]
    fn test_graphics_height_calculation() {
        let mut term = create_test_terminal();
        // Height 1 pixel = 1 terminal row
        term.graphics
            .graphics_store
            .add_graphic(create_test_graphic(0, 5, 10, 1));
        assert_eq!(term.graphics_at_row(5).len(), 1);
        assert_eq!(term.graphics_at_row(6).len(), 0);

        term.clear_graphics();

        // Height 2 pixels = 1 terminal row
        term.graphics
            .graphics_store
            .add_graphic(create_test_graphic(0, 5, 10, 2));
        assert_eq!(term.graphics_at_row(5).len(), 1);
        assert_eq!(term.graphics_at_row(6).len(), 0);

        term.clear_graphics();

        // Height 3 pixels = 2 terminal rows (div_ceil)
        term.graphics
            .graphics_store
            .add_graphic(create_test_graphic(0, 5, 10, 3));
        assert_eq!(term.graphics_at_row(5).len(), 1);
        assert_eq!(term.graphics_at_row(6).len(), 1);
        assert_eq!(term.graphics_at_row(7).len(), 0);
    }

    #[test]
    fn test_adjust_graphics_for_scroll_up_tall_graphic_bottom_visible() {
        // Bug fix test: Tall graphics should remain if their bottom is still visible
        // This reproduces the snake.sixel issue: 450px (225 rows) graphic in 40-row terminal
        let mut term = Terminal::new(80, 40);

        // Create a tall graphic at row 0, height 450 pixels = 225 terminal rows
        // Bottom is at row 224
        term.graphics
            .graphics_store
            .add_graphic(create_test_graphic(0, 0, 600, 450));

        // Scroll up by 186 rows (simulating cursor advancing from 0 to 225, then scrolling back to fit)
        // After scroll: top would be at -186 (clamped to 0), bottom at 38 (visible!)
        adjust_graphics_for_scroll_up(
            &mut term.grid,
            &mut term.graphics.graphics_store,
            186,
            0,
            39,
        );

        // Graphic should still exist (bottom is visible)
        assert_eq!(
            term.graphics.graphics_store.graphics_count(),
            1,
            "Graphic should remain when bottom is visible"
        );

        // Position should be clamped to 0
        assert_eq!(
            term.graphics.graphics_store.all_graphics()[0].position.1,
            0,
            "Position should be clamped to 0"
        );

        // After clamping to position 0, graphic still has height 225 rows
        // 186 of those rows are cut off the top, so it shows on rows 0-38
        assert!(
            !term.graphics_at_row(0).is_empty(),
            "Graphic should be visible at row 0"
        );
        assert!(
            !term.graphics_at_row(38).is_empty() && term.graphics_at_row(39).is_empty(),
            "Graphic should end at row 38"
        );

        // The graphic spans to row 224, so any row >= 225 would not show it
        // But our terminal only has 40 rows, so we can't test row 225
        // Instead verify the graphic height is still 225 rows
        assert_eq!(
            term.graphics.graphics_store.all_graphics()[0].height,
            450,
            "Graphic height should be unchanged"
        );

        // Verify scroll offset tracks how many rows scrolled off the top
        assert_eq!(
            term.graphics.graphics_store.all_graphics()[0].scroll_offset_rows,
            186,
            "Should track 186 rows scrolled off"
        );
    }

    #[test]
    fn test_adjust_graphics_for_scroll_up_tall_graphic_completely_off() {
        // Test that graphics are removed when bottom scrolls completely off
        let mut term = Terminal::new(80, 40);

        // Create a graphic at row 0, height 40 pixels = 20 terminal rows
        term.graphics
            .graphics_store
            .add_graphic(create_test_graphic(0, 0, 100, 40));

        // Scroll up by 25 rows (more than the graphic's height of 20 rows)
        // Bottom is at row 19, so 25 >= 20 means completely off screen
        adjust_graphics_for_scroll_up(&mut term.grid, &mut term.graphics.graphics_store, 25, 0, 39);

        // Graphic should be removed
        assert_eq!(
            term.graphics.graphics_store.graphics_count(),
            0,
            "Graphic should be removed when bottom scrolls off"
        );
    }

    #[test]
    fn test_adjust_graphics_for_scroll_up_tall_graphic_edge_case() {
        // Test edge case where scroll amount equals graphic bottom
        let mut term = Terminal::new(80, 40);

        // Create a graphic at row 0, height 40 pixels = 20 terminal rows
        // Bottom is at row 19
        term.graphics
            .graphics_store
            .add_graphic(create_test_graphic(0, 0, 100, 40));

        // Scroll up by exactly 20 rows (n >= graphic_bottom means remove)
        adjust_graphics_for_scroll_up(&mut term.grid, &mut term.graphics.graphics_store, 20, 0, 39);

        // Graphic should be removed (boundary condition)
        assert_eq!(
            term.graphics.graphics_store.graphics_count(),
            0,
            "Graphic should be removed when n >= bottom"
        );
    }

    // ===== Helper: 4x4 solid-red PNG, base64-encoded (for inline image tests) =====
    const TINY_PNG_B64: &str =
        "iVBORw0KGgoAAAANSUhEUgAAAAQAAAAECAYAAACp8Z5+AAAAFUlEQVR4nGP8z8DwnwEJMCFziBMAAIPRAgYEvCRHAAAAAElFTkSuQmCC";

    // ====================================================================
    // decode_iterm_filename
    // ====================================================================

    #[test]
    fn test_decode_iterm_filename_missing_name() {
        let mut params = std::collections::HashMap::new();
        params.insert("size".to_string(), "10".to_string());
        // No "name" key -> empty string
        assert_eq!(Terminal::decode_iterm_filename(&params), "");
    }

    #[test]
    fn test_decode_iterm_filename_invalid_base64() {
        let mut params = std::collections::HashMap::new();
        // Invalid base64 (contains illegal chars) -> falls back to empty
        params.insert("name".to_string(), "not!!!valid!!!base64@@@".to_string());
        assert_eq!(Terminal::decode_iterm_filename(&params), "");
    }

    #[test]
    fn test_decode_iterm_filename_valid() {
        use base64::Engine;
        let original = "hello.txt";
        let encoded = base64::engine::general_purpose::STANDARD.encode(original.as_bytes());
        let mut params = std::collections::HashMap::new();
        params.insert("name".to_string(), encoded);
        assert_eq!(Terminal::decode_iterm_filename(&params), original);
    }

    #[test]
    fn test_decode_iterm_filename_invalid_utf8() {
        use base64::Engine;
        // 0xFF 0xFE is not valid UTF-8 on its own
        let bad_bytes: [u8; 2] = [0xFF, 0xFE];
        let encoded = base64::engine::general_purpose::STANDARD.encode(bad_bytes);
        let mut params = std::collections::HashMap::new();
        params.insert("name".to_string(), encoded);
        // Invalid UTF-8 after successful base64 decode -> falls back to empty
        assert_eq!(Terminal::decode_iterm_filename(&params), "");
    }

    // ====================================================================
    // handle_iterm_image dispatch
    // ====================================================================

    #[test]
    fn test_handle_iterm_image_routes_multipart_file() {
        let mut term = create_test_terminal();
        // MultipartFile= with inline=1 and size param initializes multipart state
        term.handle_iterm_image("MultipartFile=inline=1;size=4");
        assert!(
            term.graphics.iterm_multipart_buffer.is_some(),
            "MultipartFile= should initialize multipart buffer"
        );
        let state = term.graphics.iterm_multipart_buffer.as_ref().unwrap();
        assert!(!state.is_file_transfer, "inline=1 -> not a file transfer");
        assert_eq!(state.total_size, Some(4));
    }

    #[test]
    fn test_handle_iterm_image_routes_file_part() {
        let mut term = create_test_terminal();
        // FilePart= without a preceding MultipartFile -> no state, no panic,
        // and a drop diagnostic instead of silence
        term.handle_iterm_image("FilePart=AAAA");
        assert!(term.graphics.iterm_multipart_buffer.is_none());
        assert!(term
            .events
            .terminal_events
            .iter()
            .any(|e| matches!(e, TerminalEvent::InlineImageDropped { .. })));
    }

    #[test]
    fn test_handle_iterm_image_routes_single_file_no_colon() {
        let mut term = create_test_terminal();
        // No ':' separator -> nothing added, drop diagnostic emitted
        term.handle_iterm_image("File=inline=1");
        assert_eq!(term.graphics_count(), 0);
        assert!(term
            .events
            .terminal_events
            .iter()
            .any(|e| matches!(e, TerminalEvent::InlineImageDropped { .. })));
    }

    // ====================================================================
    // handle_multipart_file_start
    // ====================================================================

    #[test]
    fn test_multipart_inline_rejected_on_total_memory_limit() {
        let mut term = create_test_terminal();
        let limits = *term.graphics.graphics_store.limits();
        // Size one byte larger than max_total_memory should be rejected
        let too_big = limits.max_total_memory + 1;
        term.handle_iterm_image(&format!("MultipartFile=inline=1;size={}", too_big));
        assert!(
            term.graphics.iterm_multipart_buffer.is_none(),
            "Inline MultipartFile exceeding max_total_memory must be rejected"
        );
    }

    #[test]
    fn test_multipart_inline_without_size_initiates_state() {
        let mut term = create_test_terminal();
        // inline=1 but no size -> state still initialized (size optional)
        term.handle_iterm_image("MultipartFile=inline=1");
        let state = term.graphics.iterm_multipart_buffer.as_ref();
        assert!(state.is_some());
        assert_eq!(state.unwrap().total_size, None);
    }

    #[test]
    fn test_multipart_file_transfer_rejected_on_transfer_size_limit() {
        let mut term = create_test_terminal();
        // inline absent/0 -> file transfer path; size over max_transfer_size (50 MiB) rejected
        let too_big = term.graphics.file_transfer_manager.max_transfer_size() + 1;
        term.handle_iterm_image(&format!("MultipartFile=size={}", too_big));
        assert!(
            term.graphics.iterm_multipart_buffer.is_none(),
            "File-transfer MultipartFile exceeding max_transfer_size must be rejected"
        );
        // No FileTransferStarted event should be emitted, but the drop is
        // diagnosed instead of silently vanishing
        assert!(!term
            .events
            .terminal_events
            .iter()
            .any(|e| matches!(e, TerminalEvent::FileTransferStarted { .. })));
        assert!(term
            .events
            .terminal_events
            .iter()
            .any(|e| matches!(e, TerminalEvent::InlineImageDropped { .. })));
    }

    #[test]
    fn test_multipart_file_transfer_initiates_with_started_event() {
        use crate::terminal::TerminalEvent;
        let mut term = create_test_terminal();
        // inline absent -> file transfer path; small size accepted
        term.handle_iterm_image("MultipartFile=size=4;name=aGV5LnR4dA==");
        let state = term
            .graphics
            .iterm_multipart_buffer
            .as_ref()
            .expect("state");
        assert!(state.is_file_transfer, "inline absent -> file transfer");
        assert!(state.transfer_id.is_some());

        // Should have emitted exactly one FileTransferStarted event with the decoded filename
        let started = term
            .events
            .terminal_events
            .iter()
            .filter_map(|e| match e {
                TerminalEvent::FileTransferStarted { filename, .. } => Some(filename.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(started, vec![Some("hey.txt".to_string())]);
    }

    // ====================================================================
    // handle_file_part
    // ====================================================================

    #[test]
    fn test_file_part_without_multipart_emits_diagnostic() {
        let mut term = create_test_terminal();
        term.handle_iterm_image("FilePart=AAAA");
        assert!(term.graphics.iterm_multipart_buffer.is_none());
        assert!(term
            .events
            .terminal_events
            .iter()
            .any(|e| matches!(e, TerminalEvent::InlineImageDropped { .. })));
    }

    #[test]
    fn test_file_part_invalid_base64_clears_inline_state() {
        let mut term = create_test_terminal();
        term.handle_iterm_image("MultipartFile=inline=1;size=4");
        assert!(term.graphics.iterm_multipart_buffer.is_some());

        // Send an invalid base64 chunk -> decode error clears state, no panic
        term.handle_iterm_image("FilePart=@@@not-base64@@@");
        assert!(
            term.graphics.iterm_multipart_buffer.is_none(),
            "Invalid base64 chunk must clear multipart buffer"
        );
    }

    #[test]
    fn test_file_part_invalid_base64_emits_failure_for_file_transfer() {
        use crate::terminal::TerminalEvent;
        let mut term = create_test_terminal();
        // File transfer (inline absent)
        term.handle_iterm_image("MultipartFile=size=4");
        let transfer_id = term
            .graphics
            .iterm_multipart_buffer
            .as_ref()
            .unwrap()
            .transfer_id
            .unwrap();

        term.handle_iterm_image("FilePart=@@@bad@@@");

        // State cleared and a FileTransferFailed event emitted
        assert!(term.graphics.iterm_multipart_buffer.is_none());
        let failed = term.events.terminal_events.iter().any(|e| {
            matches!(
                e,
                TerminalEvent::FileTransferFailed { id, .. } if *id == transfer_id
            )
        });
        assert!(failed, "expected FileTransferFailed for bad base64");
    }

    #[test]
    fn test_file_part_inline_accumulated_exceeds_expected_clears_state() {
        let mut term = create_test_terminal();
        // inline=1 with size=2; we'll send one chunk decoding to more than 2 bytes
        term.handle_iterm_image("MultipartFile=inline=1;size=2");

        // "AAAA" decodes to 3 bytes (0x00 0x00 0x00), which exceeds size=2
        term.handle_iterm_image("FilePart=AAAA");

        assert!(
            term.graphics.iterm_multipart_buffer.is_none(),
            "Exceeding expected size on inline transfer must clear state"
        );
        assert_eq!(term.graphics_count(), 0);
    }

    #[test]
    fn test_file_part_missing_size_keeps_collecting() {
        let mut term = create_test_terminal();
        // inline=1 with NO size param
        term.handle_iterm_image("MultipartFile=inline=1");
        term.handle_iterm_image("FilePart=AAAA");
        // Without a size parameter only FileEnd completes the transfer.
        assert!(term.graphics.iterm_multipart_buffer.is_some());
        term.handle_iterm_image("FileEnd");
        assert!(term.graphics.iterm_multipart_buffer.is_none());
    }

    /// FileEnd short of the declared size= is a failure that names both
    /// numbers, not a completion with fewer bytes.
    #[test]
    fn test_file_end_before_the_declared_size_fails_the_transfer() {
        let mut term = create_test_terminal();
        term.handle_iterm_image("MultipartFile=name=aGV5LnR4dA==;size=10");
        term.handle_iterm_image("FilePart=QUJD");
        term.handle_iterm_image("FileEnd");
        // The failed download keeps its bytes, as every ended transfer does.
        let used = term.output_budget.budget.used();
        term.handle_iterm_image("MultipartFile=inline=1;size=10");
        term.handle_iterm_image("FilePart=QUJD");
        term.handle_iterm_image("FileEnd");

        let events = &term.events.terminal_events;
        let reason = "FileEnd after 3 of the declared 10 bytes";
        assert!(events.iter().any(
            |e| matches!(e, TerminalEvent::FileTransferFailed { reason: r, .. } if r == reason)
        ));
        assert!(events
            .iter()
            .any(|e| matches!(e, TerminalEvent::InlineImageDropped { reason: r } if r == reason)));
        assert!(!events
            .iter()
            .any(|e| matches!(e, TerminalEvent::FileTransferCompleted { .. })));
        assert!(term.graphics.iterm_multipart_buffer.is_none());
        assert_eq!(term.graphics_count(), 0);
        // The dropped image holds nothing.
        assert_eq!(term.output_budget.budget.used(), used);
    }

    #[test]
    fn test_file_end_completes_an_unsized_download() {
        let mut term = create_test_terminal();
        term.handle_iterm_image("MultipartFile=name=aGV5LnR4dA==");
        term.handle_iterm_image("FilePart=QUJD");
        term.handle_iterm_image("FileEnd");
        assert!(term
            .events
            .terminal_events
            .iter()
            .any(|e| matches!(e, TerminalEvent::FileTransferCompleted { size: 3, .. })));
    }

    // ====================================================================
    // finalize_multipart_transfer (inline path -> single-file transfer)
    // ====================================================================

    #[test]
    fn test_finalize_multipart_inline_image_end_to_end() {
        use crate::graphics::GraphicProtocol;
        let mut term = create_test_terminal();
        // size must equal the decoded byte length of TINY_PNG_B64 (78)
        use base64::Engine;
        let decoded_len = base64::engine::general_purpose::STANDARD
            .decode(TINY_PNG_B64.as_bytes())
            .unwrap()
            .len();
        term.handle_iterm_image(&format!(
            "MultipartFile=inline=1;size={};name={}",
            decoded_len,
            base64::engine::general_purpose::STANDARD.encode("img.png".as_bytes())
        ));

        // Send the entire image as a single FilePart
        term.handle_iterm_image(&format!("FilePart={}", TINY_PNG_B64));

        // Finalization should have decoded and stored the inline image
        assert_eq!(
            term.graphics_count(),
            1,
            "Completed inline multipart transfer should add a graphic"
        );
        let g = &term.all_graphics()[0];
        assert_eq!(g.protocol, GraphicProtocol::ITermInline);
        assert_eq!(g.width, 4);
        assert_eq!(g.height, 4);
    }

    #[test]
    fn test_finalize_multipart_file_transfer_completes() {
        use crate::terminal::TerminalEvent;
        let mut term = create_test_terminal();
        // File transfer with known size = 5 bytes
        use base64::Engine;
        let payload = "hello";
        let b64 = base64::engine::general_purpose::STANDARD.encode(payload.as_bytes());
        term.handle_iterm_image(&format!("MultipartFile=size={}", payload.len()));
        let transfer_id = term
            .graphics
            .iterm_multipart_buffer
            .as_ref()
            .unwrap()
            .transfer_id
            .unwrap();

        term.handle_iterm_image(&format!("FilePart={}", b64));

        // Buffer cleared, transfer moved to completed, Completed event emitted
        assert!(term.graphics.iterm_multipart_buffer.is_none());
        let completed = term.events.terminal_events.iter().any(|e| matches!(
            e,
            TerminalEvent::FileTransferCompleted { id, size, .. } if *id == transfer_id && *size == payload.len()
        ));
        assert!(
            completed,
            "expected FileTransferCompleted after final chunk"
        );
        // After completion the transfer leaves the active map and lands in
        // the completed ring buffer (FileTransferManager::get_transfer only
        // inspects active transfers).
        let in_completed = term
            .graphics
            .file_transfer_manager
            .completed_transfers()
            .iter()
            .any(|t| t.id == transfer_id);
        assert!(
            in_completed,
            "completed transfer should be in completed ring"
        );
    }

    // ====================================================================
    // handle_single_file_transfer error / file-download paths
    // ====================================================================

    #[test]
    fn test_single_file_unsupported_command_prefix() {
        let mut term = create_test_terminal();
        // Looks like an iTerm2 sequence but prefix is not "File="
        term.handle_iterm_image("SetUserVar=foo=bar:baz");
        assert_eq!(term.graphics_count(), 0);
        assert!(term
            .events
            .terminal_events
            .iter()
            .any(|e| matches!(e, TerminalEvent::InlineImageDropped { .. })));
    }

    #[test]
    fn test_single_file_inline_invalid_image_data_no_graphic() {
        let mut term = create_test_terminal();
        // inline=1 but the base64 payload is not a valid image -> decode_image errors, no graphic
        term.handle_iterm_image("File=inline=1:ZGF0YQ=="); // "data"
        assert_eq!(
            term.graphics_count(),
            0,
            "Invalid image bytes must not produce a graphic"
        );
    }

    #[test]
    fn test_single_file_inline_valid_png_adds_graphic() {
        use crate::graphics::GraphicProtocol;
        let mut term = create_test_terminal();
        term.handle_iterm_image(&format!("File=inline=1:{}", TINY_PNG_B64));
        assert_eq!(term.graphics_count(), 1);
        let g = &term.all_graphics()[0];
        assert_eq!(g.protocol, GraphicProtocol::ITermInline);
        assert_eq!(g.width, 4);
        assert_eq!(g.height, 4);
        // cell dimensions should be set on the stored graphic
        assert!(g.cell_dimensions.is_some());
    }

    #[test]
    fn test_single_file_inline_valid_png_moves_cursor() {
        let mut term = create_test_terminal();
        let start_row = term.cursor.row;
        term.handle_iterm_image(&format!("File=inline=1:{}", TINY_PNG_B64));
        // 4px tall image, cell height 2 -> 2 rows; cursor advances past it
        assert!(
            term.cursor.row >= start_row + 2,
            "cursor should advance past graphic height"
        );
        assert_eq!(
            term.cursor.col, 0,
            "cursor column resets to 0 after inline image"
        );
    }

    #[test]
    fn test_single_file_download_path_completes_transfer() {
        use crate::terminal::TerminalEvent;
        let mut term = create_test_terminal();
        use base64::Engine;
        let payload = b"file-contents";
        let b64 = base64::engine::general_purpose::STANDARD.encode(payload);
        // inline=0 -> file download path; name is base64 of "doc.bin"
        term.handle_iterm_image(&format!(
            "File=inline=0;name={}:{}",
            base64::engine::general_purpose::STANDARD.encode("doc.bin".as_bytes()),
            b64
        ));

        // No graphic added (it's a download, not inline)
        assert_eq!(term.graphics_count(), 0);

        // Exactly one Started followed by one Completed for this transfer
        let mut started = 0;
        let mut completed = 0;
        for e in &term.events.terminal_events {
            match e {
                TerminalEvent::FileTransferStarted { filename, .. } => {
                    started += 1;
                    assert_eq!(filename.as_deref(), Some("doc.bin"));
                }
                TerminalEvent::FileTransferCompleted { size, .. } => {
                    completed += 1;
                    assert_eq!(*size, payload.len());
                }
                _ => {}
            }
        }
        assert_eq!(started, 1);
        assert_eq!(completed, 1);
    }

    #[test]
    fn test_single_file_download_invalid_base64_is_noop() {
        let mut term = create_test_terminal();
        // inline=0 but payload is not valid base64 -> early return, no transfer started
        term.handle_iterm_image("File=inline=0:@@@bad-base64@@@");
        assert_eq!(term.graphics_count(), 0);
        let any_transfer = !term
            .events
            .terminal_events
            .iter()
            .any(|e| matches!(e, TerminalEvent::FileTransferStarted { .. }));
        assert!(any_transfer, "no transfer should start on bad base64");
    }

    // ====================================================================
    // Scrollback query methods (scrollback_graphics / counts)
    // ====================================================================

    #[test]
    fn test_scrollback_graphics_queries_empty() {
        let term = create_test_terminal();
        assert_eq!(term.scrollback_graphics_count(), 0);
        assert_eq!(term.all_scrollback_graphics().len(), 0);
        assert_eq!(term.scrollback_graphics(0, 10).len(), 0);
    }

    #[test]
    fn test_scrollback_graphics_after_full_scroll_off() {
        let mut term = create_test_terminal();
        // Graphic at row 0, height 4px = 2 terminal rows. Scroll up 3 rows so it
        // scrolls completely off (scroll_offset_rows=3 >= height_in_rows=2).
        term.graphics
            .graphics_store
            .add_graphic(create_test_graphic(0, 0, 10, 4));

        adjust_graphics_for_scroll_up(&mut term.grid, &mut term.graphics.graphics_store, 3, 0, 23);

        // Graphic moved from placements to scrollback storage
        assert_eq!(term.graphics_count(), 0);
        assert_eq!(term.scrollback_graphics_count(), 1);
        assert_eq!(term.all_scrollback_graphics().len(), 1);

        // scrollback_row was set to old_scrollback_len. Terminal has no prior
        // scrollback so old_scrollback_len = scrollback_len(3) - n(3) = 0.
        let sb = &term.all_scrollback_graphics()[0];
        assert_eq!(sb.scrollback_row, Some(0));

        // Range query: scrollback_row 0 is in [0, 1) but not [1, 5)
        assert_eq!(term.scrollback_graphics(0, 1).len(), 1);
        assert_eq!(term.scrollback_graphics(1, 5).len(), 0);
    }

    // ====================================================================
    // Export / import JSON round-trip
    // ====================================================================

    #[test]
    fn test_export_json_graphics_empty() {
        let term = create_test_terminal();
        let json = term.export_json_graphics();
        // Should be valid JSON (not necessarily non-empty, but must parse)
        assert!(serde_json::from_str::<serde_json::Value>(&json).is_ok());
    }

    #[test]
    fn test_export_import_json_round_trip() {
        let mut term = create_test_terminal();
        term.graphics
            .graphics_store
            .add_graphic(create_test_graphic(3, 7, 20, 10));
        term.graphics
            .graphics_store
            .add_graphic(create_test_graphic(0, 0, 5, 5));
        let original_count = term.graphics_count();
        let exported = term.export_json_graphics();

        // Clear and re-import
        term.clear_graphics();
        assert_eq!(term.graphics_count(), 0);

        let imported = term.import_json_graphics(&exported).expect("import ok");
        assert_eq!(imported, original_count);
        assert_eq!(term.graphics_count(), original_count);
        // Verify one graphic landed back at its original position
        let positions: Vec<(usize, usize)> =
            term.all_graphics().iter().map(|g| g.position).collect();
        assert!(positions.contains(&(3, 7)));
        assert!(positions.contains(&(0, 0)));
    }

    #[test]
    fn test_import_json_graphics_invalid_returns_error() {
        let mut term = create_test_terminal();
        let result = term.import_json_graphics("not valid json {{{");
        assert!(result.is_err(), "invalid JSON should return Err");
    }

    // ====================================================================
    // graphics_store_mut (mutable accessor) and scrollback_position
    // ====================================================================

    #[test]
    fn test_graphics_store_mut_allows_mutation() {
        let mut term = create_test_terminal();
        // Use the mutable accessor to add a graphic directly
        term.graphics_store_mut()
            .add_graphic(create_test_graphic(0, 0, 8, 8));
        assert_eq!(term.graphics_count(), 1);
    }

    #[test]
    fn test_graphics_store_mut_notify_scrollback_advance() {
        let mut term = create_test_terminal();
        // Exercising the scrollback_position counter via the mutable accessor
        term.graphics_store_mut().notify_scrollback_advance(5);
        assert_eq!(term.graphics_store().scrollback_position(), 5);
        term.graphics_store_mut().notify_scrollback_advance(3);
        assert_eq!(term.graphics_store().scrollback_position(), 8);
    }

    // --- Unified untrusted-output memory budget (ENH-062) ---

    /// A kitty APC payload whose PNG header declares 16384x4800 RGBA pixels
    /// (~300 MiB decoded): over the 64M-pixel decode cap, so it is refused
    /// before any pixel buffer is allocated. Only magic + IHDR + CRC are
    /// needed — the decoder probes the header before decoding anything.
    fn oversize_kitty_apc() -> Vec<u8> {
        fn crc32(data: &[u8]) -> u32 {
            let mut crc: u32 = 0xFFFF_FFFF;
            for &b in data {
                crc ^= b as u32;
                for _ in 0..8 {
                    let mask = (crc & 1).wrapping_neg();
                    crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
                }
            }
            !crc
        }
        let (w, h): (u32, u32) = (16384, 4800);
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&w.to_be_bytes());
        png.extend_from_slice(&h.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0]);
        let crc = crc32(&png[12..]);
        png.extend_from_slice(&crc.to_be_bytes());
        // Minimal valid IDAT (zlib stream over empty data) + IEND, so the
        // decoder's header probe reads the declared dimensions instead of
        // failing with "unexpected end of file".
        png.extend_from_slice(&11u32.to_be_bytes());
        png.extend_from_slice(b"IDAT");
        png.extend_from_slice(&[
            0x78, 0x01, 0x01, 0x00, 0x00, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x01,
        ]);
        png.extend_from_slice(
            &crc32(&[
                0x78, 0x01, 0x01, 0x00, 0x00, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x01,
            ])
            .to_be_bytes(),
        );
        png.extend_from_slice(&[0, 0, 0, 0]);
        png.extend_from_slice(b"IEND");
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
        let mut seq = vec![0x1b, b'_', b'G'];
        seq.extend_from_slice(format!("f=100,s={w},v={h},i=1,a=T;").as_bytes());
        seq.extend_from_slice(b64.as_bytes());
        seq.extend_from_slice(&[0x1b, b'\\']);
        seq
    }

    /// ENH-062 acceptance smoke: a ~300 MiB kitty graphic pushed through
    /// process() stays bounded (nothing retained) and emits exactly one
    /// OutputBudgetExceeded for the graphics store.
    #[test]
    fn kitty_300mib_graphic_refused_with_budget_event() {
        let mut term = Terminal::new(80, 24);
        term.process(&oversize_kitty_apc());
        let events = term.poll_events();
        let budget_events: Vec<_> = events
            .iter()
            .filter(|e| {
                matches!(
                    e.kind(),
                    crate::terminal::TerminalEventKind::OutputBudgetExceeded
                )
            })
            .collect();
        assert_eq!(
            budget_events.len(),
            1,
            "exactly one budget event expected, got {budget_events:?}"
        );
        match &budget_events[0] {
            TerminalEvent::OutputBudgetExceeded { store, bytes } => {
                assert_eq!(*store, crate::graphics::budget::BudgetStore::Graphics);
                assert_eq!(*bytes, 16384 * 4800 * 4);
            }
            other => panic!("unexpected event {other:?}"),
        }
        assert_eq!(term.graphics_count(), 0, "nothing may be retained");
        assert_eq!(term.graphics_store().dropped_count(), 0);
    }

    /// MultipartFile declared over the graphics limit emits the unified
    /// budget event alongside the per-store diagnostic.
    #[test]
    fn multipart_oversize_declared_size_emits_budget_event() {
        let mut term = Terminal::new(80, 24);
        let oversize = 300 * 1024 * 1024usize;
        term.process(
            format!("\x1b]1337;MultipartFile=inline=1;size={oversize};name=YQ==\x07").as_bytes(),
        );
        let events = term.poll_events();
        assert!(events.iter().any(|e| matches!(
            e.kind(),
            crate::terminal::TerminalEventKind::OutputBudgetExceeded
        )));
        assert!(events.iter().any(|e| matches!(
            e.kind(),
            crate::terminal::TerminalEventKind::InlineImageDropped
        )));
        assert!(term.graphics.iterm_multipart_buffer.is_none());
    }

    /// A completed inline multipart frees its aggregate reservation, so a
    /// later MultipartFile of the same declared size passes admission.
    #[test]
    fn inline_multipart_reservation_released_on_finalize() {
        use crate::graphics::budget::OutputMemoryBudget;
        use std::sync::Arc;

        let mut term = Terminal::new(80, 24);
        let budget = Arc::new(OutputMemoryBudget::new(50_000));
        term.output_budget.budget = budget.clone();
        term.wire_output_budget();

        let chunk = "A".repeat(20_000); // 15,000 decoded bytes
                                        // First MultipartFile: size declares 30,000 (two chunks), then only
                                        // one FilePart — the buffer stays in flight holding the reservation.
        term.process("\x1b]1337;MultipartFile=inline=1;size=30000;name=YQ==\x07".as_bytes());
        term.process(format!("\x1b]1337;FilePart={chunk}\x07").as_bytes());
        assert_eq!(budget.multipart_bytes(), 15_000);

        // A second MultipartFile restart must release the first buffer's
        // reservation before admitting the new one.
        term.process("\x1b]1337;MultipartFile=inline=1;size=30000;name=Yg==\x07".as_bytes());
        assert_eq!(budget.multipart_bytes(), 0);
        term.process(format!("\x1b]1337;FilePart={chunk}\x07").as_bytes());
        assert_eq!(budget.multipart_bytes(), 15_000);

        // Completing the transfer releases the reservation.
        term.process(format!("\x1b]1337;FilePart={chunk}\x07").as_bytes());
        assert_eq!(budget.multipart_bytes(), 0);
        assert!(term.graphics.iterm_multipart_buffer.is_none());
    }

    #[test]
    fn disabled_graphics_drop_inline_images_and_keep_downloads() {
        let mut term = Terminal::new(20, 8);
        term.set_graphics_enabled(false);
        let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhWpRsQAAAABJRU5ErkJggg==";
        let dropped = |term: &mut Terminal| {
            term.poll_events()
                .iter()
                .filter(|e| matches!(e, TerminalEvent::InlineImageDropped { .. }))
                .count()
        };

        term.handle_iterm_image(&format!("File=inline=1:{png}"));
        assert_eq!((term.graphics_count(), dropped(&mut term)), (0, 1));

        term.handle_iterm_image("MultipartFile=inline=1");
        term.handle_iterm_image(&format!("FilePart={png}"));
        term.handle_iterm_image("FileEnd");
        assert_eq!((term.graphics_count(), dropped(&mut term)), (0, 1));

        term.handle_iterm_image("MultipartFile=size=4;name=aGV5LnR4dA==");
        term.handle_iterm_image("FilePart=aGV5IQ==");
        assert!(term
            .poll_events()
            .iter()
            .any(|e| matches!(e, TerminalEvent::FileTransferCompleted { .. })));
        term.handle_iterm_image("File=name=aGV5LnR4dA==;size=4:aGV5IQ==");
        assert!(term
            .poll_events()
            .iter()
            .any(|e| matches!(e, TerminalEvent::FileTransferCompleted { .. })));
    }


    #[test]
    fn a_tga_with_its_footer_is_shown() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let tga = |width: u16, height: u16, footer: bool| {
            let mut data = vec![0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            data.extend(width.to_le_bytes());
            data.extend(height.to_le_bytes());
            data.extend([24, 0, 0, 0, 255]);
            if footer {
                data.extend([0; 8]);
                data.extend_from_slice(b"TRUEVISION-XFILE.\0");
            }
            format!("File=inline=1:{}", STANDARD.encode(data))
        };
        for (command, shown) in [
            (tga(1, 1, true), 1),
            (tga(1, 1, false), 0),
            (tga(u16::MAX, u16::MAX, true), 0),
        ] {
            let mut term = Terminal::new(20, 8);
            term.handle_iterm_image(&command);
            let dropped = term
                .poll_events()
                .iter()
                .any(|e| matches!(e, TerminalEvent::InlineImageDropped { .. }));
            assert_eq!((term.graphics_count(), dropped), (shown, shown == 0));
        }
    }
}
