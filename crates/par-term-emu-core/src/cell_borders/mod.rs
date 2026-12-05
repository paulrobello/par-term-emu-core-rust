//! Cell border protocol: data model, payload parser and interned store.
//!
//! Cell borders are thin, styled lines drawn on the edges and centrelines of
//! terminal cells without spending a character position. A cell carries a
//! [`BorderSet`](crate::cell_borders::BorderSet): twelve segments with their
//! [`BorderStroke`](crate::cell_borders::BorderStroke), eight joint flags, an
//! outside colour and a radius. The wire protocol is a DCS string,
//! `DCS 1 + b cell-border;OP[;FIELD]* ST`, parsed by
//! [`parse_cell_border`](crate::cell_borders::parse_cell_border) into a
//! [`CellBorderCommand`](crate::cell_borders::CellBorderCommand). Cells refer
//! to sets by a `u32` id from the
//! [`BorderStore`](crate::cell_borders::BorderStore), where 0 means no
//! borders.
//!
//! This module is pure data: it depends on no `Terminal` or grid type and
//! changes no terminal behaviour. Shared-edge resolution
//! ([`resolve_shared_edges`](crate::cell_borders::resolve_shared_edges)) is
//! the one piece of geometry that belongs with the data model, because it
//! decides which strokes a cell draws from the sets alone.
//! [`border_geometry`](crate::cell_borders::border_geometry) turns a set and
//! its neighbours into the rectangles every rasteriser draws; it too is a
//! pure function of its inputs.
//!
//! The protocol is draft version 1 (joshka/ghostty branch `cell-borders`,
//! `specs/cell-border-protocol.md`). The framing is isolated in
//! [`parse_cell_border`](crate::cell_borders::parse_cell_border) and the
//! advertised feature list is a value
//! ([`CellBorderFeatures`](crate::cell_borders::CellBorderFeatures)), so a
//! change to the draft touches one module.

mod encode;
mod geometry;
mod parse;
mod store;

#[cfg(test)]
mod geometry_tests;

pub use encode::{
    encode_paint, encode_pen_reset, encode_pen_transition, encode_set, exact_wide_pen,
    pen_transition_is_lossy, wide_pen, wide_variants,
};
pub use geometry::{
    border_geometry, BorderLayer, BorderNeighbors, BorderPaint, BorderRect, DEFAULT_RADIUS,
    MAX_CELL_PIXELS,
};
pub use parse::parse_cell_border;
pub use store::{BorderStore, BorderStoreError};

use std::convert::Infallible;
use std::fmt;
use std::str::FromStr;

use bitflags::bitflags;

/// The highest protocol version this module understands, reported by the
/// capability reply (`cell-border;ok;VERSION;FEATURES`).
pub const CELL_BORDER_VERSION: u8 = 1;

/// The DCS payload namespace every command starts with.
pub const CELL_BORDER_NAMESPACE: &str = "cell-border";

/// A `cell-border` DCS payload longer than this is ignored whole. The parser
/// enforces it on the body it is given, so a caller that buffers payloads
/// can also drop a longer one before parsing without changing the outcome.
///
/// cap: Bytes of one `cell-border` DCS payload (the body between `ESC P 1 + b` and `ST`) the parser accepts; a longer payload is ignored whole.
pub const MAX_CELL_BORDER_PAYLOAD_BYTES: usize = 256;

/// A terminal interns every distinct border set its cells carry. The table is
/// capped so an application that computes a new colour per cell per frame
/// cannot grow it without bound: when full, a command that needs a new set
/// is refused and existing sets keep working.
///
/// cap: Distinct border sets one `BorderStore` interns (ids run 1..=MAX_BORDER_SETS); past it a new set is refused and nothing changes.
pub const MAX_BORDER_SETS: u32 = 65_535;

bitflags! {
    /// The twelve segments of a cell, in bit order: two halves of each outer
    /// edge (bits 0..=7) and four centre arms (bits 8..=11). A full edge is two
    /// halves, not a separate slot.
    ///
    /// ```text
    ///                  TOP_LEFT       TOP_RIGHT
    ///               +--------------+--------------+
    ///      LEFT_TOP |              |              | RIGHT_TOP
    ///               |            V_TOP            |
    ///               +--- H_LEFT ---+--- H_RIGHT --+
    ///               |          V_BOTTOM           |
    ///   LEFT_BOTTOM |              |              | RIGHT_BOTTOM
    ///               +--------------+--------------+
    ///                 BOTTOM_LEFT    BOTTOM_RIGHT
    /// ```
    ///
    /// `▘` is outlined by `TOP_LEFT | LEFT_TOP | H_LEFT | V_TOP` (mask 1345).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
    pub struct BorderSegments: u16 {
        /// Left half of the top edge (bit 0, mask 1).
        const TOP_LEFT = 1 << 0;
        /// Right half of the top edge (bit 1, mask 2).
        const TOP_RIGHT = 1 << 1;
        /// Upper half of the right edge (bit 2, mask 4).
        const RIGHT_TOP = 1 << 2;
        /// Lower half of the right edge (bit 3, mask 8).
        const RIGHT_BOTTOM = 1 << 3;
        /// Left half of the bottom edge (bit 4, mask 16).
        const BOTTOM_LEFT = 1 << 4;
        /// Right half of the bottom edge (bit 5, mask 32).
        const BOTTOM_RIGHT = 1 << 5;
        /// Upper half of the left edge (bit 6, mask 64).
        const LEFT_TOP = 1 << 6;
        /// Lower half of the left edge (bit 7, mask 128).
        const LEFT_BOTTOM = 1 << 7;
        /// Left arm of the horizontal centreline (bit 8, mask 256).
        const H_LEFT = 1 << 8;
        /// Right arm of the horizontal centreline (bit 9, mask 512).
        const H_RIGHT = 1 << 9;
        /// Upper arm of the vertical centreline (bit 10, mask 1024).
        const V_TOP = 1 << 10;
        /// Lower arm of the vertical centreline (bit 11, mask 2048).
        const V_BOTTOM = 1 << 11;

        /// Both halves of the top edge (mask 3).
        const TOP = Self::TOP_LEFT.bits() | Self::TOP_RIGHT.bits();
        /// Both halves of the right edge (mask 12).
        const RIGHT = Self::RIGHT_TOP.bits() | Self::RIGHT_BOTTOM.bits();
        /// Both halves of the bottom edge (mask 48).
        const BOTTOM = Self::BOTTOM_LEFT.bits() | Self::BOTTOM_RIGHT.bits();
        /// Both halves of the left edge (mask 192).
        const LEFT = Self::LEFT_TOP.bits() | Self::LEFT_BOTTOM.bits();
        /// Every outer edge segment (mask 255).
        const OUTLINE = Self::TOP.bits() | Self::RIGHT.bits() | Self::BOTTOM.bits() | Self::LEFT.bits();
        /// Both arms of the horizontal centreline (mask 768).
        const HORIZONTAL = Self::H_LEFT.bits() | Self::H_RIGHT.bits();
        /// Both arms of the vertical centreline (mask 3072).
        const VERTICAL = Self::V_TOP.bits() | Self::V_BOTTOM.bits();
        /// Every segment (mask 4095).
        const ALL = Self::OUTLINE.bits() | Self::HORIZONTAL.bits() | Self::VERTICAL.bits();
    }
}

bitflags! {
    /// The eight joint flags of a cell: a set bit makes the corner rounded
    /// instead of square. Each flag names the quadrant that lies inside its own
    /// cell, so a widget can round all four of its corners without writing to
    /// its neighbours. Four flags sit at the cell's corners (group
    /// [`CORNERS`](Self::CORNERS)) and four at its centre (group
    /// [`CENTER`](Self::CENTER)).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
    pub struct BorderJoints: u8 {
        /// Joins `TOP_LEFT` and `LEFT_TOP` (bit 0, mask 1).
        const CORNER_TOP_LEFT = 1 << 0;
        /// Joins `TOP_RIGHT` and `RIGHT_TOP` (bit 1, mask 2).
        const CORNER_TOP_RIGHT = 1 << 1;
        /// Joins `BOTTOM_RIGHT` and `RIGHT_BOTTOM` (bit 2, mask 4).
        const CORNER_BOTTOM_RIGHT = 1 << 2;
        /// Joins `BOTTOM_LEFT` and `LEFT_BOTTOM` (bit 3, mask 8).
        const CORNER_BOTTOM_LEFT = 1 << 3;
        /// Joins `V_TOP` and `H_RIGHT` (bit 4, mask 16).
        const CENTER_TOP_RIGHT = 1 << 4;
        /// Joins `H_RIGHT` and `V_BOTTOM` (bit 5, mask 32).
        const CENTER_BOTTOM_RIGHT = 1 << 5;
        /// Joins `V_BOTTOM` and `H_LEFT` (bit 6, mask 64).
        const CENTER_BOTTOM_LEFT = 1 << 6;
        /// Joins `H_LEFT` and `V_TOP` (bit 7, mask 128).
        const CENTER_TOP_LEFT = 1 << 7;

        /// The four corner joints (mask 15).
        const CORNERS = Self::CORNER_TOP_LEFT.bits()
            | Self::CORNER_TOP_RIGHT.bits()
            | Self::CORNER_BOTTOM_RIGHT.bits()
            | Self::CORNER_BOTTOM_LEFT.bits();
        /// The four centre joints (mask 240).
        const CENTER = Self::CENTER_TOP_RIGHT.bits()
            | Self::CENTER_BOTTOM_RIGHT.bits()
            | Self::CENTER_BOTTOM_LEFT.bits()
            | Self::CENTER_TOP_LEFT.bits();
    }
}

/// How a stroke is drawn within its width.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum BorderStyle {
    /// One line, the full width (the `style` default).
    #[default]
    Solid,
    /// Two parallel lines with a gap between them.
    Double,
    /// One dash per half segment, covering its middle half.
    Dashed,
    /// One square dot per half segment, at its middle.
    Dotted,
}

/// The colour of a stroke. Palette and default colours are resolved when
/// drawing, so they follow theme changes; they never depend on the cell's
/// SGR colours.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum BorderColor {
    /// The terminal's default foreground colour (`fg`).
    #[default]
    DefaultFg,
    /// An opaque 24-bit RGB value, `0xRRGGBB`.
    Rgb(u32),
    /// A palette index, 0..=255 (`pN`).
    Palette(u8),
}

/// The colour filling the corner a rounded joint cuts off, from the joint
/// operations' `outside` extension field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum BorderOutside {
    /// Arcs never change cell backgrounds.
    #[default]
    None,
    /// An opaque 24-bit RGB value, `0xRRGGBB`.
    Rgb(u32),
    /// A palette index, 0..=255.
    Palette(u8),
    /// The terminal's default background, resolved at draw time.
    DefaultBg,
}

/// The style of one segment: a segment either has a stroke or is absent.
///
/// `width == 0` means absent; the canonical absent stroke is
/// [`BorderStroke::EMPTY`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BorderStroke {
    /// Total thickness in 1/256 of the cell width, measured against the cell
    /// width for both orientations: 0 means the segment is absent, otherwise
    /// 1..=64.
    pub width: u8,
    /// The stroke's colour.
    pub color: BorderColor,
    /// Placement: `true` centres the stroke on the cell edge (PLACEMENT 1),
    /// `false` keeps it inside the cell (PLACEMENT 0). Centre arms are
    /// always centred on the cell's centrelines regardless.
    pub centered: bool,
    /// Layer: `true` draws above text (LAYER 1), `false` below text (LAYER 0).
    pub above: bool,
    /// Shared-edge precedence from the `priority` extension field, 0..=15;
    /// higher wins.
    pub priority: u8,
    /// Line style within the width.
    pub style: BorderStyle,
}

impl BorderStroke {
    /// The absent stroke: every segment without a stroke holds this value.
    pub const EMPTY: Self = Self {
        width: 0,
        color: BorderColor::DefaultFg,
        centered: false,
        above: false,
        priority: 0,
        style: BorderStyle::Solid,
    };

    /// Whether the segment carrying this stroke draws anything.
    pub fn is_absent(&self) -> bool {
        self.width == 0
    }
}

/// A cell's complete border state: the twelve strokes in segment-bit order,
/// the eight joint flags, one outside colour and one radius shared by all of
/// the cell's rounded joints.
///
/// An absent segment is [`BorderStroke::EMPTY`]. [`BorderStore::intern`]
/// stores a set exactly as given, so a hand-built set whose absent strokes
/// differ from `EMPTY` in another field is a distinct, non-empty set that
/// draws nothing. Build sets with `EMPTY` for absent segments; everything
/// the parser produces already does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BorderSet {
    /// The strokes in segment-bit order: `strokes[i]` is the stroke of
    /// [`BorderSegments`] bit `i`.
    pub strokes: [BorderStroke; 12],
    /// The joint flags; a set bit is a rounded joint. All start square.
    pub joints: BorderJoints,
    /// The colour filling the corner a rounded joint cuts off.
    pub outside: BorderOutside,
    /// Corner radius in 1/256 of the cell width: 0 means the terminal
    /// default (the spec recommends 128, half the cell width), otherwise
    /// 1..=256.
    pub radius: u16,
}

impl BorderSet {
    /// The set with no strokes, square joints, no outside colour and the
    /// default radius. Id 0 in the [`BorderStore`] always means this value.
    pub const EMPTY: Self = Self {
        strokes: [BorderStroke::EMPTY; 12],
        joints: BorderJoints::empty(),
        outside: BorderOutside::None,
        radius: 0,
    };

    /// The stroke on `segment` (its lowest set bit), or
    /// [`BorderStroke::EMPTY`] when the segment is absent or `segment` is
    /// empty.
    pub fn stroke(&self, segment: BorderSegments) -> BorderStroke {
        self.strokes
            .get(segment.bits().trailing_zeros() as usize)
            .copied()
            .unwrap_or(BorderStroke::EMPTY)
    }

    /// Give every segment in `mask` the stroke `stroke`; an absent stroke
    /// clears them.
    pub fn set_stroke(&mut self, mask: BorderSegments, stroke: BorderStroke) {
        for (bit, slot) in self.strokes.iter_mut().enumerate() {
            if mask.contains(BorderSegments::from_bits_truncate(1u16 << bit)) {
                *slot = stroke;
            }
        }
    }

    /// Whether the set has no strokes, no rounded joints, no outside colour
    /// and the default radius (it equals [`BorderSet::EMPTY`]).
    pub fn is_empty(&self) -> bool {
        *self == Self::EMPTY
    }
}

/// One change to a border set, carried by a pen or rectangle command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum BorderChange {
    /// Give every selected segment the stroke; an absent stroke (width 0)
    /// clears the selected segments.
    Segments {
        /// The segments to change.
        mask: BorderSegments,
        /// The stroke they get; [`BorderStroke::EMPTY`] clears them.
        stroke: BorderStroke,
    },
    /// Round (`round` is `true`) or square the selected joints, and set the
    /// outside colour and the radius when given. A joint operation without
    /// `outside` or `radius` leaves the stored value unchanged.
    Joints {
        /// The joints to change.
        mask: BorderJoints,
        /// `true` rounds the selected joints, `false` squares them.
        round: bool,
        /// The outside colour to store, when the command gave one.
        outside: Option<BorderOutside>,
        /// The radius to store (1..=256), when the command gave one.
        radius: Option<u16>,
    },
}

/// One parsed `cell-border` command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum CellBorderCommand {
    /// `q`: the capability query.
    Query,
    /// `pen`, `pen-clear`, `pen-round`, `pen-square`: change the cursor's pen.
    Pen(BorderChange),
    /// `set`, `clear`, `round`, `square`: change every cell of the rectangle
    /// `rows` tall and `cols` wide whose top-left cell is at the cursor.
    Paint {
        /// The change applied to each cell in the rectangle.
        change: BorderChange,
        /// Rectangle height from the cursor, 1..=65535.
        rows: u16,
        /// Rectangle width from the cursor, 1..=65535.
        cols: u16,
    },
}

bitflags! {
    /// The optional features a terminal may report in its capability reply.
    /// Version 1 terminals report at least [`PEN`](Self::PEN),
    /// [`RECT`](Self::RECT), [`HALF`](Self::HALF), [`CENTER`](Self::CENTER) and
    /// [`PALETTE`](Self::PALETTE). The list is a value an embedder sets, not a
    /// constant: a surface advertises only what its active renderer can draw.
    ///
    /// The [`Display`](fmt::Display) implementation writes the spec's
    /// comma-separated list in canonical order; [`FromStr`] reads one and ignores
    /// names it does not know.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
    pub struct CellBorderFeatures: u16 {
        /// `pen` and `pen-clear`.
        const PEN = 1 << 0;
        /// `set` and `clear`.
        const RECT = 1 << 1;
        /// Half outer edges, bits 0..=7 individually.
        const HALF = 1 << 2;
        /// Centreline arms, bits 8..=11.
        const CENTER = 1 << 3;
        /// `pN` and `fg` colours.
        const PALETTE = 1 << 4;
        /// The `style` key: double, dashed and dotted lines.
        const STYLE = 1 << 5;
        /// The joint operations: rounded corners and forks.
        const ROUND = 1 << 6;
        /// The `priority` key for shared edges.
        const PRIORITY = 1 << 7;
        /// The `outside` key: filling the corner a rounded joint cuts off.
        const OUTSIDE = 1 << 8;
        /// The `radius` key: the arc radius of rounded joints.
        const RADIUS = 1 << 9;

        /// The five features every version 1 terminal reports.
        const REQUIRED = Self::PEN.bits()
            | Self::RECT.bits()
            | Self::HALF.bits()
            | Self::CENTER.bits()
            | Self::PALETTE.bits();
        /// Every feature this module knows.
        const ALL = Self::REQUIRED.bits()
            | Self::STYLE.bits()
            | Self::ROUND.bits()
            | Self::PRIORITY.bits()
            | Self::OUTSIDE.bits()
            | Self::RADIUS.bits();
    }
}

/// The feature names in the order the reference terminal reports them. The
/// spec lists `style` before `priority` but fixes no order for the reply.
const FEATURE_NAMES: [(CellBorderFeatures, &str); 10] = [
    (CellBorderFeatures::PEN, "pen"),
    (CellBorderFeatures::RECT, "rect"),
    (CellBorderFeatures::HALF, "half"),
    (CellBorderFeatures::CENTER, "center"),
    (CellBorderFeatures::PALETTE, "palette"),
    (CellBorderFeatures::PRIORITY, "priority"),
    (CellBorderFeatures::STYLE, "style"),
    (CellBorderFeatures::ROUND, "round"),
    (CellBorderFeatures::OUTSIDE, "outside"),
    (CellBorderFeatures::RADIUS, "radius"),
];

impl fmt::Display for CellBorderFeatures {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut first = true;
        for (feature, name) in FEATURE_NAMES {
            if self.contains(feature) {
                if !first {
                    f.write_str(",")?;
                }
                f.write_str(name)?;
                first = false;
            }
        }
        Ok(())
    }
}

impl FromStr for CellBorderFeatures {
    type Err = Infallible;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut features = Self::empty();
        for name in s.split(',') {
            if let Some((feature, _)) = FEATURE_NAMES.iter().find(|(_, known)| *known == name) {
                features |= *feature;
            }
        }
        Ok(features)
    }
}

/// `[own right or bottom segment, the neighbour's segment on the same
/// physical edge]`: the right neighbour's left halves and the lower
/// neighbour's top halves.
const SHARED_RIGHT: [(BorderSegments, BorderSegments); 2] = [
    (BorderSegments::RIGHT_TOP, BorderSegments::LEFT_TOP),
    (BorderSegments::RIGHT_BOTTOM, BorderSegments::LEFT_BOTTOM),
];
const SHARED_BELOW: [(BorderSegments, BorderSegments); 2] = [
    (BorderSegments::BOTTOM_LEFT, BorderSegments::TOP_LEFT),
    (BorderSegments::BOTTOM_RIGHT, BorderSegments::TOP_RIGHT),
];

/// Whether two strokes compete for one shared edge: both present and both
/// centred. Inside strokes never merge.
fn shared_edge_conflict(first: BorderStroke, second: BorderStroke) -> bool {
    first.width != 0 && second.width != 0 && first.centered && second.centered
}

/// Whether the left or upper cell's stroke wins a shared edge against the
/// right or lower cell's: higher priority, then wider. On a tie the right or
/// lower cell wins, so this returns `false`.
fn shared_edge_first_wins(first: BorderStroke, second: BorderStroke) -> bool {
    if first.priority != second.priority {
        first.priority > second.priority
    } else {
        first.width > second.width
    }
}

/// The twelve strokes this cell actually draws: its own set with every
/// centred stroke removed that loses a shared edge to a neighbour.
///
/// A cell's right edge and its right neighbour's left edge are one line, as
/// are a bottom edge and the top edge of the cell below. When both cells
/// have a centred stroke on the matching half segment, one is drawn: the
/// higher priority, then the wider, then the right-hand or lower cell. The
/// winning stroke keeps its own style and colour. Inside strokes never merge,
/// and a centred and an inside stroke on the same edge both draw.
///
/// Merging happens only when drawing: no set is changed, and the result
/// never depends on the order cells were written in.
pub fn resolve_shared_edges(
    set: BorderSet,
    left: Option<BorderSet>,
    right: Option<BorderSet>,
    above: Option<BorderSet>,
    below: Option<BorderSet>,
) -> [BorderStroke; 12] {
    let mut out = set.strokes;
    for (own, neighbour) in SHARED_RIGHT {
        if let Some(right) = right {
            let (mine, theirs) = (set.stroke(own), right.stroke(neighbour));
            if shared_edge_conflict(mine, theirs) && !shared_edge_first_wins(mine, theirs) {
                out[bit_index(own)] = BorderStroke::EMPTY;
            }
        }
        if let Some(left) = left {
            let (theirs, mine) = (left.stroke(own), set.stroke(neighbour));
            if shared_edge_conflict(theirs, mine) && shared_edge_first_wins(theirs, mine) {
                out[bit_index(neighbour)] = BorderStroke::EMPTY;
            }
        }
    }
    for (own, neighbour) in SHARED_BELOW {
        if let Some(below) = below {
            let (mine, theirs) = (set.stroke(own), below.stroke(neighbour));
            if shared_edge_conflict(mine, theirs) && !shared_edge_first_wins(mine, theirs) {
                out[bit_index(own)] = BorderStroke::EMPTY;
            }
        }
        if let Some(above) = above {
            let (theirs, mine) = (above.stroke(own), set.stroke(neighbour));
            if shared_edge_conflict(theirs, mine) && shared_edge_first_wins(theirs, mine) {
                out[bit_index(neighbour)] = BorderStroke::EMPTY;
            }
        }
    }
    out
}

/// The bit position of a single-segment flag.
fn bit_index(segment: BorderSegments) -> usize {
    segment.bits().trailing_zeros() as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    fn centered(width: u8) -> BorderStroke {
        BorderStroke {
            width,
            centered: true,
            ..BorderStroke::EMPTY
        }
    }

    #[test]
    fn segment_and_joint_groups_match_the_spec_tables() {
        assert_eq!(BorderSegments::TOP.bits(), 3);
        assert_eq!(BorderSegments::RIGHT.bits(), 12);
        assert_eq!(BorderSegments::BOTTOM.bits(), 48);
        assert_eq!(BorderSegments::LEFT.bits(), 192);
        assert_eq!(BorderSegments::OUTLINE.bits(), 255);
        assert_eq!(BorderSegments::HORIZONTAL.bits(), 768);
        assert_eq!(BorderSegments::VERTICAL.bits(), 3072);
        assert_eq!(BorderSegments::ALL.bits(), 4095);
        assert_eq!(BorderJoints::CORNERS.bits(), 15);
        assert_eq!(BorderJoints::CENTER.bits(), 240);
        assert_eq!(BorderSegments::H_LEFT.bits(), 256);
        assert_eq!(BorderSegments::V_BOTTOM.bits(), 2048);
    }

    #[test]
    fn border_set_stroke_accessors() {
        let mut set = BorderSet::EMPTY;
        assert!(set.is_empty());
        assert!(set.stroke(BorderSegments::TOP_LEFT).is_absent());
        set.set_stroke(BorderSegments::TOP, centered(16));
        assert_eq!(set.stroke(BorderSegments::TOP_LEFT), centered(16));
        assert_eq!(set.stroke(BorderSegments::TOP_RIGHT), centered(16));
        assert!(set.stroke(BorderSegments::H_LEFT).is_absent());
        assert!(!set.is_empty());
        set.set_stroke(BorderSegments::TOP_LEFT, BorderStroke::EMPTY);
        assert!(set.stroke(BorderSegments::TOP_LEFT).is_absent());
        assert_eq!(set.stroke(BorderSegments::TOP_RIGHT), centered(16));
    }

    #[test]
    fn full_feature_list_matches_the_reference_reply() {
        // The reference terminal's reply, byte for byte (borders.zig).
        let reply = format!(
            "\x1bP1+b{CELL_BORDER_NAMESPACE};ok;{CELL_BORDER_VERSION};{}\x1b\\",
            CellBorderFeatures::ALL
        );
        assert_eq!(
            reply,
            "\x1bP1+bcell-border;ok;1;pen,rect,half,center,palette,priority,style,round,outside,radius\x1b\\"
        );
    }

    #[test]
    fn features_format_canonically_and_parse_ignoring_unknown_names() {
        assert_eq!(
            CellBorderFeatures::ALL.to_string(),
            "pen,rect,half,center,palette,priority,style,round,outside,radius"
        );
        assert_eq!(
            CellBorderFeatures::REQUIRED.to_string(),
            "pen,rect,half,center,palette"
        );
        assert_eq!(CellBorderFeatures::empty().to_string(), "");
        let parsed: CellBorderFeatures = "rect,center,pen,teleport,palette,half".parse().unwrap();
        assert_eq!(parsed, CellBorderFeatures::REQUIRED);
        assert_eq!(
            "pen,rect,half,center,palette,priority,style,round,outside,radius"
                .parse::<CellBorderFeatures>()
                .unwrap(),
            CellBorderFeatures::ALL
        );
        assert_eq!(
            "".parse::<CellBorderFeatures>().unwrap(),
            CellBorderFeatures::empty()
        );
        assert_eq!(
            "radius,pen".parse::<CellBorderFeatures>().unwrap(),
            CellBorderFeatures::PEN | CellBorderFeatures::RADIUS
        );
    }

    #[test]
    fn shared_edges_resolve_by_priority_width_then_right_and_bottom() {
        let plain = centered(16);
        let hot = BorderStroke {
            priority: 1,
            ..plain
        };
        let wide = centered(24);
        let mut right_edge = BorderSet::EMPTY;
        right_edge.set_stroke(BorderSegments::RIGHT, plain);
        let mut left_edge = BorderSet::EMPTY;
        left_edge.set_stroke(BorderSegments::LEFT, plain);

        // Tie: the right cell wins.
        assert_eq!(
            resolve_shared_edges(right_edge, None, Some(left_edge), None, None)[2].width,
            0
        );
        assert_eq!(
            resolve_shared_edges(left_edge, Some(right_edge), None, None, None)[6].width,
            16
        );

        // Priority beats position: a highlighted left pane keeps its edge.
        let mut hot_right = right_edge;
        hot_right.set_stroke(BorderSegments::RIGHT, hot);
        assert_eq!(
            resolve_shared_edges(hot_right, None, Some(left_edge), None, None)[2].priority,
            1
        );
        assert_eq!(
            resolve_shared_edges(left_edge, Some(hot_right), None, None, None)[6].width,
            0
        );

        // Width beats position; inside strokes never merge.
        let mut wide_bottom = BorderSet::EMPTY;
        wide_bottom.set_stroke(BorderSegments::BOTTOM_LEFT, wide);
        let mut top = BorderSet::EMPTY;
        top.set_stroke(BorderSegments::TOP_LEFT, plain);
        assert_eq!(
            resolve_shared_edges(wide_bottom, None, None, None, Some(top))[4].width,
            24
        );
        assert_eq!(
            resolve_shared_edges(top, None, None, Some(wide_bottom), None)[0].width,
            0
        );
        let mut inside = top;
        inside.set_stroke(
            BorderSegments::TOP_LEFT,
            BorderStroke {
                centered: false,
                ..plain
            },
        );
        assert_eq!(
            resolve_shared_edges(inside, None, None, Some(wide_bottom), None)[0].width,
            16
        );

        // Nothing merges without a neighbour, and the input set is untouched.
        assert_eq!(
            resolve_shared_edges(right_edge, None, None, None, None),
            right_edge.strokes
        );
        assert_eq!(
            resolve_shared_edges(right_edge, None, Some(left_edge), None, None)[3].width,
            0
        );
        assert!(right_edge.stroke(BorderSegments::RIGHT_TOP) == plain);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn serde_round_trips_a_populated_set() {
        let mut set = BorderSet::EMPTY;
        set.set_stroke(
            BorderSegments::OUTLINE,
            BorderStroke {
                width: 32,
                color: BorderColor::Rgb(0x80_c5b7),
                centered: true,
                above: false,
                priority: 3,
                style: BorderStyle::Double,
            },
        );
        set.set_stroke(
            BorderSegments::H_LEFT,
            BorderStroke {
                width: 4,
                color: BorderColor::Palette(7),
                above: true,
                style: BorderStyle::Dotted,
                ..BorderStroke::EMPTY
            },
        );
        set.set_stroke(
            BorderSegments::V_BOTTOM,
            BorderStroke {
                width: 64,
                color: BorderColor::DefaultFg,
                style: BorderStyle::Dashed,
                ..BorderStroke::EMPTY
            },
        );
        set.joints = BorderJoints::CORNERS | BorderJoints::CENTER_TOP_LEFT;
        set.outside = BorderOutside::Palette(9);
        set.radius = 96;

        let json = serde_json::to_string(&set).unwrap();
        assert_eq!(serde_json::from_str::<BorderSet>(&json).unwrap(), set);

        let change = BorderChange::Joints {
            mask: BorderJoints::CORNERS,
            round: true,
            outside: Some(BorderOutside::Rgb(0x1a_2b3c)),
            radius: Some(128),
        };
        let json = serde_json::to_string(&change).unwrap();
        assert_eq!(serde_json::from_str::<BorderChange>(&json).unwrap(), change);

        let command = CellBorderCommand::Paint {
            change: BorderChange::Segments {
                mask: BorderSegments::TOP,
                stroke: set.stroke(BorderSegments::TOP_LEFT),
            },
            rows: 5,
            cols: 20,
        };
        let json = serde_json::to_string(&command).unwrap();
        assert_eq!(
            serde_json::from_str::<CellBorderCommand>(&json).unwrap(),
            command
        );

        let json = serde_json::to_string(&CellBorderFeatures::ALL).unwrap();
        assert_eq!(
            serde_json::from_str::<CellBorderFeatures>(&json).unwrap(),
            CellBorderFeatures::ALL
        );
    }
}
