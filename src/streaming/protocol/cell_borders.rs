//! Cell border side channel: the wire shape of a border set, a bordered row,
//! and the update that carries them to a client that can draw borders.
//!
//! The server holds the exact per-cell border state of its terminal; a
//! client cannot track the `cell-border` pen from the byte stream alone.
//! These leaves mirror the core's `cell_borders` data model field for field
//! (see `docs/VT_SEQUENCES.md` "cell-border"), so a client draws from data,
//! never from sniffing bytes. Rows are viewport-relative and signed exactly
//! like [`DamageRange`](super::DamageRange) for the screen, with negative
//! numbers for the scrollback, so a client stores a row at `baseLineY + row`
//! once the bytes are applied.

use serde::{Deserialize, Serialize};

/// The twelve strokes of a set, in segment-bit order.
pub const BORDER_SEGMENT_COUNT: usize = 12;

/// A stroke's colour, or a rounded joint's outside colour. Palette and
/// default colours resolve at draw time against the theme, so they follow
/// theme changes.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(
    all(
        any(feature = "python", feature = "python-test"),
        feature = "streaming"
    ),
    derive(par_term_emu_derive::PyDictConvert)
)]
#[cfg_attr(feature = "streaming", derive(par_term_emu_derive::ProtoConvert))]
#[cfg_attr(
    feature = "streaming",
    proto(wire = "crate::streaming::proto::pb::CellBorderColor")
)]
pub struct BorderColorInfo {
    /// `default_fg`, `rgb`, `palette` for a stroke; an outside colour may
    /// also be `default_bg`. An unknown kind draws as `default_fg`.
    pub kind: String,
    /// `rgb`: `0xRRGGBB`; `palette`: 0..=255; unused otherwise.
    pub value: u32,
}

impl BorderColorInfo {
    /// The terminal's default foreground.
    pub const DEFAULT_FG: Self = Self {
        kind: String::new(),
        value: 0,
    };

    /// An opaque 24-bit colour.
    pub fn rgb(value: u32) -> Self {
        Self {
            kind: "rgb".to_string(),
            value,
        }
    }

    /// A palette index.
    pub fn palette(index: u8) -> Self {
        Self {
            kind: "palette".to_string(),
            value: u32::from(index),
        }
    }

    /// Whether the colour is the default foreground.
    pub fn is_default_fg(&self) -> bool {
        self.kind.is_empty() || self.kind == "default_fg"
    }
}

/// The style of one segment's stroke.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(
    all(
        any(feature = "python", feature = "python-test"),
        feature = "streaming"
    ),
    derive(par_term_emu_derive::PyDictConvert)
)]
#[cfg_attr(feature = "streaming", derive(par_term_emu_derive::ProtoConvert))]
#[cfg_attr(
    feature = "streaming",
    proto(wire = "crate::streaming::proto::pb::CellBorderStroke")
)]
pub struct BorderStrokeInfo {
    /// Total thickness in 1/256 of the cell width: 0 means the segment is
    /// absent, otherwise 1..=64.
    pub width: u16,
    /// The stroke's colour.
    #[cfg_attr(
        all(
            any(feature = "python", feature = "python-test"),
            feature = "streaming"
        ),
        pydict(nested)
    )]
    #[cfg_attr(
        feature = "streaming",
        proto(with = "crate::streaming::proto::wire::defaulted")
    )]
    pub color: BorderColorInfo,
    /// The stroke is centred on the cell edge (PLACEMENT 1).
    pub centered: bool,
    /// The stroke draws above text (LAYER 1).
    pub above: bool,
    /// Shared-edge precedence, 0..=15; higher wins.
    pub priority: u16,
    /// `solid`, `double`, `dashed` or `dotted`; an unknown style draws as
    /// `solid`.
    pub style: String,
}

impl BorderStrokeInfo {
    /// The absent stroke: every segment without a stroke holds this value.
    pub const EMPTY: Self = Self {
        width: 0,
        color: BorderColorInfo {
            kind: String::new(),
            value: 0,
        },
        centered: false,
        above: false,
        priority: 0,
        style: String::new(),
    };

    /// Whether the segment carrying this stroke draws anything.
    pub fn is_absent(&self) -> bool {
        self.width == 0
    }
}

/// A cell's complete border state: one entry of the terminal's border table.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(
    all(
        any(feature = "python", feature = "python-test"),
        feature = "streaming"
    ),
    derive(par_term_emu_derive::PyDictConvert)
)]
#[cfg_attr(feature = "streaming", derive(par_term_emu_derive::ProtoConvert))]
#[cfg_attr(
    feature = "streaming",
    proto(wire = "crate::streaming::proto::pb::CellBorderSet")
)]
pub struct BorderSetInfo {
    /// The twelve strokes in segment-bit order (`TOP_LEFT`, `TOP_RIGHT`,
    /// `RIGHT_TOP`, `RIGHT_BOTTOM`, `BOTTOM_LEFT`, `BOTTOM_RIGHT`,
    /// `LEFT_TOP`, `LEFT_BOTTOM`, `H_LEFT`, `H_RIGHT`, `V_TOP`, `V_BOTTOM`).
    #[cfg_attr(
        all(
            any(feature = "python", feature = "python-test"),
            feature = "streaming"
        ),
        pydict(nested(keep_empty))
    )]
    #[cfg_attr(
        feature = "streaming",
        proto(with = "crate::streaming::proto::wire::twelve_strokes")
    )]
    pub strokes: Vec<BorderStrokeInfo>,
    /// Rounded joints as a bit set: 1 `CORNER_TOP_LEFT`, 2 `CORNER_TOP_RIGHT`,
    /// 4 `CORNER_BOTTOM_RIGHT`, 8 `CORNER_BOTTOM_LEFT`, 16 `CENTER_TOP_RIGHT`,
    /// 32 `CENTER_BOTTOM_RIGHT`, 64 `CENTER_BOTTOM_LEFT`, 128
    /// `CENTER_TOP_LEFT`.
    pub joints: u16,
    /// The colour filling the corner a rounded joint cuts off; `None` leaves
    /// the cell background.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(
        all(
            any(feature = "python", feature = "python-test"),
            feature = "streaming"
        ),
        pydict(nested)
    )]
    pub outside: Option<BorderColorInfo>,
    /// Corner radius in 1/256 of the cell width: 0 is the terminal default,
    /// otherwise 1..=256.
    pub radius: u16,
}

impl BorderSetInfo {
    /// The set with no strokes: a client draws nothing for it.
    pub const EMPTY: Self = Self {
        strokes: Vec::new(),
        joints: 0,
        outside: None,
        radius: 0,
    };

    /// Whether a client draws anything for the set.
    pub fn is_empty(&self) -> bool {
        self.strokes.iter().all(BorderStrokeInfo::is_absent)
    }
}

/// One entry of the border table: the `border_id` space the cells refer to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(
    all(
        any(feature = "python", feature = "python-test"),
        feature = "streaming"
    ),
    derive(par_term_emu_derive::PyDictConvert)
)]
#[cfg_attr(feature = "streaming", derive(par_term_emu_derive::ProtoConvert))]
#[cfg_attr(
    feature = "streaming",
    proto(wire = "crate::streaming::proto::pb::CellBorderSetEntry")
)]
pub struct BorderSetEntry {
    /// The set's id; 0 is never a table entry (it means no borders).
    pub id: u32,
    /// The set.
    #[cfg_attr(
        all(
            any(feature = "python", feature = "python-test"),
            feature = "streaming"
        ),
        pydict(nested)
    )]
    #[cfg_attr(
        feature = "streaming",
        proto(with = "crate::streaming::proto::wire::empty_set")
    )]
    pub set: BorderSetInfo,
}

/// A run of consecutive cells sharing one border set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(
    all(
        any(feature = "python", feature = "python-test"),
        feature = "streaming"
    ),
    derive(par_term_emu_derive::PyDictConvert)
)]
#[cfg_attr(feature = "streaming", derive(par_term_emu_derive::ProtoConvert))]
#[cfg_attr(
    feature = "streaming",
    proto(wire = "crate::streaming::proto::pb::CellBorderRun")
)]
pub struct BorderRun {
    /// First column of the run, 0-based.
    pub col: u32,
    /// Number of cells in the run.
    pub len: u32,
    /// The border set id; never 0.
    pub set: u32,
}

/// The bordered cells of one row. A row replaces the client's whole border
/// state for that row: cells in no run have no borders, and a row with no
/// runs clears the row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(
    all(
        any(feature = "python", feature = "python-test"),
        feature = "streaming"
    ),
    derive(par_term_emu_derive::PyDictConvert)
)]
#[cfg_attr(feature = "streaming", derive(par_term_emu_derive::ProtoConvert))]
#[cfg_attr(
    feature = "streaming",
    proto(wire = "crate::streaming::proto::pb::CellBorderRow")
)]
pub struct BorderRow {
    /// Viewport-relative and signed: `0..=rows-1` is a screen row (0 the
    /// top), `-1` the scrollback line directly above the screen, `-2` the one
    /// above it.
    pub row: i32,
    /// The row's bordered cells, ascending by column, non-overlapping.
    #[cfg_attr(
        all(
            any(feature = "python", feature = "python-test"),
            feature = "streaming"
        ),
        pydict(nested)
    )]
    pub runs: Vec<BorderRun>,
}

/// A border snapshot or row update: the border table entries a client may
/// not hold, and the rows that replace the client's state.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(
    all(
        any(feature = "python", feature = "python-test"),
        feature = "streaming"
    ),
    derive(par_term_emu_derive::PyDictConvert)
)]
#[cfg_attr(feature = "streaming", derive(par_term_emu_derive::ProtoConvert))]
#[cfg_attr(
    feature = "streaming",
    proto(wire = "crate::streaming::proto::pb::CellBorderUpdate")
)]
pub struct CellBorderUpdate {
    /// Border table entries; an id redefined after the server compacted its
    /// table is sent again.
    #[cfg_attr(
        all(
            any(feature = "python", feature = "python-test"),
            feature = "streaming"
        ),
        pydict(nested)
    )]
    pub sets: Vec<BorderSetEntry>,
    /// The rows, ascending.
    #[cfg_attr(
        all(
            any(feature = "python", feature = "python-test"),
            feature = "streaming"
        ),
        pydict(nested)
    )]
    pub rows: Vec<BorderRow>,
}
