//! Layout tree: a window's interior pane split structure.
//!
//! Binary split tree matching `par-term`'s own `PaneNode` shape exactly
//! (`par-term/src/pane/types/pane_node.rs`), stored per-window in place of a
//! flat pane list. Every `split-window` command creates exactly one new
//! binary division of an existing pane, so the tree never needs to construct
//! an N-way split directly — only nested binary ones. Rendering to the tmux
//! wire grammar (Task 2.2) collapses a run of same-direction sibling splits
//! into one N-ary group, mirroring the inverse of `par-term`'s
//! `rebuild_multi_split_to_binary`. See `par-mux.md` Phase 2 Decision 1.

use crate::mux::ids::PaneId;

/// Split orientation, matching `par-term`'s `SplitDirection` naming.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SplitDirection {
    /// Panes are stacked vertically (split creates top/bottom panes).
    Horizontal,
    /// Panes are side by side (split creates left/right panes).
    Vertical,
}

/// Which way a resize adjustment pushes the pane's border, matching tmux's
/// `resize-pane -L`/`-R`/`-U`/`-D` flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeDirection {
    /// `-L`: grow toward the left.
    Left,
    /// `-R`: grow toward the right.
    Right,
    /// `-U`: grow upward.
    Up,
    /// `-D`: grow downward.
    Down,
}

/// A window's interior pane structure: either a single pane, or a binary
/// split into two sub-trees with a ratio dividing them.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum LayoutTree {
    /// A leaf holding one pane.
    Pane(PaneId),
    /// A binary split. `ratio` is the fraction of the split's extent
    /// (width for `Vertical`, height for `Horizontal`) given to `first`;
    /// `second` gets the remainder.
    Split {
        /// Split orientation.
        direction: SplitDirection,
        /// Fraction (0.0–1.0) of the split's extent given to `first`.
        #[cfg_attr(feature = "serde", serde(deserialize_with = "deserialize_ratio"))]
        ratio: f32,
        /// First child (left for `Vertical`, top for `Horizontal`).
        first: Box<LayoutTree>,
        /// Second child (right for `Vertical`, bottom for `Horizontal`).
        second: Box<LayoutTree>,
    },
}

/// Absolute geometry of one node, computed by [`LayoutTree::geometry`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaneGeometry {
    /// The pane this geometry describes.
    pub pane: PaneId,
    /// Column offset from the window's left edge.
    pub x: usize,
    /// Row offset from the window's top edge.
    pub y: usize,
    /// Width in columns.
    pub width: usize,
    /// Height in rows.
    pub height: usize,
}

/// The per-pane chrome a render client paints inside every pane rect, as
/// declared on its size report (`refresh-client -C WxH -I …`): the gap
/// band per side (`pane-gaps`), the one-cell border ring (`pane-borders`),
/// the reserved scrollbar-gutter column (`scrollbar-gutter`), and the shared
/// divider line.
///
/// The daemon's division reserves it (tmux's reserve-border-lines model):
/// pane RECTS keep their full geometry — layout strings stay
/// tmux-compatible — while each pane's PTY is sized to
/// [`Self::interior_beside`]. The attach client's paint/mouse/cursor inset runs
/// through the same function, so the painted interior and the PTY grid
/// are one computation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PaneChrome {
    /// The one-cell border ring on every side.
    pub border: bool,
    /// The gap band, in cells per side.
    pub gap: u16,
    /// One right-edge column reserved for the scrollbar gutter.
    pub gutter: bool,
    /// The shared divider line: a pane with a neighbour to its right gives
    /// up its last column, one with a neighbour below its last row.
    pub divider: bool,
}

impl PaneChrome {
    /// True when nothing is reserved (the pre-declaration sizing).
    pub fn is_none(&self) -> bool {
        *self == Self::default()
    }

    /// The chrome a window reserves for several viewers: the union, so the
    /// PTY is never larger than any declaring client's painted interior.
    pub fn merge(self, other: Self) -> Self {
        Self {
            border: self.border || other.border,
            gap: self.gap.max(other.gap),
            gutter: self.gutter || other.gutter,
            divider: self.divider || other.divider,
        }
    }

    /// The content interior of a `width`×`height` pane rect:
    /// `(inset_x, inset_y, width, height)`, rect-relative. The gap band
    /// clamps so at least one cell of edge survives; the ring applies only
    /// when the gap-inset rect is larger than 2×2 (a pane too small to
    /// carry a ring keeps its full area); the gutter narrows by one column.
    /// A width can reach 0 only when the gutter eats a 1-column pane.
    pub fn interior(&self, width: u16, height: u16) -> (u16, u16, u16, u16) {
        let gap = self
            .gap
            .min(width.saturating_sub(1) / 2)
            .min(height.saturating_sub(1) / 2);
        let w = width.saturating_sub(2 * gap);
        let h = height.saturating_sub(2 * gap);
        let (ring, w, h) = if self.border && w > 2 && h > 2 {
            (1, w - 2, h - 2)
        } else {
            (0, w, h)
        };
        let w = if self.gutter { w.saturating_sub(1) } else { w };
        (gap + ring, gap + ring, w, h)
    }

    /// [`Self::interior`] of a pane that has a neighbour to its `right` or
    /// `below`: with [`Self::divider`], the line painted over that edge is
    /// not part of the content. The one rule for which pane loses a column
    /// or a row, for the daemon's PTY sizes and the client's paint alike.
    /// A line that lies in chrome another viewer declared costs nothing more.
    pub fn interior_beside(
        &self,
        width: u16,
        height: u16,
        right: bool,
        below: bool,
    ) -> (u16, u16, u16, u16) {
        let (x, y, mut w, mut h) = self.interior(width, height);
        if self.divider {
            w = w.min(width.saturating_sub(u16::from(right)));
            h = h.min(height.saturating_sub(u16::from(below)));
        }
        (x, y, w, h)
    }

    /// The PTY grid for a `width`×`height` pane rect: [`Self::interior`]'s
    /// extent, floored at 1×1 (a PTY cannot be zero-sized).
    pub fn pty_size(&self, width: u16, height: u16) -> (u16, u16) {
        self.pty_size_beside(width, height, false, false)
    }

    /// [`Self::pty_size`] by [`Self::interior_beside`].
    pub fn pty_size_beside(&self, width: u16, height: u16, right: bool, below: bool) -> (u16, u16) {
        let (_, _, w, h) = self.interior_beside(width, height, right, below);
        (w.max(1), h.max(1))
    }

    /// The wire spelling of the declaration: `border=B,gap=N,gutter=G`,
    /// then `,divider=1` when set.
    pub fn to_wire(&self) -> String {
        let divider = if self.divider { ",divider=1" } else { "" };
        format!(
            "border={},gap={},gutter={}{divider}",
            u8::from(self.border),
            self.gap,
            u8::from(self.gutter)
        )
    }

    /// Parse [`Self::to_wire`]'s spelling. Every key is optional (absent =
    /// none) and an unknown key or malformed value is an error. The gap
    /// needs no cap: [`Self::interior`] clamps it to the rect.
    pub fn parse_wire(raw: &str) -> Result<Self, String> {
        let mut chrome = Self::default();
        for part in raw.split(',') {
            let (key, value) = part
                .split_once('=')
                .ok_or_else(|| format!("chrome expects key=value, got: {part}"))?;
            let flag = |value: &str| match value {
                "0" => Ok(false),
                "1" => Ok(true),
                _ => Err(format!("chrome {key} expects 0 or 1, got: {value}")),
            };
            match key {
                "border" => chrome.border = flag(value)?,
                "gutter" => chrome.gutter = flag(value)?,
                "divider" => chrome.divider = flag(value)?,
                "gap" => {
                    chrome.gap = value
                        .parse::<u16>()
                        .map_err(|_| format!("chrome gap expects a number, got: {value}"))?;
                }
                _ => return Err(format!("unknown chrome key: {key}")),
            }
        }
        Ok(chrome)
    }
}

/// Error returned when a tree mutation targets a pane the tree does not
/// contain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoSuchLeaf(pub PaneId);

/// The outcome of an absolute extent request ([`LayoutTree::set_leaf_extent`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtentOutcome {
    /// An enclosing split's divider moved; the target's geometry changed.
    Adjusted,
    /// The target spans the axis outright — no divider of that orientation
    /// encloses it, so its extent is the window's, not the pane's to set.
    SpansAxis,
}

/// `ratio` as a split may store it: finite and within 0..=1. A non-finite
/// value has no meaning to keep, so it becomes an even split.
fn sound_ratio(ratio: f32) -> f32 {
    if ratio.is_finite() {
        ratio.clamp(0.0, 1.0)
    } else {
        0.5
    }
}

/// Repairs a saved ratio: an earlier daemon could store NaN, which JSON
/// carries as `null`.
#[cfg(feature = "serde")]
fn deserialize_ratio<'de, D: serde::Deserializer<'de>>(de: D) -> Result<f32, D::Error> {
    let ratio: Option<f32> = serde::Deserialize::deserialize(de)?;
    Ok(sound_ratio(ratio.unwrap_or(f32::NAN)))
}

/// Re-divide a split whose extent along its own axis became `extent`: the
/// child away from the moved boundary (`first` when `keep_first`) keeps
/// `keep` cells, as far as every pane on both sides still has one. An extent
/// too small for them all leaves the ratio as it was.
fn keep_far_extent(
    ratio: &mut f32,
    extent: usize,
    keep: usize,
    keep_first: bool,
    (min_first, min_second): (usize, usize),
) {
    if extent == 0 || extent < min_first + min_second {
        return;
    }
    let first = if keep_first {
        keep
    } else {
        extent.saturating_sub(keep)
    };
    *ratio = first.clamp(min_first, extent - min_second) as f32 / extent as f32;
}

/// A split's children's extents along its axis: `ratio` divides the
/// extent when the split runs along it, otherwise both children inherit
/// the extent whole. Shared by the extent setters' walks.
fn child_extents(
    along_axis: bool,
    ratio: f32,
    extent: usize,
    first: &LayoutTree,
    second: &LayoutTree,
    axis: SplitDirection,
) -> (usize, usize) {
    if !along_axis {
        return (extent, extent);
    }
    let first = first_extent(extent, ratio, first, second, axis);
    (first, extent - first)
}

/// The first child's share of `extent` cells along `axis`: `ratio` rounded,
/// but leaving every pane on both sides at least one cell whenever the
/// extent holds them all.
fn first_extent(
    extent: usize,
    ratio: f32,
    first: &LayoutTree,
    second: &LayoutTree,
    axis: SplitDirection,
) -> usize {
    let share = (((extent as f32) * ratio).round() as usize).min(extent);
    let (min_first, min_second) = (first.min_extent(axis), second.min_extent(axis));
    if extent < min_first + min_second {
        return share;
    }
    share.clamp(min_first, extent - min_second)
}

impl std::fmt::Display for NoSuchLeaf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "no such pane in layout: {}", self.0)
    }
}

impl std::error::Error for NoSuchLeaf {}

/// A tmux-style arrangement of a window's panes, built by
/// [`LayoutTree::for_preset`]. Names are tmux's `select-layout` spellings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutPreset {
    /// One row of equal-width panes.
    EvenHorizontal,
    /// One column of equal-height panes.
    EvenVertical,
    /// The first pane on top at 2/3 height, the rest in one row below.
    MainHorizontal,
    /// The first pane on the left at 2/3 width, the rest in one column right.
    MainVertical,
    /// A row-major grid of `round(sqrt(n))` columns.
    Tiled,
}

impl LayoutPreset {
    /// The kebab-case tmux spelling of this preset.
    pub fn name(self) -> &'static str {
        match self {
            LayoutPreset::EvenHorizontal => "even-horizontal",
            LayoutPreset::EvenVertical => "even-vertical",
            LayoutPreset::MainHorizontal => "main-horizontal",
            LayoutPreset::MainVertical => "main-vertical",
            LayoutPreset::Tiled => "tiled",
        }
    }

    /// Parse a tmux preset spelling; `None` for anything else.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "even-horizontal" => Some(LayoutPreset::EvenHorizontal),
            "even-vertical" => Some(LayoutPreset::EvenVertical),
            "main-horizontal" => Some(LayoutPreset::MainHorizontal),
            "main-vertical" => Some(LayoutPreset::MainVertical),
            "tiled" => Some(LayoutPreset::Tiled),
            _ => None,
        }
    }
}

/// The deepest chain of nested splits a tree may grow to. Each split adds two
/// JSON levels to the saved state and the envelope adds six, so 60 is the
/// deepest layout `serde_json`'s default recursion limit (every earlier
/// release's reader) can load back.
/// cap: Nested splits one window layout may hold.
pub const MAX_LAYOUT_DEPTH: usize = 60;

/// Equal-share division of more items than a [`chain`] may nest: halves,
/// each ratio keeping every leaf's share equal.
fn balanced(direction: SplitDirection, mut items: Vec<LayoutTree>) -> LayoutTree {
    if items.len() == 1 {
        return items.pop().expect("one item");
    }
    let total = items.len();
    let rest = items.split_off(total / 2);
    LayoutTree::Split {
        direction,
        ratio: items.len() as f32 / total as f32,
        first: Box::new(balanced(direction, items)),
        second: Box::new(balanced(direction, rest)),
    }
}

/// Equal-share chain of `items` along `direction`: each split gives its
/// first child `1/remaining` of the extent. `items` must be non-empty.
fn chain(direction: SplitDirection, mut items: Vec<LayoutTree>) -> LayoutTree {
    // A chain nests one split per item; leave room for the items' own splits.
    if items.len() > MAX_LAYOUT_DEPTH / 2 {
        return balanced(direction, items);
    }
    let mut tree = items.pop().expect("chain needs at least one item");
    let mut remaining = 1;
    while let Some(first) = items.pop() {
        remaining += 1;
        tree = LayoutTree::Split {
            direction,
            ratio: 1.0 / (remaining as f32),
            first: Box::new(first),
            second: Box::new(tree),
        };
    }
    tree
}

impl LayoutTree {
    /// A tree holding a single pane, the shape every new window starts with.
    pub fn leaf(pane: PaneId) -> Self {
        LayoutTree::Pane(pane)
    }

    /// Build the tree for `preset` over `panes`, in leaf order (the first
    /// pane is the main pane for the `main-*` presets). `panes` must be
    /// non-empty.
    pub fn for_preset(panes: &[PaneId], preset: LayoutPreset) -> LayoutTree {
        debug_assert!(!panes.is_empty(), "for_preset needs at least one pane");
        let leaves = |ids: &[PaneId]| ids.iter().map(|id| LayoutTree::leaf(*id)).collect();
        match preset {
            LayoutPreset::EvenHorizontal => chain(SplitDirection::Vertical, leaves(panes)),
            LayoutPreset::EvenVertical => chain(SplitDirection::Horizontal, leaves(panes)),
            LayoutPreset::MainHorizontal | LayoutPreset::MainVertical => {
                let (main_dir, minor_dir) = if preset == LayoutPreset::MainHorizontal {
                    (SplitDirection::Horizontal, SplitDirection::Vertical)
                } else {
                    (SplitDirection::Vertical, SplitDirection::Horizontal)
                };
                let (main, rest) = panes.split_first().expect("non-empty");
                if rest.is_empty() {
                    return LayoutTree::leaf(*main);
                }
                LayoutTree::Split {
                    direction: main_dir,
                    ratio: 2.0 / 3.0,
                    first: Box::new(LayoutTree::leaf(*main)),
                    second: Box::new(chain(minor_dir, leaves(rest))),
                }
            }
            LayoutPreset::Tiled => {
                let cols = ((panes.len() as f64).sqrt().round() as usize).max(1);
                let rows = panes
                    .chunks(cols)
                    .map(|row| chain(SplitDirection::Vertical, leaves(row)))
                    .collect();
                chain(SplitDirection::Horizontal, rows)
            }
        }
    }

    /// The cells this subtree needs along `axis` for every pane in it to
    /// have at least one.
    fn min_extent(&self, axis: SplitDirection) -> usize {
        match self {
            LayoutTree::Pane(_) => 1,
            LayoutTree::Split {
                direction,
                first,
                second,
                ..
            } => {
                let (first, second) = (first.min_extent(axis), second.min_extent(axis));
                if *direction == axis {
                    first + second
                } else {
                    first.max(second)
                }
            }
        }
    }

    /// The longest chain of nested splits.
    pub fn depth(&self) -> usize {
        match self {
            LayoutTree::Pane(_) => 0,
            LayoutTree::Split { first, second, .. } => 1 + first.depth().max(second.depth()),
        }
    }

    /// The number of splits above `target`'s leaf; `None` when absent.
    pub fn leaf_depth(&self, target: PaneId) -> Option<usize> {
        match self {
            LayoutTree::Pane(id) => (*id == target).then_some(0),
            LayoutTree::Split { first, second, .. } => first
                .leaf_depth(target)
                .or_else(|| second.leaf_depth(target))
                .map(|depth| depth + 1),
        }
    }

    /// Every pane id in the tree, in left-to-right / top-to-bottom order.
    ///
    /// Existing call sites (`server.rs`'s `ListPanes`/`NewSession` handlers)
    /// consume a flat `Vec<PaneId>`; this is the drop-in replacement for the
    /// flat `MuxWindow.panes` field those sites read today.
    pub fn pane_ids(&self) -> Vec<PaneId> {
        let mut ids = Vec::new();
        self.collect_pane_ids(&mut ids);
        ids
    }

    fn collect_pane_ids(&self, out: &mut Vec<PaneId>) {
        match self {
            LayoutTree::Pane(id) => out.push(*id),
            LayoutTree::Split { first, second, .. } => {
                first.collect_pane_ids(out);
                second.collect_pane_ids(out);
            }
        }
    }

    /// Split the leaf holding `target` into two panes, `target` on one side
    /// and `new_pane` on the other, dividing the leaf's extent by `ratio`
    /// (the fraction given to `target`'s side).
    ///
    /// Returns [`NoSuchLeaf`] if `target` is not a leaf in this tree —
    /// mirrors [`crate::mux::tree::MuxTree::kill_pane`]'s
    /// error-not-panic convention for an unknown pane.
    pub fn split_pane(
        &mut self,
        target: PaneId,
        new_pane: PaneId,
        direction: SplitDirection,
        ratio: f32,
    ) -> Result<(), NoSuchLeaf> {
        match self {
            LayoutTree::Pane(id) if *id == target => {
                *self = LayoutTree::Split {
                    direction,
                    ratio: sound_ratio(ratio),
                    first: Box::new(LayoutTree::Pane(target)),
                    second: Box::new(LayoutTree::Pane(new_pane)),
                };
                Ok(())
            }
            LayoutTree::Pane(_) => Err(NoSuchLeaf(target)),
            LayoutTree::Split { first, second, .. } => first
                .split_pane(target, new_pane, direction, ratio)
                .or_else(|_| second.split_pane(target, new_pane, direction, ratio)),
        }
    }

    /// Swap the positions of two leaf panes in the tree, leaving the split
    /// structure and ratios unchanged.
    ///
    /// Returns [`NoSuchLeaf`] naming whichever of `a`/`b` was not found; if
    /// neither is present the first (`a`) is reported.
    pub fn swap_pane(&mut self, a: PaneId, b: PaneId) -> Result<(), NoSuchLeaf> {
        if a == b {
            return if self.contains(a) {
                Ok(())
            } else {
                Err(NoSuchLeaf(a))
            };
        }
        let has_a = self.contains(a);
        let has_b = self.contains(b);
        if !has_a {
            return Err(NoSuchLeaf(a));
        }
        if !has_b {
            return Err(NoSuchLeaf(b));
        }
        self.swap_pane_unchecked(a, b);
        Ok(())
    }

    fn contains(&self, target: PaneId) -> bool {
        match self {
            LayoutTree::Pane(id) => *id == target,
            LayoutTree::Split { first, second, .. } => {
                first.contains(target) || second.contains(target)
            }
        }
    }

    fn swap_pane_unchecked(&mut self, a: PaneId, b: PaneId) {
        match self {
            LayoutTree::Pane(id) if *id == a => *id = b,
            LayoutTree::Pane(id) if *id == b => *id = a,
            LayoutTree::Pane(_) => {}
            LayoutTree::Split { first, second, .. } => {
                first.swap_pane_unchecked(a, b);
                second.swap_pane_unchecked(a, b);
            }
        }
    }

    /// Remove `target`, collapsing its parent split into the sibling.
    ///
    /// Required to preserve [`crate::mux::tree::MuxTree::kill_pane`]'s
    /// existing cascading-close behavior once a window holds a tree instead
    /// of a flat pane list: removing one side of a split promotes the other
    /// side into the parent's place, exactly as removing an element from
    /// the middle of the old `Vec<PaneId>` did.
    ///
    /// Returns [`NoSuchLeaf`] if `target` is not in the tree, or if `self`
    /// is the single-pane tree holding `target` — a tree with no panes left
    /// has no valid `LayoutTree` value, so the caller (the window's owner)
    /// must detect and remove the whole window in that case, exactly as it
    /// already does when the old flat `panes` list became empty.
    pub fn remove_pane(&mut self, target: PaneId) -> Result<(), NoSuchLeaf> {
        let placeholder = LayoutTree::Pane(target);
        match std::mem::replace(self, placeholder) {
            LayoutTree::Pane(id) => {
                *self = LayoutTree::Pane(id);
                Err(NoSuchLeaf(target))
            }
            LayoutTree::Split {
                direction,
                ratio,
                first,
                second,
            } => {
                if matches!(*first, LayoutTree::Pane(id) if id == target) {
                    *self = *second;
                    Ok(())
                } else if matches!(*second, LayoutTree::Pane(id) if id == target) {
                    *self = *first;
                    Ok(())
                } else {
                    let mut first = first;
                    let mut second = second;
                    let result = if first.contains(target) {
                        first.remove_pane(target)
                    } else if second.contains(target) {
                        second.remove_pane(target)
                    } else {
                        Err(NoSuchLeaf(target))
                    };
                    *self = LayoutTree::Split {
                        direction,
                        ratio,
                        first,
                        second,
                    };
                    result
                }
            }
        }
    }

    /// Set the fraction of its bordering split's extent that `target`
    /// receives, clamping to `[0.0, 1.0]`; the sibling keeps the complement.
    ///
    /// The replacement for a first-child-only ratio setter: a pane on
    /// either side of its bordering split can be resized, and the share is
    /// stated from the TARGET's perspective regardless of which side it
    /// occupies. Returns [`NoSuchLeaf`] if `target` is absent or borders no
    /// split directly (a single-pane tree).
    pub fn set_bordering_share(&mut self, target: PaneId, share: f32) -> Result<(), NoSuchLeaf> {
        let clamped = sound_ratio(share);
        match self {
            LayoutTree::Pane(_) => Err(NoSuchLeaf(target)),
            LayoutTree::Split {
                ratio,
                first,
                second,
                ..
            } => {
                if matches!(first.as_ref(), LayoutTree::Pane(id) if *id == target) {
                    *ratio = clamped;
                    Ok(())
                } else if matches!(second.as_ref(), LayoutTree::Pane(id) if *id == target) {
                    *ratio = 1.0 - clamped;
                    Ok(())
                } else {
                    first
                        .set_bordering_share(target, share)
                        .or_else(|_| second.set_bordering_share(target, share))
                }
            }
        }
    }

    /// The orientation, current ratio, and side of the split the leaf
    /// `target` directly borders — the split [`Self::set_bordering_share`]
    /// adjusts.
    ///
    /// The third tuple element is `true` when the target is the split's
    /// `first` child, `false` when it is the `second`. `None` when `target`
    /// does not border a split directly (including a single-pane tree), so
    /// a caller can distinguish "nothing to resize" before computing a new
    /// share.
    pub fn bordering_split(&self, target: PaneId) -> Option<(SplitDirection, f32, bool)> {
        match self {
            LayoutTree::Pane(_) => None,
            LayoutTree::Split {
                direction,
                ratio,
                first,
                second,
            } => {
                if matches!(first.as_ref(), LayoutTree::Pane(id) if *id == target) {
                    Some((*direction, *ratio, true))
                } else if matches!(second.as_ref(), LayoutTree::Pane(id) if *id == target) {
                    Some((*direction, *ratio, false))
                } else {
                    first
                        .bordering_split(target)
                        .or_else(|| second.bordering_split(target))
                }
            }
        }
    }

    /// Set the leaf `target`'s extent along `axis` (width for
    /// [`SplitDirection::Vertical`], height for
    /// [`SplitDirection::Horizontal`]) to `cells`, by adjusting its
    /// innermost enclosing split of that orientation.
    ///
    /// `axis_extent` is the whole layout's extent along `axis` (the
    /// window's width or height — the caller owns that fact, the tree
    /// does not), used both to locate shares and to convert `cells` to a
    /// ratio. Nested cross-orientation layouts are handled: a pane whose
    /// direct parent splits the other way still has its width set by the
    /// nearest same-axis ancestor. Returns [`NoSuchLeaf`] when `target` is
    /// absent; [`ExtentOutcome::SpansAxis`] when no ancestor split of the
    /// axis encloses the target — a pane that already spans that axis has
    /// no divider to move.
    pub fn set_leaf_extent(
        &mut self,
        target: PaneId,
        axis: SplitDirection,
        cells: u16,
        axis_extent: usize,
    ) -> Result<ExtentOutcome, NoSuchLeaf> {
        match self {
            LayoutTree::Pane(id) => {
                if *id == target {
                    Ok(ExtentOutcome::SpansAxis)
                } else {
                    Err(NoSuchLeaf(target))
                }
            }
            LayoutTree::Split {
                direction,
                ratio,
                first,
                second,
            } => {
                // Each child's extent along `axis`: divided when this split
                // runs along the axis, inherited unchanged otherwise.
                let (first_extent, second_extent) =
                    child_extents(*direction == axis, *ratio, axis_extent, first, second, axis);
                if !first.contains(target) && !second.contains(target) {
                    return Err(NoSuchLeaf(target));
                }
                let (mut min_own, mut min_other) =
                    (first.min_extent(axis), second.min_extent(axis));
                if !first.contains(target) {
                    std::mem::swap(&mut min_own, &mut min_other);
                }
                let (child, child_extent, target_is_first) = if first.contains(target) {
                    (first, first_extent, true)
                } else {
                    (second, second_extent, false)
                };
                match child.set_leaf_extent(target, axis, cells, child_extent)? {
                    ExtentOutcome::Adjusted => Ok(ExtentOutcome::Adjusted),
                    ExtentOutcome::SpansAxis => {
                        if *direction == axis {
                            let mut cells = cells as usize;
                            if axis_extent >= min_own + min_other {
                                cells = cells.clamp(min_own, axis_extent - min_other);
                            }
                            let share = (cells as f32 / axis_extent.max(1) as f32).clamp(0.0, 1.0);
                            *ratio = if target_is_first { share } else { 1.0 - share };
                            Ok(ExtentOutcome::Adjusted)
                        } else {
                            // This split divides the other axis; keep
                            // bubbling until a same-axis ancestor — or the
                            // root — answers.
                            Ok(ExtentOutcome::SpansAxis)
                        }
                    }
                }
            }
        }
    }

    /// Move the divider on `target`'s pressed side so the target's
    /// extent changes by `delta` (signed cells). The divider that moves
    /// is the DEEPEST same-axis split whose boundary the target touches
    /// on that side — the target sits in `first` when `target_in_first`,
    /// in `second` otherwise — which is exactly the boundary the drag
    /// grabbed and the arrow keys mean. The panes touching the moved
    /// boundary absorb the whole delta (each level's far child keeps
    /// its extent); panes beyond it never move. A target spanning the
    /// pressed side — no split matches — is [`ExtentOutcome::SpansAxis`];
    /// a cross-axis split on the path bubbles to its same-axis
    /// descendant, and a cross-axis subtree on the absorbing side
    /// rescales (its children inherit the changed extent, as the
    /// absolute form has always done).
    pub fn set_leaf_extent_toward(
        &mut self,
        target: PaneId,
        axis: SplitDirection,
        delta: i32,
        axis_extent: usize,
        target_in_first: bool,
    ) -> Result<ExtentOutcome, NoSuchLeaf> {
        match self {
            LayoutTree::Pane(id) => {
                if *id == target {
                    // Nothing beneath; the parent split decides — the
                    // deepest matching ancestor wins.
                    Ok(ExtentOutcome::SpansAxis)
                } else {
                    Err(NoSuchLeaf(target))
                }
            }
            LayoutTree::Split {
                direction,
                ratio,
                first,
                second,
            } => {
                let along_axis = *direction == axis;
                let (first_extent, second_extent) =
                    child_extents(along_axis, *ratio, axis_extent, first, second, axis);
                let in_first = first.contains(target);
                let in_second = second.contains(target);
                if !in_first && !in_second {
                    return Err(NoSuchLeaf(target));
                }
                let child_extent = if in_first {
                    first_extent
                } else {
                    second_extent
                };
                let child: &mut LayoutTree = if in_first { first } else { second };
                match child.set_leaf_extent_toward(
                    target,
                    axis,
                    delta,
                    child_extent,
                    target_in_first,
                ) {
                    Ok(ExtentOutcome::Adjusted) => Ok(ExtentOutcome::Adjusted),
                    Err(err) => Err(err),
                    Ok(ExtentOutcome::SpansAxis) => {
                        if !along_axis || in_first != target_in_first {
                            // Nothing beneath matches, and either this
                            // split does not divide the axis or the
                            // target is not on the pressed side of it.
                            return Ok(ExtentOutcome::SpansAxis);
                        }
                        // This is the deepest matching split: its
                        // boundary IS the target's edge on the pressed
                        // side. The path side takes the delta, the other
                        // side absorbs it, and this split's own extent
                        // never changes.
                        let path_is_first = in_first;
                        let path_old = if path_is_first {
                            first_extent
                        } else {
                            second_extent
                        } as i64;
                        let (path, off) = if path_is_first {
                            (&*first, &*second)
                        } else {
                            (&*second, &*first)
                        };
                        let (min_path, min_off) = (path.min_extent(axis), off.min_extent(axis));
                        if axis_extent < min_path + min_off {
                            // No room to move anything.
                            return Ok(ExtentOutcome::Adjusted);
                        }
                        let path_new = (path_old + delta as i64)
                            .clamp(min_path as i64, (axis_extent - min_off) as i64);
                        let off_new = axis_extent as i64 - path_new;
                        let extent = axis_extent as f32;
                        *ratio = if path_is_first {
                            path_new as f32 / extent
                        } else {
                            off_new as f32 / extent
                        };
                        let (path_old, path_new) = (path_old as usize, path_new as usize);
                        let off_old = axis_extent - path_old;
                        let off_new = axis_extent - path_new;
                        if path_is_first {
                            first.set_leaf_extent_funnel(target, axis, path_old, path_new);
                            second.absorb_delta(axis, off_old, off_new, true);
                        } else {
                            second.set_leaf_extent_funnel(target, axis, path_old, path_new);
                            first.absorb_delta(axis, off_old, off_new, false);
                        }
                        Ok(ExtentOutcome::Adjusted)
                    }
                }
            }
        }
    }

    /// Run the moved boundary's delta down the path toward `target`:
    /// every same-axis level keeps its off-path child's pre-move extent
    /// (so panes beyond the moved boundary never move) and hands the
    /// delta to the path child. Cross-axis levels keep their ratio and
    /// inherit the changed extent (every pane there shares the moved
    /// boundary).
    fn set_leaf_extent_funnel(
        &mut self,
        target: PaneId,
        axis: SplitDirection,
        extent_old: usize,
        extent_new: usize,
    ) {
        let LayoutTree::Split {
            direction,
            ratio,
            first,
            second,
        } = self
        else {
            return;
        };
        let along_axis = *direction == axis;
        let in_first = first.contains(target);
        let (first_old, second_old) =
            child_extents(along_axis, *ratio, extent_old, first, second, axis);
        if along_axis {
            let keep = if in_first { second_old } else { first_old };
            let mins = (first.min_extent(axis), second.min_extent(axis));
            keep_far_extent(ratio, extent_new, keep, !in_first, mins);
        }
        let (first_new, second_new) =
            child_extents(along_axis, *ratio, extent_new, first, second, axis);
        if in_first {
            first.set_leaf_extent_funnel(target, axis, first_old, first_new);
        } else {
            second.set_leaf_extent_funnel(target, axis, second_old, second_new);
        }
    }

    /// Distribute the boundary's opposite-side change (this subtree's extent
    /// went from `extent_old` to `extent_new`) into the child touching the
    /// moved boundary (`near_first`): every level's far child keeps its
    /// pre-move extent while the near side has a cell per pane to give. A
    /// cross-axis subtree rescales (its children inherit the changed extent).
    fn absorb_delta(
        &mut self,
        axis: SplitDirection,
        extent_old: usize,
        extent_new: usize,
        near_first: bool,
    ) {
        let LayoutTree::Split {
            direction,
            ratio,
            first,
            second,
        } = self
        else {
            return;
        };
        if *direction != axis {
            return;
        }
        let (first_old, second_old) = child_extents(true, *ratio, extent_old, first, second, axis);
        let keep = if near_first { second_old } else { first_old };
        let mins = (first.min_extent(axis), second.min_extent(axis));
        keep_far_extent(ratio, extent_new, keep, !near_first, mins);
        let (first_new, second_new) = child_extents(true, *ratio, extent_new, first, second, axis);
        if near_first {
            first.absorb_delta(axis, first_old, first_new, near_first);
        } else {
            second.absorb_delta(axis, second_old, second_new, near_first);
        }
    }

    /// Compute the absolute geometry of every pane in the tree, given the
    /// window's overall top-left corner and extent.
    ///
    /// Mirrors the algorithm `par-term`'s `PaneManager::recalculate_bounds`
    /// already computes for the client's own tree: each split divides its
    /// rect by `ratio` along its direction's axis, recursing into both
    /// children with their sub-rects.
    pub fn geometry(&self, x: usize, y: usize, width: usize, height: usize) -> Vec<PaneGeometry> {
        let mut out = Vec::new();
        self.geometry_into(
            Rect {
                x,
                y,
                width,
                height,
            },
            &mut out,
        );
        out
    }

    fn geometry_into(&self, rect: Rect, out: &mut Vec<PaneGeometry>) {
        match self {
            LayoutTree::Pane(pane) => out.push(PaneGeometry {
                pane: *pane,
                x: rect.x,
                y: rect.y,
                width: rect.width,
                height: rect.height,
            }),
            LayoutTree::Split { .. } => {
                let (first, first_rect, second, second_rect) = self.split_rects(rect);
                first.geometry_into(first_rect, out);
                second.geometry_into(second_rect, out);
            }
        }
    }

    /// Divide `rect` between this split's two children along its
    /// direction's axis, by `ratio`. Panics if `self` is not
    /// [`LayoutTree::Split`] — an internal helper shared by [`Self::geometry`]
    /// and [`Self::render`], both of which only call it on a `Split`.
    fn split_rects(&self, rect: Rect) -> (&LayoutTree, Rect, &LayoutTree, Rect) {
        let LayoutTree::Split {
            direction,
            ratio,
            first,
            second,
        } = self
        else {
            unreachable!("split_rects called on a non-Split node");
        };
        match direction {
            SplitDirection::Vertical => {
                let first_width = first_extent(rect.width, *ratio, first, second, *direction);
                let second_width = rect.width.saturating_sub(first_width);
                (
                    first,
                    Rect {
                        width: first_width,
                        ..rect
                    },
                    second,
                    Rect {
                        x: rect.x + first_width,
                        width: second_width,
                        ..rect
                    },
                )
            }
            SplitDirection::Horizontal => {
                let first_height = first_extent(rect.height, *ratio, first, second, *direction);
                let second_height = rect.height.saturating_sub(first_height);
                (
                    first,
                    Rect {
                        height: first_height,
                        ..rect
                    },
                    second,
                    Rect {
                        y: rect.y + first_height,
                        height: second_height,
                        ..rect
                    },
                )
            }
        }
    }

    /// Render the tmux wire layout grammar (`WIDTHxHEIGHT,X,Y{...}`/`[...]`/
    /// `,ID`) for this tree, given the window's top-left corner and extent —
    /// the same parameters [`Self::geometry`] takes.
    ///
    /// The string is prefixed with a placeholder 4-hex-digit checksum
    /// (`0000,...`): `TmuxLayout::parse` never validates it (only checks the
    /// shape), and tmux itself only uses it to bust a client-side cache, so
    /// there is nothing for a real checksum to protect here. See Decision 1
    /// in `par-mux.md`.
    ///
    /// A run of sibling splits sharing direction — `Split(Split(A,B,d),C,d)`
    /// — collapses into one N-ary `{...}`/`[...]` group with 3+ children,
    /// the inverse of what `par-term`'s `rebuild_multi_split_to_binary`
    /// already does converting an incoming wire layout to nested binary.
    pub fn render(&self, x: usize, y: usize, width: usize, height: usize) -> String {
        format!(
            "0000,{}",
            self.render_node(Rect {
                x,
                y,
                width,
                height
            })
        )
    }

    fn render_node(&self, rect: Rect) -> String {
        match self {
            LayoutTree::Pane(pane) => format!(
                "{}x{},{},{},{}",
                rect.width, rect.height, rect.x, rect.y, pane.0
            ),
            LayoutTree::Split { direction, .. } => {
                let mut children = Vec::new();
                self.collect_same_direction(rect, *direction, &mut children);
                let (open, close) = match direction {
                    SplitDirection::Vertical => ('{', '}'),
                    SplitDirection::Horizontal => ('[', ']'),
                };
                format!(
                    "{}x{},{},{}{open}{}{close}",
                    rect.width,
                    rect.height,
                    rect.x,
                    rect.y,
                    children.join(",")
                )
            }
        }
    }

    /// Collect the rendered strings of every child in this node's
    /// same-`direction` split chain, recursing through nested splits that
    /// share `direction` and rendering (via [`Self::render_node`], which can
    /// itself collapse an inner chain of a *different* direction) any child
    /// that does not.
    fn collect_same_direction(&self, rect: Rect, direction: SplitDirection, out: &mut Vec<String>) {
        match self {
            LayoutTree::Split { direction: d, .. } if *d == direction => {
                let (first, first_rect, second, second_rect) = self.split_rects(rect);
                first.collect_same_direction(first_rect, direction, out);
                second.collect_same_direction(second_rect, direction, out);
            }
            other => out.push(other.render_node(rect)),
        }
    }
}

/// An absolute window-relative rectangle, in columns/rows — the internal
/// unit [`LayoutTree::geometry`] and [`LayoutTree::render`] recurse over.
#[derive(Debug, Clone, Copy)]
struct Rect {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pane_chrome_interior_insets_gap_ring_and_gutter() {
        let none = PaneChrome::default();
        assert_eq!(none.interior(80, 24), (0, 0, 80, 24));
        let ring = PaneChrome {
            border: true,
            ..none
        };
        assert_eq!(ring.interior(80, 24), (1, 1, 78, 22));
        // The ring needs more than 2x2 after the gap: a 2-row pane keeps
        // its full rect (content_view's long-standing clamp).
        assert_eq!(ring.interior(80, 2), (0, 0, 80, 2));
        assert_eq!(ring.interior(3, 3), (1, 1, 1, 1));
        let gaps = PaneChrome {
            border: true,
            gap: 2,
            gutter: true,
            divider: false,
        };
        assert_eq!(gaps.interior(80, 24), (3, 3, 73, 18));
        // An oversized gap clamps so one cell of edge survives.
        let huge = PaneChrome {
            gap: u16::MAX,
            ..none
        };
        assert_eq!(huge.interior(5, 5), (2, 2, 1, 1));
        // The gutter can eat a 1-column pane's only column; the PTY floors
        // at 1x1.
        let gutter = PaneChrome {
            gutter: true,
            ..none
        };
        assert_eq!(gutter.interior(1, 5), (0, 0, 0, 5));
        assert_eq!(gutter.pty_size(1, 5), (1, 5));
    }

    #[test]
    fn pane_chrome_wire_round_trips_and_rejects_unknown_keys() {
        let chrome = PaneChrome {
            border: true,
            gap: 3,
            gutter: false,
            divider: false,
        };
        assert_eq!(chrome.to_wire(), "border=1,gap=3,gutter=0");
        assert_eq!(PaneChrome::parse_wire(&chrome.to_wire()), Ok(chrome));
        // Keys are optional.
        assert_eq!(
            PaneChrome::parse_wire("border=1"),
            Ok(PaneChrome {
                border: true,
                ..PaneChrome::default()
            })
        );
        assert!(PaneChrome::parse_wire("border=2").is_err());
        assert!(PaneChrome::parse_wire("gap=x").is_err());
        assert!(PaneChrome::parse_wire("ring=1").is_err());
        assert!(PaneChrome::parse_wire("border").is_err());
    }

    #[test]
    fn pane_chrome_merge_is_the_union() {
        let a = PaneChrome {
            border: true,
            gap: 1,
            gutter: false,
            divider: false,
        };
        let b = PaneChrome {
            border: false,
            gap: 3,
            gutter: true,
            divider: false,
        };
        assert_eq!(
            a.merge(b),
            PaneChrome {
                border: true,
                gap: 3,
                gutter: true,
                divider: false,
            }
        );
        assert!(PaneChrome::default().is_none());
        assert!(!a.is_none());
    }

    #[test]
    fn leaf_pane_ids_returns_the_single_pane() {
        let tree = LayoutTree::leaf(PaneId(0));
        assert_eq!(tree.pane_ids(), vec![PaneId(0)]);
    }

    #[test]
    fn split_pane_turns_a_leaf_into_a_binary_split() {
        let mut tree = LayoutTree::leaf(PaneId(0));
        tree.split_pane(PaneId(0), PaneId(1), SplitDirection::Vertical, 0.5)
            .expect("splits the only leaf");
        assert_eq!(tree.pane_ids(), vec![PaneId(0), PaneId(1)]);
        match &tree {
            LayoutTree::Split {
                direction, ratio, ..
            } => {
                assert_eq!(*direction, SplitDirection::Vertical);
                assert_eq!(*ratio, 0.5);
            }
            other => panic!("expected Split, got {other:?}"),
        }
    }

    #[test]
    fn split_pane_on_an_unknown_target_is_an_error_not_a_panic() {
        let mut tree = LayoutTree::leaf(PaneId(0));
        let err = tree
            .split_pane(PaneId(9), PaneId(1), SplitDirection::Vertical, 0.5)
            .expect_err("target does not exist");
        assert_eq!(err, NoSuchLeaf(PaneId(9)));
        // The tree is unchanged on failure.
        assert_eq!(tree.pane_ids(), vec![PaneId(0)]);
    }

    #[test]
    fn nested_split_creates_three_panes_side_by_side() {
        // Three side-by-side panes is Split(Split(A,B), C), not a 3-element
        // Vec — the binary-only shape the design commits to.
        let mut tree = LayoutTree::leaf(PaneId(0));
        tree.split_pane(PaneId(0), PaneId(1), SplitDirection::Vertical, 0.5)
            .unwrap();
        tree.split_pane(PaneId(1), PaneId(2), SplitDirection::Vertical, 0.5)
            .unwrap();
        assert_eq!(tree.pane_ids(), vec![PaneId(0), PaneId(1), PaneId(2)]);
    }

    #[test]
    fn remove_pane_collapses_a_split_into_its_sibling() {
        let mut tree = LayoutTree::leaf(PaneId(0));
        tree.split_pane(PaneId(0), PaneId(1), SplitDirection::Vertical, 0.5)
            .unwrap();
        tree.remove_pane(PaneId(0)).expect("0 is a leaf");
        assert_eq!(tree, LayoutTree::Pane(PaneId(1)));
    }

    #[test]
    fn remove_pane_from_a_nested_split_promotes_the_sibling_in_place() {
        let mut tree = LayoutTree::leaf(PaneId(0));
        tree.split_pane(PaneId(0), PaneId(1), SplitDirection::Vertical, 0.5)
            .unwrap();
        tree.split_pane(PaneId(1), PaneId(2), SplitDirection::Vertical, 0.5)
            .unwrap();
        // Tree is Split(Pane(0), Split(Pane(1), Pane(2))). Removing 1 should
        // leave Split(Pane(0), Pane(2)) — the nested split collapses without
        // disturbing the outer one.
        tree.remove_pane(PaneId(1)).expect("1 is a leaf");
        assert_eq!(tree.pane_ids(), vec![PaneId(0), PaneId(2)]);
    }

    #[test]
    fn remove_pane_on_the_sole_remaining_pane_is_an_error() {
        // A tree with no panes left has no valid LayoutTree value — the
        // caller (the window's owner) must detect and remove the whole
        // window instead, exactly as it did when the old flat `panes` list
        // became empty.
        let mut tree = LayoutTree::leaf(PaneId(0));
        let err = tree.remove_pane(PaneId(0)).expect_err("last pane");
        assert_eq!(err, NoSuchLeaf(PaneId(0)));
        assert_eq!(
            tree,
            LayoutTree::Pane(PaneId(0)),
            "tree unchanged on failure"
        );
    }

    #[test]
    fn remove_pane_on_an_unknown_target_is_an_error() {
        let mut tree = LayoutTree::leaf(PaneId(0));
        tree.split_pane(PaneId(0), PaneId(1), SplitDirection::Vertical, 0.5)
            .unwrap();
        let err = tree.remove_pane(PaneId(9)).expect_err("9 absent");
        assert_eq!(err, NoSuchLeaf(PaneId(9)));
        assert_eq!(
            tree.pane_ids(),
            vec![PaneId(0), PaneId(1)],
            "tree unchanged"
        );
    }

    #[test]
    fn swap_pane_exchanges_two_leaves() {
        let mut tree = LayoutTree::leaf(PaneId(0));
        tree.split_pane(PaneId(0), PaneId(1), SplitDirection::Vertical, 0.5)
            .unwrap();
        tree.swap_pane(PaneId(0), PaneId(1)).expect("both exist");
        // Order in the tree traversal is now reversed: 1 (was first) then 0.
        assert_eq!(tree.pane_ids(), vec![PaneId(1), PaneId(0)]);
    }

    #[test]
    fn swap_pane_with_an_unknown_id_is_an_error() {
        let mut tree = LayoutTree::leaf(PaneId(0));
        tree.split_pane(PaneId(0), PaneId(1), SplitDirection::Vertical, 0.5)
            .unwrap();
        let err = tree.swap_pane(PaneId(0), PaneId(9)).expect_err("9 absent");
        assert_eq!(err, NoSuchLeaf(PaneId(9)));
    }

    #[test]
    fn set_bordering_share_adjusts_the_split_from_either_side() {
        let mut tree = LayoutTree::leaf(PaneId(0));
        tree.split_pane(PaneId(0), PaneId(1), SplitDirection::Vertical, 0.5)
            .unwrap();
        // The `first` child's share is the split's ratio directly.
        tree.set_bordering_share(PaneId(0), 0.75)
            .expect("0 borders a split");
        match &tree {
            LayoutTree::Split { ratio, .. } => assert_eq!(*ratio, 0.75),
            other => panic!("expected Split, got {other:?}"),
        }
        // The `second` child's share is the complement — 0.25 means the
        // ratio keeps 0.75 for the first child.
        tree.set_bordering_share(PaneId(1), 0.25)
            .expect("1 borders the same split");
        match &tree {
            LayoutTree::Split { ratio, .. } => assert_eq!(*ratio, 0.75),
            other => panic!("expected Split, got {other:?}"),
        }
    }

    #[test]
    fn set_bordering_share_clamps_out_of_range_shares() {
        let mut tree = LayoutTree::leaf(PaneId(0));
        tree.split_pane(PaneId(0), PaneId(1), SplitDirection::Vertical, 0.5)
            .unwrap();
        tree.set_bordering_share(PaneId(0), 5.0).unwrap();
        match &tree {
            LayoutTree::Split { ratio, .. } => assert_eq!(*ratio, 1.0),
            other => panic!("expected Split, got {other:?}"),
        }
    }

    #[test]
    fn set_bordering_share_on_an_absent_or_lone_pane_is_an_error() {
        let mut tree = LayoutTree::leaf(PaneId(0));
        tree.split_pane(PaneId(0), PaneId(1), SplitDirection::Vertical, 0.5)
            .unwrap();
        assert_eq!(
            tree.set_bordering_share(PaneId(9), 0.75),
            Err(NoSuchLeaf(PaneId(9)))
        );
        assert_eq!(
            LayoutTree::leaf(PaneId(0)).set_bordering_share(PaneId(0), 0.75),
            Err(NoSuchLeaf(PaneId(0)))
        );
    }

    #[test]
    fn bordering_split_reports_the_split_and_side_the_target_borders() {
        let mut tree = LayoutTree::leaf(PaneId(0));
        tree.split_pane(PaneId(0), PaneId(1), SplitDirection::Horizontal, 0.25)
            .unwrap();
        assert_eq!(
            tree.bordering_split(PaneId(0)),
            Some((SplitDirection::Horizontal, 0.25, true))
        );
        assert_eq!(
            tree.bordering_split(PaneId(1)),
            Some((SplitDirection::Horizontal, 0.25, false))
        );
        // An absent pane and a lone leaf border nothing.
        assert_eq!(tree.bordering_split(PaneId(9)), None);
        assert_eq!(LayoutTree::leaf(PaneId(0)).bordering_split(PaneId(0)), None);
    }

    /// No resize may squeeze a sibling to zero cells, and a relative resize
    /// afterwards must not panic.
    #[test]
    fn a_resize_leaves_every_pane_at_least_one_cell() {
        let split = |first: LayoutTree, second: LayoutTree| LayoutTree::Split {
            direction: SplitDirection::Vertical,
            ratio: 0.5,
            first: Box::new(first),
            second: Box::new(second),
        };
        let mut tree = split(
            LayoutTree::Pane(PaneId(0)),
            split(LayoutTree::Pane(PaneId(1)), LayoutTree::Pane(PaneId(2))),
        );
        let widths = |tree: &LayoutTree| -> Vec<usize> {
            tree.geometry(0, 0, 80, 24)
                .iter()
                .map(|g| g.width)
                .collect()
        };
        fn inside(tree: &LayoutTree) -> bool {
            match tree {
                LayoutTree::Pane(_) => true,
                LayoutTree::Split {
                    ratio,
                    first,
                    second,
                    ..
                } => *ratio > 0.0 && *ratio < 1.0 && inside(first) && inside(second),
            }
        }
        for target in [PaneId(0), PaneId(1), PaneId(2)] {
            tree.set_leaf_extent(target, SplitDirection::Vertical, 60000, 80)
                .unwrap();
            assert!(widths(&tree).iter().all(|w| *w > 0), "{:?}", widths(&tree));
            // Geometry clamps what it draws; the stored ratios must not
            // claim a whole split either, or they outlive a window resize.
            assert!(inside(&tree), "{tree:?}");
            for (delta, first) in [(500, true), (-500, true), (500, false), (-500, false)] {
                tree.set_leaf_extent_toward(target, SplitDirection::Vertical, delta, 80, first)
                    .unwrap();
                assert!(widths(&tree).iter().all(|w| *w > 0), "{:?}", widths(&tree));
            }
        }
        // Fewer cells than panes: nothing to guarantee, but nothing panics.
        for extent in 0..3 {
            tree.set_leaf_extent(PaneId(1), SplitDirection::Vertical, 9, extent)
                .unwrap();
            tree.set_leaf_extent_toward(PaneId(1), SplitDirection::Vertical, 4, extent, true)
                .unwrap();
            tree.geometry(0, 0, extent, 2);
        }
    }

    /// Every stored ratio is finite and within 0..=1.
    fn assert_ratios_sound(tree: &LayoutTree, context: &str) {
        if let LayoutTree::Split {
            ratio,
            first,
            second,
            ..
        } = tree
        {
            assert!(
                ratio.is_finite() && (0.0..=1.0).contains(ratio),
                "ratio {ratio} {context}"
            );
            assert_ratios_sound(first, context);
            assert_ratios_sound(second, context);
        }
    }

    /// `split-window -t %0 -h; split-window -t %1 -h; split-window -t %1 -h`
    /// then a relative resize of %0 that leaves the nested split no cells to
    /// divide.
    #[test]
    fn a_relative_resize_never_stores_a_non_finite_ratio() {
        for (cells, times) in [(20, 1), (5, 4), (2, 10)] {
            let mut tree = LayoutTree::leaf(PaneId(0));
            for (target, new) in [(0, 1), (1, 2), (1, 3)] {
                tree.split_pane(PaneId(target), PaneId(new), SplitDirection::Vertical, 0.5)
                    .unwrap();
            }
            for _ in 0..times {
                tree.set_leaf_extent_toward(PaneId(0), SplitDirection::Vertical, cells, 80, true)
                    .unwrap();
                assert_ratios_sound(&tree, &format!("after -R {cells}: {tree:?}"));
            }
            let widths: Vec<usize> = tree
                .geometry(0, 0, 80, 24)
                .iter()
                .map(|g| g.width)
                .collect();
            assert_eq!(widths.iter().sum::<usize>(), 80, "{widths:?}");
            assert!(widths.iter().all(|w| *w > 0), "{widths:?}");
        }
    }

    #[test]
    fn set_leaf_extent_sets_a_direct_childs_width() {
        let mut tree = LayoutTree::leaf(PaneId(0));
        tree.split_pane(PaneId(0), PaneId(1), SplitDirection::Vertical, 0.5)
            .unwrap();
        assert_eq!(
            tree.set_leaf_extent(PaneId(0), SplitDirection::Vertical, 20, 80),
            Ok(ExtentOutcome::Adjusted)
        );
        let geo = tree.geometry(0, 0, 80, 24);
        assert_eq!(geo[0].width, 20);
        assert_eq!(geo[1].width, 60);
    }

    #[test]
    fn set_leaf_extent_works_for_the_second_child() {
        let mut tree = LayoutTree::leaf(PaneId(0));
        tree.split_pane(PaneId(0), PaneId(1), SplitDirection::Vertical, 0.5)
            .unwrap();
        assert_eq!(
            tree.set_leaf_extent(PaneId(1), SplitDirection::Vertical, 30, 80),
            Ok(ExtentOutcome::Adjusted)
        );
        let geo = tree.geometry(0, 0, 80, 24);
        assert_eq!(geo[1].width, 30);
        assert_eq!(geo[0].width, 50);
    }

    #[test]
    fn set_leaf_extent_reaches_a_cross_orientation_ancestor() {
        // Split(V){0, Split(H){1,2}}: pane 1's width is governed by the
        // outer vertical split even though its direct parent is horizontal.
        let mut tree = LayoutTree::leaf(PaneId(0));
        tree.split_pane(PaneId(0), PaneId(1), SplitDirection::Vertical, 0.5)
            .unwrap();
        tree.split_pane(PaneId(1), PaneId(2), SplitDirection::Horizontal, 0.5)
            .unwrap();
        assert_eq!(
            tree.set_leaf_extent(PaneId(1), SplitDirection::Vertical, 20, 80),
            Ok(ExtentOutcome::Adjusted)
        );
        let geo = tree.geometry(0, 0, 80, 24);
        let width_of = |pane| geo.iter().find(|g| g.pane == pane).unwrap().width;
        assert_eq!(width_of(PaneId(0)), 60);
        assert_eq!(width_of(PaneId(1)), 20);
        assert_eq!(width_of(PaneId(2)), 20);
    }

    #[test]
    fn set_leaf_extent_on_a_spanning_pane_reports_no_divider() {
        // A lone pane spans both axes; a stacked pane spans the width.
        let mut lone = LayoutTree::leaf(PaneId(0));
        assert_eq!(
            lone.set_leaf_extent(PaneId(0), SplitDirection::Vertical, 40, 80),
            Ok(ExtentOutcome::SpansAxis)
        );
        let mut stacked = LayoutTree::leaf(PaneId(0));
        stacked
            .split_pane(PaneId(0), PaneId(1), SplitDirection::Horizontal, 0.5)
            .unwrap();
        assert_eq!(
            stacked.set_leaf_extent(PaneId(0), SplitDirection::Vertical, 40, 80),
            Ok(ExtentOutcome::SpansAxis),
            "a horizontal split leaves the width undivided"
        );
    }

    #[test]
    fn set_leaf_extent_on_an_absent_pane_is_an_error() {
        let mut tree = LayoutTree::leaf(PaneId(0));
        assert_eq!(
            tree.set_leaf_extent(PaneId(9), SplitDirection::Vertical, 40, 80),
            Err(NoSuchLeaf(PaneId(9)))
        );
    }

    /// The toward form moves ONLY the pressed boundary: in the tree
    /// `Split{Split{0, 2}, 1}` (a split on the boundary's left side — the
    /// shape where the old nearest-ancestor rule moved the wrong
    /// divider), growing pane 2 rightward at the root boundary grows 2
    /// and shrinks 1; pane 0, inside the boundary's split side, keeps
    /// its extent.
    #[test]
    fn toward_grows_the_target_and_absorbs_at_the_boundary_neighbor() {
        let mut tree = LayoutTree::leaf(PaneId(0));
        tree.split_pane(PaneId(0), PaneId(1), SplitDirection::Vertical, 0.5)
            .unwrap();
        tree.split_pane(PaneId(0), PaneId(2), SplitDirection::Vertical, 0.5)
            .unwrap();
        assert_eq!(
            tree.set_leaf_extent_toward(PaneId(2), SplitDirection::Vertical, 10, 80, true),
            Ok(ExtentOutcome::Adjusted)
        );
        let geo = tree.geometry(0, 0, 80, 24);
        let width_of = |pane| geo.iter().find(|g| g.pane == pane).unwrap().width;
        assert_eq!(width_of(PaneId(0)), 20, "far pane keeps its extent");
        assert_eq!(width_of(PaneId(2)), 30, "the target takes the delta");
        assert_eq!(width_of(PaneId(1)), 30, "the other side absorbs the delta");
    }

    /// The same boundary from the keyboard's side: shrinking pane 1
    /// leftward grows the boundary-adjacent pane 2; pane 0 keeps its
    /// extent. Same end state as the grow form, opposite command.
    #[test]
    fn toward_shrink_absorbs_at_the_same_boundary_neighbor() {
        let mut tree = LayoutTree::leaf(PaneId(0));
        tree.split_pane(PaneId(0), PaneId(1), SplitDirection::Vertical, 0.5)
            .unwrap();
        tree.split_pane(PaneId(0), PaneId(2), SplitDirection::Vertical, 0.5)
            .unwrap();
        assert_eq!(
            tree.set_leaf_extent_toward(PaneId(1), SplitDirection::Vertical, -10, 80, false),
            Ok(ExtentOutcome::Adjusted)
        );
        let geo = tree.geometry(0, 0, 80, 24);
        let width_of = |pane| geo.iter().find(|g| g.pane == pane).unwrap().width;
        assert_eq!(width_of(PaneId(0)), 20);
        assert_eq!(width_of(PaneId(2)), 30);
        assert_eq!(width_of(PaneId(1)), 30);
    }

    /// A pane spanning the pressed side has no matching ancestor: the
    /// rightmost pane cannot grow rightward.
    #[test]
    fn toward_on_a_spanning_side_is_spans_axis() {
        let mut tree = LayoutTree::leaf(PaneId(0));
        tree.split_pane(PaneId(0), PaneId(1), SplitDirection::Vertical, 0.5)
            .unwrap();
        assert_eq!(
            tree.set_leaf_extent_toward(PaneId(1), SplitDirection::Vertical, 10, 80, true),
            Ok(ExtentOutcome::SpansAxis)
        );
    }

    /// A 4-pane same-axis chain: the delta lands on the boundary's two
    /// touching panes; panes beyond it keep their extents.
    #[test]
    fn toward_keeps_far_panes_at_a_deeper_boundary() {
        let mut tree = LayoutTree::leaf(PaneId(0));
        tree.split_pane(PaneId(0), PaneId(1), SplitDirection::Vertical, 0.5)
            .unwrap();
        tree.split_pane(PaneId(1), PaneId(2), SplitDirection::Vertical, 0.5)
            .unwrap();
        tree.split_pane(PaneId(2), PaneId(3), SplitDirection::Vertical, 0.5)
            .unwrap();
        // Left-leaning [0, 1, 2, 3] at 80 cols: 0=40, 1=20, 2=10, 3=10.
        assert_eq!(
            tree.set_leaf_extent_toward(PaneId(2), SplitDirection::Vertical, 6, 80, true),
            Ok(ExtentOutcome::Adjusted)
        );
        let geo = tree.geometry(0, 0, 80, 24);
        let width_of = |pane| geo.iter().find(|g| g.pane == pane).unwrap().width;
        assert_eq!(width_of(PaneId(0)), 40);
        assert_eq!(width_of(PaneId(1)), 20);
        assert_eq!(width_of(PaneId(2)), 16);
        assert_eq!(width_of(PaneId(3)), 4);
    }

    /// The left-leaning three-pane keyboard case (today's correct
    /// behavior, pinned): shrinking pane 2 grows pane 1; pane 0 and the
    /// root boundary stay put.
    #[test]
    fn toward_matches_today_on_the_left_learning_tree() {
        let mut tree = LayoutTree::leaf(PaneId(0));
        tree.split_pane(PaneId(0), PaneId(1), SplitDirection::Vertical, 0.5)
            .unwrap();
        tree.split_pane(PaneId(1), PaneId(2), SplitDirection::Vertical, 0.5)
            .unwrap();
        assert_eq!(
            tree.set_leaf_extent_toward(PaneId(2), SplitDirection::Vertical, -10, 80, false),
            Ok(ExtentOutcome::Adjusted)
        );
        let geo = tree.geometry(0, 0, 80, 24);
        let width_of = |pane| geo.iter().find(|g| g.pane == pane).unwrap().width;
        assert_eq!(width_of(PaneId(0)), 40);
        assert_eq!(width_of(PaneId(1)), 30);
        assert_eq!(width_of(PaneId(2)), 10);
    }

    /// A cross-axis split on the path: the boundary's width change is
    /// inherited by every pane of the moved side (they share the moved
    /// boundary); the other side absorbs; no ratio below changes.
    #[test]
    fn toward_through_a_cross_axis_split_moves_the_shared_boundary() {
        let mut tree = LayoutTree::leaf(PaneId(0));
        tree.split_pane(PaneId(0), PaneId(1), SplitDirection::Vertical, 0.5)
            .unwrap();
        tree.split_pane(PaneId(1), PaneId(2), SplitDirection::Horizontal, 0.5)
            .unwrap();
        assert_eq!(
            tree.set_leaf_extent_toward(PaneId(1), SplitDirection::Vertical, -10, 80, false),
            Ok(ExtentOutcome::Adjusted)
        );
        let geo = tree.geometry(0, 0, 80, 24);
        let width_of = |pane| geo.iter().find(|g| g.pane == pane).unwrap().width;
        assert_eq!(width_of(PaneId(0)), 50, "the leaf side absorbs");
        assert_eq!(width_of(PaneId(1)), 30, "panes on the moved side share it");
        assert_eq!(width_of(PaneId(2)), 30);
    }

    #[test]
    fn geometry_of_a_single_pane_fills_the_window() {
        let tree = LayoutTree::leaf(PaneId(0));
        let geo = tree.geometry(0, 0, 80, 24);
        assert_eq!(geo.len(), 1);
        assert_eq!(
            geo[0],
            PaneGeometry {
                pane: PaneId(0),
                x: 0,
                y: 0,
                width: 80,
                height: 24
            }
        );
    }

    #[test]
    fn geometry_of_a_vertical_split_divides_width() {
        let mut tree = LayoutTree::leaf(PaneId(0));
        tree.split_pane(PaneId(0), PaneId(1), SplitDirection::Vertical, 0.5)
            .unwrap();
        let geo = tree.geometry(0, 0, 80, 24);
        assert_eq!(geo.len(), 2);
        assert_eq!(geo[0].pane, PaneId(0));
        assert_eq!(geo[0].x, 0);
        assert_eq!(geo[0].width, 40);
        assert_eq!(geo[0].height, 24);
        assert_eq!(geo[1].pane, PaneId(1));
        assert_eq!(geo[1].x, 40);
        assert_eq!(geo[1].width, 40);
        assert_eq!(geo[1].height, 24);
    }

    #[test]
    fn geometry_of_a_horizontal_split_divides_height() {
        let mut tree = LayoutTree::leaf(PaneId(0));
        tree.split_pane(PaneId(0), PaneId(1), SplitDirection::Horizontal, 0.25)
            .unwrap();
        let geo = tree.geometry(0, 0, 80, 24);
        assert_eq!(geo[0].pane, PaneId(0));
        assert_eq!(geo[0].y, 0);
        assert_eq!(geo[0].height, 6); // 24 * 0.25 = 6
        assert_eq!(geo[1].pane, PaneId(1));
        assert_eq!(geo[1].y, 6);
        assert_eq!(geo[1].height, 18);
    }

    #[test]
    fn geometry_of_nested_splits_produces_three_non_overlapping_panes() {
        let mut tree = LayoutTree::leaf(PaneId(0));
        tree.split_pane(PaneId(0), PaneId(1), SplitDirection::Vertical, 0.5)
            .unwrap();
        tree.split_pane(PaneId(1), PaneId(2), SplitDirection::Vertical, 0.5)
            .unwrap();
        let geo = tree.geometry(0, 0, 80, 24);
        assert_eq!(geo.len(), 3);
        // Widths sum to the total; no overlap (each starts where the
        // previous ended).
        let total_width: usize = geo.iter().map(|g| g.width).sum();
        assert_eq!(total_width, 80);
        assert_eq!(geo[0].x, 0);
        assert_eq!(geo[1].x, geo[0].x + geo[0].width);
        assert_eq!(geo[2].x, geo[1].x + geo[1].width);
    }

    #[test]
    fn render_of_a_single_pane_has_a_checksum_prefix_and_no_group() {
        let tree = LayoutTree::leaf(PaneId(0));
        assert_eq!(tree.render(0, 0, 89, 24), "0000,89x24,0,0,0");
    }

    #[test]
    fn render_of_a_vertical_split_uses_curly_braces() {
        let mut tree = LayoutTree::leaf(PaneId(0));
        tree.split_pane(PaneId(0), PaneId(1), SplitDirection::Vertical, 0.5)
            .unwrap();
        let rendered = tree.render(0, 0, 89, 24);
        assert!(rendered.starts_with("0000,89x24,0,0{"));
        assert!(rendered.ends_with('}'));
        assert_eq!(rendered, "0000,89x24,0,0{45x24,0,0,0,44x24,45,0,1}");
    }

    #[test]
    fn render_of_a_horizontal_split_uses_square_brackets() {
        let mut tree = LayoutTree::leaf(PaneId(0));
        tree.split_pane(PaneId(0), PaneId(1), SplitDirection::Horizontal, 0.5)
            .unwrap();
        let rendered = tree.render(0, 0, 89, 24);
        assert!(rendered.starts_with("0000,89x24,0,0["));
        assert!(rendered.ends_with(']'));
    }

    #[test]
    fn render_of_three_same_direction_splits_collapses_to_one_group() {
        // Split(Split(A,B,Vertical),C,Vertical) — three side-by-side panes —
        // must render as ONE {...} group with 3 children, not a nested
        // {...{...}} shape. This is the inverse of par-term's
        // rebuild_multi_split_to_binary.
        let mut tree = LayoutTree::leaf(PaneId(0));
        tree.split_pane(PaneId(0), PaneId(1), SplitDirection::Vertical, 0.5)
            .unwrap();
        tree.split_pane(PaneId(1), PaneId(2), SplitDirection::Vertical, 0.5)
            .unwrap();
        let rendered = tree.render(0, 0, 90, 24);

        // Exactly one '{' / one '}' — a nested rendering would have two of each.
        assert_eq!(rendered.matches('{').count(), 1, "rendered: {rendered}");
        assert_eq!(rendered.matches('}').count(), 1, "rendered: {rendered}");
        // Exact string: proves the collapse produced the right geometry, not
        // just the right punctuation — a comma count alone is satisfiable by
        // a flat-but-wrong rendering (bad offsets, bad widths, bad IDs).
        assert_eq!(
            rendered,
            "0000,90x24,0,0{45x24,0,0,0,23x24,45,0,1,22x24,68,0,2}"
        );
    }

    #[test]
    fn render_round_trips_through_a_ported_grammar_parser() {
        for tree in [
            LayoutTree::leaf(PaneId(0)),
            {
                let mut t = LayoutTree::leaf(PaneId(0));
                t.split_pane(PaneId(0), PaneId(1), SplitDirection::Vertical, 0.5)
                    .unwrap();
                t
            },
            {
                let mut t = LayoutTree::leaf(PaneId(0));
                t.split_pane(PaneId(0), PaneId(1), SplitDirection::Horizontal, 0.25)
                    .unwrap();
                t
            },
            {
                // Three-way collapse: the case Decision 1 exists for.
                let mut t = LayoutTree::leaf(PaneId(0));
                t.split_pane(PaneId(0), PaneId(1), SplitDirection::Vertical, 0.5)
                    .unwrap();
                t.split_pane(PaneId(1), PaneId(2), SplitDirection::Vertical, 0.5)
                    .unwrap();
                t
            },
            {
                // Mixed directions: an outer vertical split whose second
                // child is itself a horizontal split — no collapsing across
                // the direction change.
                let mut t = LayoutTree::leaf(PaneId(0));
                t.split_pane(PaneId(0), PaneId(1), SplitDirection::Vertical, 0.5)
                    .unwrap();
                t.split_pane(PaneId(1), PaneId(2), SplitDirection::Horizontal, 0.5)
                    .unwrap();
                t
            },
        ] {
            let expected_geo = tree.geometry(0, 0, 90, 24);
            let rendered = tree.render(0, 0, 90, 24);

            let parsed =
                ported_parser::TmuxLayout::parse(&rendered).expect("render() output parses");
            let mut parsed_panes = Vec::new();
            ported_parser::collect_panes(&parsed.root, &mut parsed_panes);
            parsed_panes.sort_by_key(|p| p.id);

            let mut expected: Vec<_> = expected_geo
                .iter()
                .map(|g| (g.pane.0, g.x, g.y, g.width, g.height))
                .collect();
            expected.sort_by_key(|g| g.0);

            assert_eq!(
                parsed_panes
                    .iter()
                    .map(|p| (p.id, p.x, p.y, p.width, p.height))
                    .collect::<Vec<_>>(),
                expected,
                "rendered: {rendered}"
            );
        }
    }

    /// A test-only port of `par-term-tmux`'s `TmuxLayout::parse`
    /// (`par-term-tmux/src/types.rs:166-284`), used ONLY to prove
    /// [`LayoutTree::render`] is self-consistent with a grammar parser that
    /// is not this crate's own code, without a reverse dependency on
    /// `par-term-tmux` (par-mux.md Phase 2 Task 2.2: the core cannot depend
    /// on `par-term-tmux`, which already depends on the core).
    ///
    /// This is a FIXTURE, not a second implementation: it never leaves
    /// `#[cfg(test)]`, and does not prove conformance with the real parser —
    /// a copy that drifts from `par-term-tmux/src/types.rs` still agrees
    /// with itself. The test that actually proves conformance is the
    /// cross-repo integration test tracked on the `par-term` project
    /// (kanban `01a0c5c74485730188f8a798fce521a1`), which calls this crate's
    /// real `LayoutTree::render()` into the real `TmuxLayout::parse`.
    mod ported_parser {
        #[derive(Debug)]
        pub struct TmuxLayout {
            pub root: LayoutNode,
        }

        #[derive(Debug)]
        pub enum LayoutNode {
            Pane {
                id: u32,
                width: usize,
                height: usize,
                x: usize,
                y: usize,
            },
            HorizontalSplit {
                children: Vec<LayoutNode>,
            },
            VerticalSplit {
                children: Vec<LayoutNode>,
            },
        }

        pub struct ParsedPane {
            pub id: u32,
            pub x: usize,
            pub y: usize,
            pub width: usize,
            pub height: usize,
        }

        pub fn collect_panes(node: &LayoutNode, out: &mut Vec<ParsedPane>) {
            match node {
                LayoutNode::Pane {
                    id,
                    width,
                    height,
                    x,
                    y,
                } => out.push(ParsedPane {
                    id: *id,
                    x: *x,
                    y: *y,
                    width: *width,
                    height: *height,
                }),
                LayoutNode::HorizontalSplit { children }
                | LayoutNode::VerticalSplit { children } => {
                    for child in children {
                        collect_panes(child, out);
                    }
                }
            }
        }

        impl TmuxLayout {
            pub fn parse(layout_str: &str) -> Option<Self> {
                let layout_str = layout_str.trim();
                let layout_str = if let Some(comma_idx) = layout_str.find(',') {
                    if comma_idx == 4 && layout_str[..4].chars().all(|c| c.is_ascii_hexdigit()) {
                        &layout_str[5..]
                    } else {
                        layout_str
                    }
                } else {
                    layout_str
                };
                if layout_str.is_empty() {
                    return None;
                }
                let (node, _) = Self::parse_node(layout_str)?;
                Some(Self { root: node })
            }

            fn parse_node(s: &str) -> Option<(LayoutNode, &str)> {
                let (width, s) = Self::parse_number(s)?;
                let s = s.strip_prefix('x')?;
                let (height, s) = Self::parse_number(s)?;
                let s = s.strip_prefix(',')?;
                let (x, s) = Self::parse_number(s)?;
                let s = s.strip_prefix(',')?;
                let (y, s) = Self::parse_number(s)?;

                if let Some(rest) = s.strip_prefix('{') {
                    let (children, rest) = Self::parse_children(rest, '}')?;
                    Some((LayoutNode::VerticalSplit { children }, rest))
                } else if let Some(rest) = s.strip_prefix('[') {
                    let (children, rest) = Self::parse_children(rest, ']')?;
                    Some((LayoutNode::HorizontalSplit { children }, rest))
                } else if let Some(rest) = s.strip_prefix(',') {
                    let (id, rest) = Self::parse_number(rest)?;
                    Some((
                        LayoutNode::Pane {
                            id: id as u32,
                            width,
                            height,
                            x,
                            y,
                        },
                        rest,
                    ))
                } else {
                    None
                }
            }

            fn parse_children(s: &str, end_char: char) -> Option<(Vec<LayoutNode>, &str)> {
                let mut children = Vec::new();
                let mut remaining = s;
                loop {
                    let (child, rest) = Self::parse_node(remaining)?;
                    children.push(child);
                    remaining = rest;
                    if remaining.starts_with(end_char) {
                        return Some((children, &remaining[1..]));
                    } else if remaining.starts_with(',') {
                        remaining = &remaining[1..];
                    } else {
                        return None;
                    }
                }
            }

            fn parse_number(s: &str) -> Option<(usize, &str)> {
                let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
                if end == 0 {
                    return None;
                }
                let num = s[..end].parse().ok()?;
                Some((num, &s[end..]))
            }
        }
    }
    fn preset_geo(n: usize, preset: LayoutPreset) -> Vec<PaneGeometry> {
        let ids: Vec<PaneId> = (0..n as u32).map(PaneId).collect();
        let tree = LayoutTree::for_preset(&ids, preset);
        assert_eq!(tree.pane_ids(), ids, "leaf order is preserved");
        tree.geometry(0, 0, 80, 24)
    }

    const ALL_PRESETS: [LayoutPreset; 5] = [
        LayoutPreset::EvenHorizontal,
        LayoutPreset::EvenVertical,
        LayoutPreset::MainHorizontal,
        LayoutPreset::MainVertical,
        LayoutPreset::Tiled,
    ];

    #[test]
    fn preset_even_horizontal_is_one_row() {
        let geo = preset_geo(4, LayoutPreset::EvenHorizontal);
        assert_eq!(geo.len(), 4);
        for g in &geo {
            assert_eq!((g.y, g.height), (0, 24));
            assert!((19..=21).contains(&g.width), "width {}", g.width);
        }
    }

    #[test]
    fn preset_even_vertical_is_one_column() {
        let geo = preset_geo(4, LayoutPreset::EvenVertical);
        assert_eq!(geo.len(), 4);
        for g in &geo {
            assert_eq!((g.x, g.width), (0, 80));
            assert!((5..=7).contains(&g.height), "height {}", g.height);
        }
    }

    #[test]
    fn preset_tiled_grid_shapes() {
        let rows_of = |n: usize| {
            let geo = preset_geo(n, LayoutPreset::Tiled);
            let mut ys: Vec<usize> = geo.iter().map(|g| g.y).collect();
            ys.dedup();
            ys.iter()
                .map(|y| geo.iter().filter(|g| g.y == *y).count())
                .collect::<Vec<_>>()
        };
        assert_eq!(rows_of(2), vec![1, 1]);
        assert_eq!(rows_of(3), vec![2, 1]);
        assert_eq!(rows_of(5), vec![2, 2, 1]);
        assert_eq!(rows_of(9), vec![3, 3, 3]);
        let geo = preset_geo(3, LayoutPreset::Tiled);
        assert_eq!(geo[2].width, 80, "lone last-row pane takes the full row");
        let geo = preset_geo(5, LayoutPreset::Tiled);
        assert_eq!(geo[4].width, 80, "lone third-row pane takes the full row");
    }

    #[test]
    fn preset_main_horizontal_top_main_bottom_row() {
        let geo = preset_geo(4, LayoutPreset::MainHorizontal);
        assert_eq!((geo[0].y, geo[0].width, geo[0].height), (0, 80, 16));
        for g in &geo[1..] {
            assert_eq!((g.y, g.height), (16, 8));
            assert!((26..=27).contains(&g.width), "width {}", g.width);
        }
    }

    #[test]
    fn preset_main_vertical_left_main_right_column() {
        let geo = preset_geo(4, LayoutPreset::MainVertical);
        assert_eq!((geo[0].x, geo[0].width, geo[0].height), (0, 53, 24));
        for g in &geo[1..] {
            assert_eq!((g.x, g.width), (53, 27));
            assert_eq!(g.height, 8);
        }
    }

    #[test]
    fn preset_preserves_minimum_pane_size() {
        for g in preset_geo(9, LayoutPreset::EvenHorizontal) {
            assert!(g.width >= 1, "width {}", g.width);
        }
    }

    #[test]
    fn preset_covers_full_extent() {
        for preset in ALL_PRESETS {
            for n in 1..=9 {
                let geo = preset_geo(n, preset);
                let area: usize = geo.iter().map(|g| g.width * g.height).sum();
                assert_eq!(area, 80 * 24, "{} n={n}", preset.name());
                for (i, a) in geo.iter().enumerate() {
                    assert!(a.x + a.width <= 80 && a.y + a.height <= 24);
                    for b in &geo[i + 1..] {
                        let disjoint = a.x + a.width <= b.x
                            || b.x + b.width <= a.x
                            || a.y + a.height <= b.y
                            || b.y + b.height <= a.y;
                        assert!(disjoint, "{} n={n} overlap {a:?} {b:?}", preset.name());
                    }
                }
            }
        }
    }

    #[test]
    fn preset_name_parse_round_trip() {
        for preset in ALL_PRESETS {
            assert_eq!(LayoutPreset::parse(preset.name()), Some(preset));
        }
        assert_eq!(LayoutPreset::parse("bogus"), None);
    }

    #[test]
    fn the_divider_key_is_written_only_when_set_and_floors_at_one() {
        let divider = PaneChrome {
            divider: true,
            ..PaneChrome::default()
        };
        let wire = "border=0,gap=0,gutter=0,divider=1";
        assert_eq!(divider.to_wire(), wire);
        assert_eq!(PaneChrome::parse_wire(wire), Ok(divider));
        assert_eq!(PaneChrome::default().to_wire(), "border=0,gap=0,gutter=0");
        assert_eq!(divider.merge(PaneChrome::default()), divider);
        assert_eq!(divider.pty_size_beside(10, 5, true, true), (9, 4));
        assert_eq!(divider.pty_size_beside(1, 1, true, true), (1, 1));
        assert_eq!(divider.pty_size(10, 5), (10, 5));
    }
}
