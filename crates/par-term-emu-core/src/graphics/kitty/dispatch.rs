//! Kitty command dispatch: delete, placement, transmit, frame, and
//! animation-control commands applied to the graphics store.

use super::*;
use crate::graphics::FrameEdit;

/// The grid position a delete command's 1-based `x=`/`y=` cell names.
fn one_based_cell(x: u32, y: u32) -> Option<(usize, usize)> {
    Some(((x as usize).checked_sub(1)?, (y as usize).checked_sub(1)?))
}

impl KittyParser {
    /// Handle `a=d` (delete): resolve the delete target against the
    /// graphics store and remove matching placements/images. Follows the
    /// spec's deleting-section grammar: lowercase letters delete matching
    /// placements and keep stored data (the image can be re-displayed with
    /// `a=p` without retransmitting); uppercase letters also free the
    /// stored data of every affected image left without a placement
    /// ("when all placements for an image have been deleted, the image is
    /// also deleted"). Deleting is idempotent: a target naming an id that
    /// does not exist is a no-op, not an error. `n`/`N` (newest image by
    /// number) is not implemented because the parser has no `I=` key.
    pub(super) fn apply_delete_command(
        &self,
        position: (usize, usize),
        store: &mut GraphicsStore,
    ) -> Result<KittyGraphicResult, GraphicsError> {
        // `a=d` without any other keys deletes all placements visible on
        // screen ("If specified without any other keys, it will delete all
        // images visible on screen"). A `d=` that failed to resolve from
        // its identifying parameters is malformed, not a bare delete.
        let Some(delete_target) = self.delete_target else {
            if self.params.contains_key("d") {
                return Err(GraphicsError::KittyError(
                    "delete target could not be resolved from its identifying parameters"
                        .to_string(),
                ));
            }
            store.clear_buffer(store.active_buffer());
            store.virtual_placements.clear();
            return Ok(KittyGraphicResult::None);
        };
        let free_data = self.delete_frees_data;
        // Deletes by screen position reach the screen in use only; deletes
        // by id reach an image wherever it is.
        let screen = store.active_buffer();
        // Affected image ids: what the criteria matched, so the uppercase
        // forms can free stored data for ids left without placements.
        let mut affected: Vec<u32> = Vec::new();
        match delete_target {
            KittyDeleteTarget::All => {
                affected.extend(
                    store
                        .placements
                        .iter()
                        .filter(|g| g.protocol == GraphicProtocol::Kitty)
                        .filter_map(|g| g.kitty_image_id),
                );
                affected.extend(store.shared_images.keys().copied());
                affected.extend(store.animations.keys().copied());
                store.clear_buffer(screen);
                store.virtual_placements.clear();
            }
            KittyDeleteTarget::AtCursor => {
                affected.extend(
                    store
                        .placements
                        .iter()
                        .filter(|g| g.position == position && g.protocol == GraphicProtocol::Kitty)
                        .filter_map(|g| g.kitty_image_id),
                );
                store.placements.retain(|g| {
                    g.placement.buffer != screen
                        || g.position != position
                        || g.protocol != GraphicProtocol::Kitty
                });
            }
            KittyDeleteTarget::Frames => {
                let Some(id) = self.image_id else {
                    return Err(GraphicsError::KittyError(
                        "animation frames delete requires i=".to_string(),
                    ));
                };
                // The frames go in both forms ("delete animation frames");
                // the uppercase form additionally frees the image itself.
                store.remove_kitty_animation(id);
                if free_data {
                    affected.push(id);
                }
            }
            KittyDeleteTarget::ById(iid, pid) => {
                affected.push(iid);
                store.delete_kitty_graphics(Some(iid), pid);
            }
            KittyDeleteTarget::ByIdRange(x, y) => {
                let in_range = |id: u32| (x..=y).contains(&id);
                affected.extend(
                    store
                        .placements
                        .iter()
                        .filter(|g| g.protocol == GraphicProtocol::Kitty)
                        .filter(|g| g.kitty_image_id.is_some_and(in_range))
                        .filter_map(|g| g.kitty_image_id),
                );
                affected.extend(
                    store
                        .shared_images
                        .keys()
                        .copied()
                        .filter(|id| in_range(*id)),
                );
                affected.extend(store.animations.keys().copied().filter(|id| in_range(*id)));
                store.placements.retain(|g| {
                    g.protocol != GraphicProtocol::Kitty || !g.kitty_image_id.is_some_and(in_range)
                });
                store
                    .virtual_placements
                    .retain(|(iid, _), _| !in_range(*iid));
            }
            KittyDeleteTarget::ByCell(x, y) => {
                let cell = one_based_cell(x, y);
                affected.extend(
                    store
                        .placements
                        .iter()
                        .filter(|g| {
                            Some(g.position) == cell && g.protocol == GraphicProtocol::Kitty
                        })
                        .filter_map(|g| g.kitty_image_id),
                );
                store.placements.retain(|g| {
                    g.placement.buffer != screen
                        || Some(g.position) != cell
                        || g.protocol != GraphicProtocol::Kitty
                });
            }
            KittyDeleteTarget::ByCellZ(x, y, z) => {
                let cell = one_based_cell(x, y);
                affected.extend(
                    store
                        .placements
                        .iter()
                        .filter(|g| {
                            Some(g.position) == cell
                                && g.protocol == GraphicProtocol::Kitty
                                && g.placement.z_index == z
                        })
                        .filter_map(|g| g.kitty_image_id),
                );
                store.placements.retain(|g| {
                    g.placement.buffer != screen
                        || Some(g.position) != cell
                        || g.protocol != GraphicProtocol::Kitty
                        || g.placement.z_index != z
                });
            }
            KittyDeleteTarget::ByColumn(col) => {
                // `usize::MAX` is past every placement.
                let target_col = (col as usize).checked_sub(1).unwrap_or(usize::MAX);
                affected.extend(
                    store
                        .placements
                        .iter()
                        .filter(|g| g.protocol == GraphicProtocol::Kitty)
                        .filter(|g| {
                            let start_col = g.position.0;
                            let cell_width =
                                g.cell_dimensions.map(|(w, _)| w as usize).unwrap_or(1);
                            let end_col = start_col + g.width.div_ceil(cell_width);
                            !(target_col < start_col || target_col >= end_col)
                        })
                        .filter_map(|g| g.kitty_image_id),
                );
                store.placements.retain(|g| {
                    g.placement.buffer != screen || g.protocol != GraphicProtocol::Kitty || {
                        let start_col = g.position.0;
                        let cell_width = g.cell_dimensions.map(|(w, _)| w as usize).unwrap_or(1);
                        let end_col = start_col + g.width.div_ceil(cell_width);
                        target_col < start_col || target_col >= end_col
                    }
                });
            }
            KittyDeleteTarget::ByRow(row) => {
                let target_row = (row as usize).checked_sub(1).unwrap_or(usize::MAX);
                affected.extend(
                    store
                        .placements
                        .iter()
                        .filter(|g| g.protocol == GraphicProtocol::Kitty)
                        .filter(|g| {
                            let start_row = g.position.1;
                            let cell_height =
                                g.cell_dimensions.map(|(_, h)| h as usize).unwrap_or(2);
                            let end_row = start_row + g.height.div_ceil(cell_height);
                            !(target_row < start_row || target_row >= end_row)
                        })
                        .filter_map(|g| g.kitty_image_id),
                );
                store.placements.retain(|g| {
                    g.placement.buffer != screen || g.protocol != GraphicProtocol::Kitty || {
                        let start_row = g.position.1;
                        let cell_height = g.cell_dimensions.map(|(_, h)| h as usize).unwrap_or(2);
                        let end_row = start_row + g.height.div_ceil(cell_height);
                        target_row < start_row || target_row >= end_row
                    }
                });
            }
            KittyDeleteTarget::ByZIndex(z) => {
                affected.extend(
                    store
                        .placements
                        .iter()
                        .filter(|g| {
                            g.protocol == GraphicProtocol::Kitty && g.placement.z_index == z
                        })
                        .filter_map(|g| g.kitty_image_id),
                );
                store.placements.retain(|g| {
                    g.placement.buffer != screen
                        || g.protocol != GraphicProtocol::Kitty
                        || g.placement.z_index != z
                });
            }
        }
        store.settle_relatives();
        if free_data {
            affected.sort_unstable();
            affected.dedup();
            let orphans: Vec<u32> = affected
                .into_iter()
                .filter(|id| {
                    !store
                        .placements
                        .iter()
                        .any(|g| g.kitty_image_id == Some(*id))
                })
                .collect();
            store.free_kitty_data(orphans);
        }
        Ok(KittyGraphicResult::None)
    }

    /// `a=q`: try to load and decode the image as a transmission would, and
    /// store nothing. A file medium is refused before any file is touched
    /// unless `allow_file_media` is "all": a client that is told yes (kitten
    /// icat probes with `t=t`) goes on to send `t=f`, which is refused by
    /// default. Nothing is deleted, and every failed read reports the same.
    pub(crate) fn check_query(&self, store: &GraphicsStore) -> Result<(), GraphicsError> {
        let from_file = matches!(self.medium, KittyMedium::File | KittyMedium::TempFile);
        if from_file && self.allow_file_media != FileMediaMode::All {
            return Err(GraphicsError::KittyError(
                "Querying a file medium requires allow_file_media=\"all\"".to_string(),
            ));
        }
        if self.medium == KittyMedium::SharedMem {
            return Err(GraphicsError::KittyError(
                "Shared memory transmission not supported".to_string(),
            ));
        }
        let mut data = self.get_data()?;
        if data.is_empty() {
            return Err(GraphicsError::KittyError("No image data".to_string()));
        }
        let budget = store.shared_budget();
        if from_file {
            data = self
                .load_file_data(&data)
                .map_err(|_| GraphicsError::KittyError("Cannot read file".to_string()))?
                .0;
            if let Some(budget) = &budget {
                budget.earn_pixels(data.len());
            }
        }
        self.decode_pixels(&data, budget.as_deref()).map(drop)
    }

    /// Handle `a=p` (put): display a previously transmitted image, or
    /// create a virtual (Unicode-placeholder) placement when `U=1`.
    pub(super) fn apply_placement(
        &self,
        position: (usize, usize),
        store: &mut GraphicsStore,
    ) -> Result<KittyGraphicResult, GraphicsError> {
        // Display previously transmitted image or create virtual placement
        let image_id = self.image_id.unwrap_or(0);

        // If U=1, create a virtual placement
        if self.is_virtual {
            let cols = self.columns.unwrap_or(1) as usize;
            let rows = self.rows.unwrap_or(1) as usize;
            let placement_id = self.placement_id.unwrap_or(0);
            self.reject_relative_virtual()?;

            // Create virtual placement without image data
            let mut graphic = TerminalGraphic::new(
                next_graphic_id(),
                GraphicProtocol::Kitty,
                position,
                cols,
                rows,
                vec![], // Virtual placements don't need pixel data
            );
            graphic.kitty_image_id = Some(image_id);
            graphic.kitty_placement_id = Some(placement_id);
            graphic.is_virtual = true;
            store.add_virtual_placement(graphic);

            // Return virtual placement info for placeholder insertion
            return Ok(KittyGraphicResult::VirtualPlacement {
                image_id,
                placement_id,
                position,
                cols,
                rows,
            });
        }

        // Regular placement
        if let Some((width, height, pixels)) = store.get_kitty_image(image_id) {
            let mut graphic = TerminalGraphic::with_shared_pixels(
                next_graphic_id(),
                GraphicProtocol::Kitty,
                position,
                width,
                height,
                pixels,
            );
            graphic.kitty_image_id = Some(image_id);
            graphic.kitty_placement_id = self.placement_id;
            graphic.placement = self.build_placement();

            // Handle relative positioning
            if let Some(parent_img_id) = self.parent_image_id {
                graphic.parent_image_id = Some(parent_img_id);
                graphic.parent_placement_id = self.parent_placement_id;
                graphic.relative_x_offset = self.relative_x_offset.unwrap_or(0);
                graphic.relative_y_offset = self.relative_y_offset.unwrap_or(0);
            }
            store.attach_to_parent(&mut graphic)?;

            return Ok(KittyGraphicResult::Graphic(graphic));
        }
        // The spec's response example for an unknown id: `_Gi=<id>;ENOENT:<some
        // detailed error msg>` — carries ENOENT in the reply.
        Err(GraphicsError::KittyNotFound("Image not found".to_string()))
    }

    /// The protocol refuses a virtual placement that is also relative.
    fn reject_relative_virtual(&self) -> Result<(), GraphicsError> {
        match self.parent_image_id {
            Some(_) => Err(GraphicsError::KittyParent(
                "EINVAL",
                "a virtual placement cannot be relative".into(),
            )),
            None => Ok(()),
        }
    }

    /// Handle `a=t`/`a=T` (transmit / transmit+display): decode the
    /// payload per the transmission medium/format, cache it if an image id
    /// was given, and build a graphic when the action is `TransmitDisplay`.
    pub(super) fn apply_transmit_command(
        &self,
        position: (usize, usize),
        store: &mut GraphicsStore,
    ) -> Result<KittyGraphicResult, GraphicsError> {
        let raw_data = self.get_data()?;
        if raw_data.is_empty() {
            return Err(GraphicsError::KittyError("No image data".to_string()));
        }

        let compressed = self.is_compressed();

        let (width, height, pixels) = self.decode_payload(
            raw_data,
            "Shared memory transmission not supported",
            store.shared_budget().as_deref(),
        )?;
        let pixels = std::sync::Arc::new(pixels);

        // Store for reuse if image_id is specified
        if let Some(image_id) = self.image_id {
            store.store_kitty_image_shared(image_id, width, height, pixels.clone());
        }

        // Create graphic if TransmitDisplay, or virtual placement if U=1
        if self.action == KittyAction::TransmitDisplay {
            if self.is_virtual {
                let cols = self.columns.unwrap_or(1) as usize;
                let rows = self.rows.unwrap_or(1) as usize;
                let image_id = self.image_id.unwrap_or(0);
                let placement_id = self.placement_id.unwrap_or(0);
                self.reject_relative_virtual()?;

                // Create virtual placement
                let mut graphic = TerminalGraphic::new(
                    next_graphic_id(),
                    GraphicProtocol::Kitty,
                    position,
                    cols,
                    rows,
                    vec![], // Virtual placements don't need pixel data
                );
                graphic.kitty_image_id = Some(image_id);
                graphic.kitty_placement_id = Some(placement_id);
                graphic.is_virtual = true;
                graphic.was_compressed = compressed;
                store.add_virtual_placement(graphic);

                // Return virtual placement info for placeholder insertion
                Ok(KittyGraphicResult::VirtualPlacement {
                    image_id,
                    placement_id,
                    position,
                    cols,
                    rows,
                })
            } else {
                let mut graphic = TerminalGraphic::with_shared_pixels(
                    next_graphic_id(),
                    GraphicProtocol::Kitty,
                    position,
                    width,
                    height,
                    pixels,
                );
                graphic.kitty_image_id = self.image_id;
                graphic.kitty_placement_id = self.placement_id;
                graphic.was_compressed = compressed;
                graphic.placement = self.build_placement();

                // Handle relative positioning
                if let Some(parent_img_id) = self.parent_image_id {
                    graphic.parent_image_id = Some(parent_img_id);
                    graphic.parent_placement_id = self.parent_placement_id;
                    graphic.relative_x_offset = self.relative_x_offset.unwrap_or(0);
                    graphic.relative_y_offset = self.relative_y_offset.unwrap_or(0);
                }
                store.attach_to_parent(&mut graphic)?;

                Ok(KittyGraphicResult::Graphic(graphic))
            }
        } else {
            // Transmit only, no display
            Ok(KittyGraphicResult::None)
        }
    }

    /// Handle `a=f` (animation frame). As kitty does, the data is a rectangle
    /// for a frame of an existing image: `r=N` edits frame N in place (frame 1 is the image
    /// itself), no `r=` appends a frame. Placements keep their place and size and the cursor
    /// stays; they show the edited pixels when it is the image's current frame.
    pub(super) fn apply_frame_command(
        &self,
        store: &mut GraphicsStore,
    ) -> Result<KittyGraphicResult, GraphicsError> {
        let raw_data = self.get_data()?;
        if raw_data.is_empty() {
            return Err(GraphicsError::KittyError("No frame data".to_string()));
        }

        let image_id = self
            .image_id
            .ok_or_else(|| GraphicsError::KittyError("Frame requires image ID".to_string()))?;

        let (width, height, pixels) = self.decode_payload(
            raw_data,
            "Shared memory not supported for frames",
            store.shared_budget().as_deref(),
        )?;

        store.edit_kitty_frame(
            image_id,
            FrameEdit {
                frame: self.frame_number,
                base: self.base_frame,
                x: self.source_x.unwrap_or(0) as usize,
                y: self.source_y.unwrap_or(0) as usize,
                width,
                height,
                pixels,
                // RGB data is opaque: blending it over the frame replaces the pixels.
                replace: self.frame_composition == Some(CompositionMode::Overwrite)
                    || self.format == KittyFormat::Rgb,
                background: self.background_color.unwrap_or(0),
                gap_ms: self.frame_gap_ms,
            },
        )?;
        Ok(KittyGraphicResult::None)
    }

    /// Handle `a=a` (animation control): update loop count and/or playback
    /// state for an existing animated image.
    pub(super) fn apply_animation_control(
        &self,
        store: &mut GraphicsStore,
    ) -> Result<KittyGraphicResult, GraphicsError> {
        // Control animation playback
        let image_id = self.image_id.ok_or_else(|| {
            GraphicsError::KittyError("Animation control requires image ID".to_string())
        })?;
        // An id-naming command on a missing image is a missing-id error
        // (ENOENT in the reply), like a=p on an untransmitted image.
        if store.get_kitty_image(image_id).is_none()
            && !store.all_animations().contains_key(&image_id)
        {
            return Err(GraphicsError::KittyNotFound(format!(
                "Image {} not found",
                image_id
            )));
        }

        // Handle num_plays (v= parameter) for setting loop count
        // Per Kitty spec: v=0 ignored, v=1 infinite, v=N means play N times total
        // We store loop_count as (N-1) so animation stops after (N-1) additional loops
        if let Some(num_plays) = self.num_plays {
            if num_plays > 0 {
                let loop_count = if num_plays == 1 {
                    0 // v=1 means infinite looping
                } else {
                    num_plays - 1 // Store N-1 to get N total plays
                };
                debug_info!(
                    "KITTY",
                    "Setting loop count for image_id={}: num_plays={}, loop_count={}",
                    image_id,
                    num_plays,
                    loop_count
                );
                store.set_animation_loops(image_id, loop_count);
            }
        }

        // `r=` with `z=` sets that frame's gap, `c=` shows a frame. z= is
        // signed per the spec: 0 is ignored, negative makes the frame
        // gapless (a 0 ms gap), positive sets the gap in ms.
        if let (Some(number), Some(gap)) = (self.frame_number, self.frame_gap_ms) {
            if gap != 0 {
                store.set_kitty_frame_gap(image_id, number, gap.max(0) as u32);
            }
        }
        if let Some(number) = self.current_frame.filter(|number| *number > 0) {
            store.set_kitty_current_frame(image_id, number);
        }

        // Handle state control (s= parameter)
        if let Some(control) = self.animation_control {
            debug_info!(
                "KITTY",
                "Applying animation control: image_id={}, control={:?}",
                image_id,
                control
            );
            store.control_animation(image_id, control);
        } else {
            debug_log!(
                "KITTY",
                "Animation control command received but no control parsed (image_id={})",
                image_id
            );
        }

        Ok(KittyGraphicResult::None)
    }
}
