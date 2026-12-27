//! Running totals of the pixel bytes a [`super::GraphicsStore`] retains, so
//! that adding an image does not recount all of them.

use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

/// A container the ledger counts buffers of. Any ordinary mutable access
/// marks it stale, so the ledger is rebuilt before it is next read; only
/// code that records its own changes uses [`Tracked::recorded`].
#[derive(Debug, Default)]
pub(super) struct Tracked<T> {
    inner: T,
    pub(super) stale: bool,
    /// Set with `stale` and by [`Tracked::recorded`]: an element may have
    /// been added, removed or reordered, so indices into it are void.
    pub(super) reshaped: bool,
}

impl<T> Tracked<T> {
    /// Mutable access for a change the caller enters in the ledger itself, or
    /// one that leaves the buffers alone. Settle the ledger first.
    pub(super) fn recorded(&mut self) -> &mut T {
        self.reshaped = true;
        &mut self.inner
    }

    /// [`Tracked::recorded`] for a change that keeps every element in its
    /// place and leaves its buffers and names alone. A caller that removes
    /// elements through it sets `reshaped` itself.
    pub(super) fn moved(&mut self) -> &mut T {
        &mut self.inner
    }
}

impl<T> Deref for Tracked<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.inner
    }
}

impl<T> DerefMut for Tracked<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.stale = true;
        self.reshaped = true;
        &mut self.inner
    }
}

/// Who holds a buffer.
#[derive(Debug, Default, Clone, Copy)]
struct Holders {
    bytes: usize,
    /// Visible and scrollback placements
    placed: usize,
    /// Shared kitty images and animation frames
    kept: usize,
}

/// Each distinct buffer once, however many hold it.
#[derive(Debug, Default)]
pub(super) struct PixelLedger {
    buffers: HashMap<usize, Holders>,
    total: usize,
    placed: usize,
}

impl PixelLedger {
    /// Bytes of every buffer held.
    pub(super) fn total(&self) -> usize {
        self.total
    }

    /// Bytes of the buffers placements hold.
    pub(super) fn placed(&self) -> usize {
        self.placed
    }

    pub(super) fn clear(&mut self) {
        self.buffers.clear();
        self.total = 0;
        self.placed = 0;
    }

    pub(super) fn place(&mut self, pixels: &Arc<Vec<u8>>) {
        let holders = self.hold(pixels);
        holders.placed += 1;
        if holders.placed == 1 {
            self.placed = self.placed.saturating_add(pixels.len());
        }
    }

    pub(super) fn unplace(&mut self, pixels: &Arc<Vec<u8>>) {
        let Some(holders) = self.buffers.get_mut(&key(pixels)) else {
            return;
        };
        holders.placed = holders.placed.saturating_sub(1);
        if holders.placed == 0 {
            self.placed = self.placed.saturating_sub(holders.bytes);
        }
        self.forget_if_unheld(pixels);
    }

    pub(super) fn keep(&mut self, pixels: &Arc<Vec<u8>>) {
        self.hold(pixels).kept += 1;
    }

    pub(super) fn release(&mut self, pixels: &Arc<Vec<u8>>) {
        let Some(holders) = self.buffers.get_mut(&key(pixels)) else {
            return;
        };
        holders.kept = holders.kept.saturating_sub(1);
        self.forget_if_unheld(pixels);
    }

    fn hold(&mut self, pixels: &Arc<Vec<u8>>) -> &mut Holders {
        let total = &mut self.total;
        self.buffers.entry(key(pixels)).or_insert_with(|| {
            *total = total.saturating_add(pixels.len());
            Holders {
                bytes: pixels.len(),
                ..Holders::default()
            }
        })
    }

    fn forget_if_unheld(&mut self, pixels: &Arc<Vec<u8>>) {
        let key = key(pixels);
        if let Some(holders) = self.buffers.get(&key) {
            if holders.placed == 0 && holders.kept == 0 {
                self.total = self.total.saturating_sub(holders.bytes);
                self.buffers.remove(&key);
            }
        }
    }
}

fn key(pixels: &Arc<Vec<u8>>) -> usize {
    Arc::as_ptr(pixels) as usize
}
