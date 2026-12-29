//! Kitty animation frames as the protocol defines them.
//!
//! Frame 1 is the image itself (the root frame `a=t`/`a=T` transmitted). `a=f` with `r=N`
//! edits frame N in place, without one, it appends a frame; either way the data is a rectangle
//! composed onto the frame at `x`,`y`, and placements keep their place and size. Placements
//! show the image's current frame (`a=a,c=N`).
//!
//! Reference: <https://sw.kovidgoyal.net/kitty/graphics-protocol/#animation>

use std::sync::Arc;

use super::{
    spend_decode_allowance, Animation, AnimationFrame, GraphicsError, GraphicsStore,
    MAX_ANIMATION_FRAMES,
};

/// One `a=f` command: a rectangle of RGBA pixels for a frame of an image.
#[derive(Debug)]
pub(crate) struct FrameEdit {
    /// The frame to edit (`r=`), 1-based; `None` appends a frame.
    pub frame: Option<u32>,
    /// The frame a new frame starts from (`c=`), 1-based.
    pub base: Option<u32>,
    /// Where the rectangle goes in the frame (`x=`, `y=`), in pixels.
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
    /// RGBA, `width * height * 4` bytes.
    pub pixels: Vec<u8>,
    /// Replace the frame's pixels instead of blending over them (`X=1`, or opaque data).
    pub replace: bool,
    /// A new frame's color without a base frame (`Y=`, 32-bit RGBA).
    pub background: u32,
    /// The frame's gap in milliseconds (`z=`). Signed per the spec: a
    /// positive value sets the gap, zero is ignored (as if `z` were
    /// unspecified), and a negative value makes the frame gapless (0 ms).
    pub gap_ms: Option<i32>,
}

impl GraphicsStore {
    /// Apply an `a=f` command to a stored kitty image. The image must exist, and an edited
    /// frame too.
    pub(crate) fn edit_kitty_frame(
        &mut self,
        image_id: u32,
        edit: FrameEdit,
    ) -> Result<(), GraphicsError> {
        let (width, height, root) = self
            .shared_images
            .get(&image_id)
            .cloned()
            .ok_or_else(|| GraphicsError::KittyNotFound("Image not found".to_string()))?;
        let count = self.kitty_frame_count(image_id);
        // The spec's control-data default for r= is 0, meaning "a new frame
        // is created", so r=0 behaves as if it were absent.
        let number = match edit.frame {
            Some(0) | None => count + 1,
            Some(number) if number <= count => number,
            Some(number) => {
                return Err(GraphicsError::KittyNotFound(format!(
                    "Frame {number} does not exist"
                )))
            }
        };
        let appends = number > count;
        let whole = edit.x == 0 && edit.y == 0 && edit.width == width && edit.height == height;
        let replaces_frame = whole && edit.replace;
        // An explicit c= that references no existing frame is an error
        // (kitty replies EINVAL — its ENOENTs are reserved for missing
        // image ids and a=c compose frames); without c= a new frame
        // starts from the background-color canvas.
        let base = edit.base.filter(|base| *base >= 1 && *base <= count);
        if appends && !replaces_frame && base.is_none() && edit.base.is_some() {
            return Err(GraphicsError::KittyError(format!(
                "Base frame {:?} does not exist",
                edit.base
            )));
        }
        // A new frame the store would refuse is refused before it is built.
        if appends && !self.admits_new_frame(image_id, width * height * 4) {
            return Err(GraphicsError::KittyParent(
                "ENOSPC",
                "no room for another frame".into(),
            ));
        }

        // The pixels the image shows after the edit, when it is the current frame.
        let pixels = if replaces_frame {
            Some(Arc::new(edit.pixels))
        } else if appends {
            spend_decode_allowance(self.shared_budget().as_deref(), width * height)?;
            let mut canvas =
                match base.and_then(|base| self.kitty_frame_pixels(image_id, base, &root)) {
                    Some(pixels) => pixels.as_ref().clone(),
                    None => edit.background.to_be_bytes().repeat(width * height),
                };
            compose(&mut canvas, width, height, &edit);
            Some(Arc::new(canvas))
        } else {
            drop(root);
            self.compose_in_place(image_id, number, width, height, &edit)?;
            None
        };

        if let Some(pixels) = &pixels {
            if number == 1 {
                self.settle_ledger();
                self.ledger.keep(pixels);
                let images = self.shared_images.recorded();
                if let Some((_, _, old)) = images.insert(image_id, (width, height, pixels.clone()))
                {
                    self.ledger.release(&old);
                }
                if let Some(frame) = self
                    .animations
                    .recorded()
                    .get_mut(&image_id)
                    .and_then(|animation| animation.frames.get_mut(&1))
                {
                    self.ledger.keep(pixels);
                    self.ledger.release(&frame.pixels);
                    frame.pixels = pixels.clone();
                }
                self.resync_kitty_entry(image_id);
                self.sync_shared_budget();
            } else {
                self.ensure_kitty_animation(image_id, 40);
                let mut frame = AnimationFrame::new_shared(number, pixels.clone(), width, height);
                // An edit of the whole frame keeps its gap.
                if let Some(old) = self
                    .animations
                    .get(&image_id)
                    .and_then(|animation| animation.frames.get(&number))
                {
                    (frame.delay_ms, frame.gapless) = (old.delay_ms, old.gapless);
                }
                self.add_animation_frame(image_id, frame);
            }
        }
        if let Some(gap) = edit.gap_ms.filter(|gap| *gap != 0) {
            self.set_kitty_frame_gap(image_id, number, gap);
        }
        let current = self
            .animations
            .get(&image_id)
            .map_or(1, |animation| animation.current_frame);
        if current == number {
            let shown = pixels.or_else(|| {
                let (_, _, root) = self.shared_images.get(&image_id)?;
                self.kitty_frame_pixels(image_id, number, root)
            });
            if let Some(shown) = shown {
                self.show_kitty_pixels(image_id, &shown);
            }
        }
        Ok(())
    }

    /// Whether the frame cap and the store budget leave room for one more frame of
    /// `bytes`, making the room. A refusal counts as a drop.
    fn admits_new_frame(&mut self, image_id: u32, bytes: usize) -> bool {
        let full = self
            .animations
            .get(&image_id)
            .is_some_and(|animation| animation.frames.len() >= MAX_ANIMATION_FRAMES);
        if !full && self.make_kitty_room(image_id, bytes) {
            return true;
        }
        self.sync_shared_budget();
        self.dropped_count += 1;
        false
    }

    /// Compose an edit onto an existing frame's own buffer. Its holders in the store
    /// (the image, the frame and the live placements) let go of it for the write, so
    /// the canvas is copied only for a scrollback copy or a snapshot outside the
    /// store, which keep the old pixels. Only the former is charged: a renderer that
    /// holds a snapshot must not get a normal small-delta animation refused.
    fn compose_in_place(
        &mut self,
        image_id: u32,
        number: u32,
        width: usize,
        height: usize,
        edit: &FrameEdit,
    ) -> Result<(), GraphicsError> {
        let Some(mut buffer) = self
            .shared_images
            .get(&image_id)
            .and_then(|(_, _, root)| self.kitty_frame_pixels(image_id, number, root))
        else {
            return Ok(());
        };
        if self
            .scrollback
            .iter()
            .any(|graphic| Arc::ptr_eq(&graphic.pixels, &buffer))
        {
            spend_decode_allowance(self.shared_budget().as_deref(), width * height)?;
        }

        self.settle_ledger();
        let empty = Arc::new(Vec::new());
        let ledger = &mut self.ledger;
        let mut placed = Vec::new();
        for (index, graphic) in self.placements.recorded().iter_mut().enumerate() {
            if Arc::ptr_eq(&graphic.pixels, &buffer) {
                ledger.unplace(&graphic.pixels);
                graphic.pixels = empty.clone();
                placed.push(index);
            }
        }
        let mut is_image = false;
        if let Some((_, _, pixels)) = self.shared_images.recorded().get_mut(&image_id) {
            if Arc::ptr_eq(pixels, &buffer) {
                ledger.release(pixels);
                *pixels = empty.clone();
                is_image = true;
            }
        }
        let mut is_frame = false;
        if let Some(frame) = self
            .animations
            .recorded()
            .get_mut(&image_id)
            .and_then(|animation| animation.frames.get_mut(&number))
        {
            if Arc::ptr_eq(&frame.pixels, &buffer) {
                ledger.release(&frame.pixels);
                frame.pixels = empty.clone();
                is_frame = true;
            }
        }

        compose(
            Arc::make_mut(&mut buffer).as_mut_slice(),
            width,
            height,
            edit,
        );

        for index in placed {
            ledger.place(&buffer);
            self.placements.recorded()[index].pixels = buffer.clone();
        }
        if is_image {
            if let Some((_, _, pixels)) = self.shared_images.recorded().get_mut(&image_id) {
                ledger.keep(&buffer);
                *pixels = buffer.clone();
            }
        }
        if is_frame {
            if let Some(frame) = self
                .animations
                .recorded()
                .get_mut(&image_id)
                .and_then(|animation| animation.frames.get_mut(&number))
            {
                ledger.keep(&buffer);
                frame.pixels = buffer;
            }
        }
        self.sync_shared_budget();
        Ok(())
    }

    /// `a=a,c=N`: placements of the image show frame N.
    pub(crate) fn set_kitty_current_frame(&mut self, image_id: u32, number: u32) {
        let Some((_, _, root)) = self.shared_images.get(&image_id).cloned() else {
            return;
        };
        let Some(animation) = self.animations.recorded().get_mut(&image_id) else {
            // Without an animation the root frame is the only one, and it shows.
            return;
        };
        if !animation.frames.contains_key(&number) {
            return;
        }
        animation.current_frame = number;
        if animation.frame_start_time.is_some() {
            animation.frame_start_time = Some(std::time::Instant::now());
        }
        if let Some(pixels) = self.kitty_frame_pixels(image_id, number, &root) {
            self.show_kitty_pixels(image_id, &pixels);
        }
    }

    /// `a=a,r=N,z=G` (or `z` on `a=f`): frame N lasts G milliseconds, and a
    /// negative G makes it gapless. Callers drop G = 0, which means nothing.
    /// The spec-mandated flow sets the root frame's gap with
    /// `a=a,r=1,z=G` right after transmission, before any `a=f` append —
    /// when no animation entry exists yet, it is created here (root frame
    /// sharing the image's buffer, already budget-counted) so the gap is
    /// not silently dropped.
    ///
    /// A frame number that has not been appended yet is silently ignored —
    /// kitty does the same in its animation-control handler (its ENOENT
    /// replies there are for missing image ids and `a=c` compose frames,
    /// not the `a=a` gap target).
    pub(crate) fn set_kitty_frame_gap(&mut self, image_id: u32, number: u32, gap: i32) {
        self.ensure_kitty_animation(image_id, gap.max(40) as u32);
        if let Some(frame) = self
            .animations
            .recorded()
            .get_mut(&image_id)
            .and_then(|animation| animation.frames.get_mut(&number))
        {
            frame.delay_ms = gap.max(0) as u32;
            frame.gapless = gap < 0;
        }
    }

    /// Give a stored image its animation, holding the root frame, if it has
    /// none: gaps, the loop count and the playback state belong to the image
    /// and may arrive before the second frame does.
    pub(crate) fn ensure_kitty_animation(&mut self, image_id: u32, default_delay_ms: u32) {
        if self.animations.contains_key(&image_id) {
            return;
        }
        let Some((width, height, root)) = self.shared_images.get(&image_id).cloned() else {
            return;
        };
        let mut animation = Animation::new(image_id, default_delay_ms);
        self.settle_ledger();
        self.ledger.keep(&root);
        animation.add_frame(AnimationFrame::new_shared(1, root, width, height));
        self.animations.recorded().insert(image_id, animation);
    }

    /// The stored image as its placements show it: the current frame of its
    /// animation, else the root frame.
    pub(crate) fn shown_kitty_image(&self, image_id: u32) -> Option<(usize, usize, Arc<Vec<u8>>)> {
        let (width, height, root) = self.shared_images.get(&image_id)?;
        let current = self
            .animations
            .get(&image_id)
            .map_or(1, |animation| animation.current_frame);
        let pixels = self
            .kitty_frame_pixels(image_id, current, root)
            .unwrap_or_else(|| root.clone());
        Some((*width, *height, pixels))
    }

    /// Frames of a stored image, the root frame included.
    fn kitty_frame_count(&self, image_id: u32) -> u32 {
        let extra = self.animations.get(&image_id).map_or(0, |animation| {
            animation
                .frames
                .keys()
                .filter(|number| **number > 1)
                .count()
        });
        1 + extra as u32
    }

    fn kitty_frame_pixels(
        &self,
        image_id: u32,
        number: u32,
        root: &Arc<Vec<u8>>,
    ) -> Option<Arc<Vec<u8>>> {
        if number == 1 {
            return Some(root.clone());
        }
        self.animations
            .get(&image_id)?
            .frames
            .get(&number)
            .map(|frame| frame.pixels.clone())
    }

    /// Live placements of the image show `pixels`. Scrollback copies are
    /// deliberately left alone: kitty's model freezes history, so a copy
    /// already scrolled off-screen keeps the frame it showed at scroll
    /// time even when the image is edited or switches frames later (the
    /// animation tick path always behaved this way; the scrollback
    /// rewrite here was the divergence).
    pub(super) fn show_kitty_pixels(&mut self, image_id: u32, pixels: &Arc<Vec<u8>>) {
        self.settle_ledger();
        for graphic in self.placements.recorded() {
            if graphic.kitty_image_id == Some(image_id) && !graphic.is_virtual {
                self.ledger.unplace(&graphic.pixels);
                graphic.pixels = pixels.clone();
                self.ledger.place(pixels);
            }
        }
        self.sync_shared_budget();
    }
}

/// Put the edit's rectangle onto a `width`×`height` RGBA canvas, cut at its edges: copied
/// when the edit replaces, blended over the canvas ("source over") otherwise.
fn compose(canvas: &mut [u8], width: usize, height: usize, edit: &FrameEdit) {
    if edit.x >= width || edit.y >= height {
        return;
    }
    let columns = edit.width.min(width - edit.x);
    let rows = edit.height.min(height - edit.y);
    for row in 0..rows {
        let from = row * edit.width * 4;
        let source = &edit.pixels[from..from + columns * 4];
        let to = ((edit.y + row) * width + edit.x) * 4;
        let target = &mut canvas[to..to + columns * 4];
        if edit.replace {
            target.copy_from_slice(source);
            continue;
        }
        for (dst, src) in target
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(source.as_chunks::<4>().0)
        {
            blend(dst, src);
        }
    }
}

/// `src` over `dst`, straight (not premultiplied) alpha.
fn blend(dst: &mut [u8; 4], src: &[u8; 4]) {
    let src_alpha = src[3] as u32;
    if src_alpha == 255 {
        dst.copy_from_slice(src);
        return;
    }
    if src_alpha == 0 {
        return;
    }
    let dst_alpha = dst[3] as u32;
    // out_a = sa + da * (1 - sa), in 0..=255 * 255.
    let out_alpha = src_alpha * 255 + dst_alpha * (255 - src_alpha);
    if out_alpha == 0 {
        dst.copy_from_slice(&[0, 0, 0, 0]);
        return;
    }
    for channel in 0..3 {
        let value = (src[channel] as u32 * src_alpha * 255
            + dst[channel] as u32 * dst_alpha * (255 - src_alpha))
            / out_alpha;
        dst[channel] = value as u8;
    }
    dst[3] = (out_alpha / 255) as u8;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(x: usize, y: usize, width: usize, height: usize, pixels: Vec<u8>) -> FrameEdit {
        FrameEdit {
            frame: Some(1),
            base: None,
            x,
            y,
            width,
            height,
            pixels,
            replace: true,
            background: 0,
            gap_ms: None,
        }
    }

    #[test]
    fn a_rectangle_lands_at_its_offset_and_is_cut_at_the_frame_edge() {
        // 3×2 canvas of zeros; a 2×2 rectangle at (2, 1) keeps only its top-left pixel.
        let mut canvas = vec![0u8; 3 * 2 * 4];
        let pixels: Vec<u8> = (1..=16).collect();
        compose(&mut canvas, 3, 2, &edit(2, 1, 2, 2, pixels));
        let mut expected = vec![0u8; 24];
        expected[20..24].copy_from_slice(&[1, 2, 3, 4]);
        assert_eq!(canvas, expected);
    }

    #[test]
    fn a_rectangle_past_the_frame_changes_nothing() {
        let mut canvas = vec![7u8; 2 * 2 * 4];
        compose(&mut canvas, 2, 2, &edit(2, 0, 1, 1, vec![1, 2, 3, 4]));
        assert_eq!(canvas, vec![7u8; 16]);
    }

    #[test]
    fn blending_mixes_by_alpha_and_replacing_copies() {
        let mut dst = [0, 0, 200, 255];
        blend(&mut dst, &[200, 0, 0, 128]);
        assert_eq!(dst, [100, 0, 99, 255]);

        let mut dst = [10, 20, 30, 255];
        blend(&mut dst, &[1, 2, 3, 0]);
        assert_eq!(
            dst,
            [10, 20, 30, 255],
            "a transparent pixel leaves the frame"
        );

        let mut canvas = vec![9u8; 4];
        let mut replace = edit(0, 0, 1, 1, vec![1, 2, 3, 0]);
        compose(&mut canvas, 1, 1, &replace);
        assert_eq!(
            canvas,
            vec![1, 2, 3, 0],
            "X=1 copies even transparent pixels"
        );
        replace.replace = false;
        let mut canvas = vec![9u8; 4];
        compose(&mut canvas, 1, 1, &replace);
        assert_eq!(canvas, vec![9u8; 4]);
    }
}
