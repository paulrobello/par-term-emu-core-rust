//! Animation support for Kitty graphics protocol
//!
//! This module handles animation frames and playback control for
//! the Kitty graphics protocol.
//!
//! Reference: <https://sw.kovidgoyal.net/kitty/graphics-protocol/#animation>

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Maximum number of frames one kitty animation retains (SEC-001).
///
/// A frame with a new frame number past the cap is dropped; an existing
/// frame number is still replaced.
/// cap: Frames retained per kitty animation from escape payloads.
pub const MAX_ANIMATION_FRAMES: usize = 1024;

/// Animation frame data
#[derive(Debug, Clone)]
pub struct AnimationFrame {
    /// Frame number (1-indexed)
    pub frame_number: u32,
    /// Frame pixel data (RGBA)
    pub pixels: Arc<Vec<u8>>,
    /// Frame width in pixels
    pub width: usize,
    /// Frame height in pixels
    pub height: usize,
    /// Frame delay in milliseconds (0 = use animation default)
    pub delay_ms: u32,
    /// Never displayed by playback (a negative `z=`); `delay_ms` is 0.
    pub gapless: bool,
    /// Gap before this frame (left offset in pixels)
    pub x_offset: u32,
    /// Gap before this frame (top offset in pixels)
    pub y_offset: u32,
    /// Composition mode
    pub composition: CompositionMode,
}

impl AnimationFrame {
    /// Create a new animation frame
    pub fn new(frame_number: u32, pixels: Vec<u8>, width: usize, height: usize) -> Self {
        Self {
            frame_number,
            pixels: Arc::new(pixels),
            width,
            height,
            delay_ms: 0,
            gapless: false,
            x_offset: 0,
            y_offset: 0,
            composition: CompositionMode::default(),
        }
    }

    /// A frame over a buffer that is already shared (an image's root frame), so
    /// it is retained once.
    pub fn new_shared(
        frame_number: u32,
        pixels: Arc<Vec<u8>>,
        width: usize,
        height: usize,
    ) -> Self {
        Self {
            frame_number,
            pixels,
            width,
            height,
            delay_ms: 0,
            gapless: false,
            x_offset: 0,
            y_offset: 0,
            composition: CompositionMode::default(),
        }
    }

    /// Set frame delay
    pub fn with_delay(mut self, delay_ms: u32) -> Self {
        self.delay_ms = delay_ms;
        self
    }

    /// Set frame offset
    pub fn with_offset(mut self, x: u32, y: u32) -> Self {
        self.x_offset = x;
        self.y_offset = y;
        self
    }

    /// Set composition mode
    pub fn with_composition(mut self, mode: CompositionMode) -> Self {
        self.composition = mode;
        self
    }
}

/// Frame composition mode
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CompositionMode {
    /// Alpha blend with previous frame
    #[default]
    AlphaBlend,
    /// Overwrite previous frame
    Overwrite,
}

impl CompositionMode {
    /// Parse composition mode from Kitty protocol value
    pub fn from_char(c: char) -> Option<Self> {
        match c {
            '0' => Some(CompositionMode::AlphaBlend),
            '1' => Some(CompositionMode::Overwrite),
            _ => None,
        }
    }
}

/// Animation state
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AnimationState {
    /// Animation is stopped (default)
    #[default]
    Stopped,
    /// Animation is playing
    Playing,
    /// Animation is paused
    Paused,
}

/// Animation playback control (per Kitty graphics protocol spec)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AnimationControl {
    /// Stop the animation (s=1)
    Stop,
    /// Loading mode - play, and wait at the last frame for more (s=2)
    LoadingMode,
    /// Enable normal looping after reaching final frame (s=3)
    EnableLooping,
}

impl AnimationControl {
    /// Parse animation control from Kitty protocol s= value
    /// According to spec:
    /// - s=1: stop animation
    /// - s=2: loading mode (run, wait at the last frame for more, don't loop)
    /// - s=3: enable looping
    pub fn from_value(value: &str) -> Option<Self> {
        match value {
            "1" => Some(AnimationControl::Stop),
            "2" => Some(AnimationControl::LoadingMode),
            "3" => Some(AnimationControl::EnableLooping),
            _ => None,
        }
    }
}

/// Animation data for an image
#[derive(Debug, Clone)]
pub struct Animation {
    /// Image ID this animation belongs to
    pub image_id: u32,
    /// All frames indexed by frame number
    pub frames: HashMap<u32, AnimationFrame>,
    /// Default frame delay in milliseconds
    pub default_delay_ms: u32,
    /// Current playback state
    pub state: AnimationState,
    /// Current frame number (1-indexed)
    pub current_frame: u32,
    /// Number of loops (0 = infinite)
    pub loop_count: u32,
    /// Loops completed
    pub loops_completed: u32,
    /// Loading mode (s=2): playback waits at the last frame instead of
    /// wrapping to the first.
    pub loading: bool,
    /// Time when current frame started (for timing)
    pub frame_start_time: Option<std::time::Instant>,
}

impl Animation {
    /// Create a new animation for an image
    pub fn new(image_id: u32, default_delay_ms: u32) -> Self {
        Self {
            image_id,
            frames: HashMap::new(),
            default_delay_ms,
            state: AnimationState::Stopped,
            current_frame: 1,
            loop_count: 0,
            loops_completed: 0,
            loading: false,
            frame_start_time: None,
        }
    }

    /// Add a frame to the animation
    ///
    /// A new frame number is dropped once the animation holds
    /// [`MAX_ANIMATION_FRAMES`]; an existing frame number is replaced.
    pub fn add_frame(&mut self, frame: AnimationFrame) {
        let frame_num = frame.frame_number;
        if self.frames.len() >= MAX_ANIMATION_FRAMES && !self.frames.contains_key(&frame_num) {
            debug_info!(
                "ANIMATION",
                "Dropped frame {} for image_id={}: {} frame cap reached",
                frame_num,
                self.image_id,
                MAX_ANIMATION_FRAMES
            );
            return;
        }
        debug_info!(
            "ANIMATION",
            "Adding frame {} to image_id={} (delay={}ms, size={}x{})",
            frame_num,
            self.image_id,
            frame.delay_ms,
            frame.width,
            frame.height
        );
        self.frames.insert(frame.frame_number, frame);
        debug_info!(
            "ANIMATION",
            "Frame {} added. Total frames in animation: {}",
            frame_num,
            self.frames.len()
        );
    }

    /// Get a frame by number
    pub fn get_frame(&self, frame_number: u32) -> Option<&AnimationFrame> {
        self.frames.get(&frame_number)
    }

    /// Get the current frame
    pub fn current_frame(&self) -> Option<&AnimationFrame> {
        self.frames.get(&self.current_frame)
    }

    /// Get total number of frames
    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    /// Start or resume animation
    pub fn play(&mut self) {
        if self.state != AnimationState::Playing {
            self.state = AnimationState::Playing;
            if self.frame_start_time.is_none() {
                self.frame_start_time = Some(std::time::Instant::now());
            }
        }
    }

    /// Pause animation
    pub fn pause(&mut self) {
        self.state = AnimationState::Paused;
    }

    /// Stop the animation and reset the loop counter. The current frame
    /// stays, as it is what the placements show.
    pub fn stop(&mut self) {
        self.state = AnimationState::Stopped;
        self.loops_completed = 0;
        self.loading = false;
        self.frame_start_time = None;
    }

    /// Set loop count (0 = infinite)
    pub fn set_loops(&mut self, count: u32) {
        self.loop_count = count;
    }

    /// Update animation state and advance frame if needed
    ///
    /// Returns true if the frame changed
    pub fn update(&mut self) -> bool {
        // One frame has nothing to advance to, and must not use up the loops.
        if self.frames.len() < 2 {
            return false;
        }

        if self.state != AnimationState::Playing {
            debug_trace!(
                "ANIMATION",
                "image_id={} update: not playing (state={:?})",
                self.image_id,
                self.state
            );
            return false;
        }

        let current_frame = match self.current_frame() {
            Some(f) => f,
            None => {
                debug_log!(
                    "ANIMATION",
                    "image_id={} update: no current frame (frame={})",
                    self.image_id,
                    self.current_frame
                );
                return false;
            }
        };

        // A gapless frame is current only when nothing has advanced past it
        // yet, so it is left at once.
        let gapless = current_frame.gapless;
        let frame_delay = if gapless {
            0
        } else if current_frame.delay_ms > 0 {
            current_frame.delay_ms
        } else {
            self.default_delay_ms
        };

        if frame_delay == 0 && !gapless {
            debug_log!(
                "ANIMATION",
                "image_id={} update: no frame delay",
                self.image_id
            );
            return false; // No animation timing
        }

        let frame_start = match self.frame_start_time {
            Some(t) => t,
            None => {
                debug_log!(
                    "ANIMATION",
                    "image_id={} update: no frame start time",
                    self.image_id
                );
                return false;
            }
        };

        let elapsed = frame_start.elapsed();
        if elapsed < Duration::from_millis(frame_delay as u64) {
            debug_trace!(
                "ANIMATION",
                "image_id={} update: not ready (elapsed={:?}, delay={}ms)",
                self.image_id,
                elapsed,
                frame_delay
            );
            return false; // Not time to advance yet
        }

        // Advance to the next frame with a gap, looking at each frame once
        let old_frame = self.current_frame;
        let count = self.frames.len() as u32;
        let mut next = old_frame;
        let mut loops = self.loops_completed;
        let mut found = false;
        for _ in 0..count {
            next += 1;

            // Check if we've completed all frames
            if next > count {
                // Stay here, so a frame added later is the next one shown.
                if self.loading {
                    return false;
                }
                next = 1;
                loops += 1;

                // Check if we should stop looping
                // loop_count is set to (num_plays - 1), so we stop after (num_plays - 1) additional loops
                // which gives us num_plays total plays
                if self.loop_count > 0 && loops > self.loop_count {
                    debug_info!(
                        "ANIMATION",
                        "image_id={} completed all loops, stopping",
                        self.image_id
                    );
                    self.stop();
                    return false;
                }
            }
            if self.frames.get(&next).is_some_and(|frame| !frame.gapless) {
                found = true;
                break;
            }
        }
        if !found {
            return false; // Every frame is gapless
        }
        self.current_frame = next;
        self.loops_completed = loops;

        debug_info!(
            "ANIMATION",
            "image_id={} advanced frame {} -> {} (delay={}ms, elapsed={:?}ms)",
            self.image_id,
            old_frame,
            self.current_frame,
            frame_delay,
            elapsed.as_millis()
        );
        self.frame_start_time = Some(std::time::Instant::now());
        next != old_frame
    }

    /// Apply animation control command
    /// Per Kitty spec:
    /// - Stop: stops animation and resets loop counter
    /// - LoadingMode: starts/resumes playback that waits at the last frame
    ///   for more frames and doesn't loop
    /// - EnableLooping: starts/resumes normal looping playback
    pub fn apply_control(&mut self, control: AnimationControl) {
        debug_info!(
            "ANIMATION",
            "Applying control to image_id={}: {:?} (current state={:?}, frame={}/{})",
            self.image_id,
            control,
            self.state,
            self.current_frame,
            self.frame_count()
        );
        match control {
            AnimationControl::Stop => {
                // Stop animation and reset loop counter
                self.stop();
                self.loops_completed = 0;
            }
            AnimationControl::LoadingMode => {
                self.loading = true;
                self.play();
            }
            AnimationControl::EnableLooping => {
                // Start/resume normal looping playback
                self.loading = false;
                self.play();
            }
        }
        debug_info!(
            "ANIMATION",
            "After control: image_id={} state={:?}, frame={}/{}",
            self.image_id,
            self.state,
            self.current_frame,
            self.frame_count()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_composition_mode() {
        assert_eq!(
            CompositionMode::from_char('0'),
            Some(CompositionMode::AlphaBlend)
        );
        assert_eq!(
            CompositionMode::from_char('1'),
            Some(CompositionMode::Overwrite)
        );
        assert_eq!(CompositionMode::from_char('x'), None);
    }

    #[test]
    fn test_animation_control() {
        // Per Kitty spec: s=1 stop, s=2 loading, s=3 enable looping
        assert_eq!(
            AnimationControl::from_value("1"),
            Some(AnimationControl::Stop)
        );
        assert_eq!(
            AnimationControl::from_value("2"),
            Some(AnimationControl::LoadingMode)
        );
        assert_eq!(
            AnimationControl::from_value("3"),
            Some(AnimationControl::EnableLooping)
        );
        // Other values return None (loop counts use v= parameter now)
        assert_eq!(AnimationControl::from_value("5"), None);
    }

    #[test]
    fn test_animation_basic() {
        let mut anim = Animation::new(1, 100);
        assert_eq!(anim.state, AnimationState::Stopped);
        assert_eq!(anim.current_frame, 1);

        // Add frames
        anim.add_frame(AnimationFrame::new(1, vec![255u8; 16], 2, 2));
        anim.add_frame(AnimationFrame::new(2, vec![128u8; 16], 2, 2));
        assert_eq!(anim.frame_count(), 2);

        // Start animation
        anim.play();
        assert_eq!(anim.state, AnimationState::Playing);

        // Pause
        anim.pause();
        assert_eq!(anim.state, AnimationState::Paused);

        // Stop
        anim.stop();
        assert_eq!(anim.state, AnimationState::Stopped);
        assert_eq!(anim.current_frame, 1);
    }

    #[test]
    fn test_animation_frame_builder() {
        let frame = AnimationFrame::new(1, vec![255u8; 16], 2, 2)
            .with_delay(50)
            .with_offset(10, 20)
            .with_composition(CompositionMode::Overwrite);

        assert_eq!(frame.frame_number, 1);
        assert_eq!(frame.delay_ms, 50);
        assert_eq!(frame.x_offset, 10);
        assert_eq!(frame.y_offset, 20);
        assert_eq!(frame.composition, CompositionMode::Overwrite);
    }

    #[test]
    fn test_animation_loops() {
        let mut anim = Animation::new(1, 100);
        anim.add_frame(AnimationFrame::new(1, vec![255u8; 16], 2, 2));
        anim.add_frame(AnimationFrame::new(2, vec![128u8; 16], 2, 2));

        anim.set_loops(2);
        assert_eq!(anim.loop_count, 2);

        anim.play();
        assert_eq!(anim.state, AnimationState::Playing);
    }

    #[test]
    fn test_animation_update_returns_false_when_stopped() {
        let mut anim = Animation::new(1, 100);
        anim.add_frame(AnimationFrame::new(1, vec![0u8; 4], 1, 1));
        assert!(
            !anim.update(),
            "update on stopped animation should return false"
        );
    }

    #[test]
    fn test_animation_add_and_get_frame() {
        let mut anim = Animation::new(1, 100);
        anim.add_frame(AnimationFrame::new(3, vec![1u8, 2, 3, 4], 1, 1));
        let retrieved = anim.get_frame(3);
        assert!(retrieved.is_some(), "should be able to retrieve frame 3");
        assert_eq!(retrieved.unwrap().frame_number, 3);
    }

    #[test]
    fn test_animation_get_nonexistent_frame_returns_none() {
        let anim = Animation::new(1, 100);
        assert!(anim.get_frame(99).is_none());
    }

    #[test]
    fn test_animation_current_frame_method_returns_none_when_no_frames() {
        let anim = Animation::new(1, 100);
        assert!(
            anim.current_frame().is_none(),
            "current_frame() should return None when no frames added"
        );
    }

    #[test]
    fn test_animation_current_frame_method_returns_some_when_frame_exists() {
        let mut anim = Animation::new(1, 100);
        anim.add_frame(AnimationFrame::new(1, vec![0u8; 4], 1, 1));
        assert!(
            anim.current_frame().is_some(),
            "current_frame() should return Some when frame 1 exists"
        );
    }

    #[test]
    fn test_animation_stop_resets_loops_completed() {
        let mut anim = Animation::new(1, 100);
        anim.add_frame(AnimationFrame::new(1, vec![0u8; 4], 1, 1));
        anim.play();
        anim.loops_completed = 5;
        anim.stop();
        assert_eq!(
            anim.loops_completed, 0,
            "stop should reset loops_completed to 0"
        );
        assert!(
            anim.frame_start_time.is_none(),
            "stop should clear frame_start_time"
        );
    }

    #[test]
    fn test_animation_stop_keeps_the_current_frame() {
        let mut anim = Animation::new(1, 100);
        anim.add_frame(AnimationFrame::new(1, vec![0u8; 4], 1, 1));
        anim.add_frame(AnimationFrame::new(2, vec![0u8; 4], 1, 1));
        anim.play();
        anim.current_frame = 2;
        anim.stop();
        assert_eq!(anim.current_frame, 2, "stop leaves the shown frame current");
        assert_eq!(anim.state, AnimationState::Stopped);
    }

    #[test]
    fn test_animation_apply_control_stop_sets_stopped_state() {
        let mut anim = Animation::new(1, 100);
        anim.play();
        anim.loops_completed = 3;
        anim.apply_control(AnimationControl::Stop);
        assert_eq!(anim.state, AnimationState::Stopped);
        assert_eq!(
            anim.loops_completed, 0,
            "apply_control(Stop) should reset loops_completed"
        );
    }

    /// One update with the current frame's gap already over.
    fn tick(anim: &mut Animation) -> u32 {
        anim.frame_start_time = std::time::Instant::now().checked_sub(Duration::from_secs(1));
        anim.update();
        anim.current_frame
    }

    #[test]
    fn loading_mode_waits_at_the_last_frame_for_more() {
        let mut anim = Animation::new(1, 100);
        anim.add_frame(AnimationFrame::new(1, vec![0u8; 4], 1, 1));
        anim.add_frame(AnimationFrame::new(2, vec![0u8; 4], 1, 1));
        anim.set_loops(1);
        anim.apply_control(AnimationControl::LoadingMode);
        assert_eq!(anim.state, AnimationState::Playing);
        assert_eq!(
            [tick(&mut anim), tick(&mut anim), tick(&mut anim)],
            [2, 2, 2]
        );
        // A trailing gapless frame is not a new one to wrap over.
        let mut gapless = AnimationFrame::new(3, vec![0u8; 4], 1, 1);
        gapless.gapless = true;
        anim.add_frame(gapless);
        assert_eq!(tick(&mut anim), 2);
        anim.add_frame(AnimationFrame::new(4, vec![0u8; 4], 1, 1));
        assert_eq!(
            [tick(&mut anim), tick(&mut anim), tick(&mut anim)],
            [4, 4, 4]
        );
        assert_eq!(anim.loops_completed, 0, "waiting uses up no loop");
        anim.apply_control(AnimationControl::EnableLooping);
        assert_eq!([tick(&mut anim), tick(&mut anim)], [1, 2]);
    }

    #[test]
    fn test_animation_apply_control_enable_looping_starts_playing() {
        let mut anim = Animation::new(1, 100);
        anim.apply_control(AnimationControl::EnableLooping);
        // EnableLooping calls play(), which sets state to Playing
        assert_eq!(
            anim.state,
            AnimationState::Playing,
            "EnableLooping should start playback"
        );
    }

    #[test]
    fn test_animation_set_loops_zero_is_infinite() {
        let mut anim = Animation::new(1, 100);
        anim.set_loops(0);
        assert_eq!(anim.loop_count, 0, "loop_count 0 means infinite loops");
    }

    #[test]
    fn test_animation_frame_builder_with_delay() {
        let frame = AnimationFrame::new(1, vec![0u8; 4], 2, 2).with_delay(500);
        assert_eq!(frame.delay_ms, 500);
    }

    #[test]
    fn test_animation_frame_builder_with_offset() {
        let frame = AnimationFrame::new(1, vec![0u8; 4], 2, 2).with_offset(10, 20);
        assert_eq!(frame.x_offset, 10);
        assert_eq!(frame.y_offset, 20);
    }

    #[test]
    fn test_animation_frame_builder_with_composition_overwrite() {
        let frame =
            AnimationFrame::new(1, vec![0u8; 4], 2, 2).with_composition(CompositionMode::Overwrite);
        assert_eq!(frame.composition, CompositionMode::Overwrite);
    }

    #[test]
    fn test_animation_frame_builder_with_composition_alpha_blend() {
        let frame = AnimationFrame::new(1, vec![0u8; 4], 2, 2)
            .with_composition(CompositionMode::AlphaBlend);
        assert_eq!(frame.composition, CompositionMode::AlphaBlend);
    }

    #[test]
    fn test_animation_play_sets_frame_start_time() {
        let mut anim = Animation::new(1, 100);
        assert!(
            anim.frame_start_time.is_none(),
            "frame_start_time should be None before play"
        );
        anim.play();
        assert!(
            anim.frame_start_time.is_some(),
            "frame_start_time should be set after play"
        );
    }

    #[test]
    fn test_animation_play_does_not_reset_frame_start_time_if_already_set() {
        let mut anim = Animation::new(1, 100);
        anim.play();
        let first_time = anim.frame_start_time.unwrap();
        // Pause and re-play: frame_start_time should not be reset since it's already Some
        anim.pause();
        anim.play();
        assert_eq!(
            anim.frame_start_time.unwrap(),
            first_time,
            "play should not reset an already-set frame_start_time"
        );
    }

    #[test]
    fn test_animation_composition_mode_from_char_invalid() {
        assert_eq!(CompositionMode::from_char('2'), None);
        assert_eq!(CompositionMode::from_char('a'), None);
    }

    #[test]
    fn test_animation_control_from_value_invalid() {
        assert_eq!(AnimationControl::from_value("0"), None);
        assert_eq!(AnimationControl::from_value(""), None);
        assert_eq!(AnimationControl::from_value("99"), None);
    }
}
